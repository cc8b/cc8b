//! Reuse a scalar initializer across basic blocks. The original computation
//! stays in place, including volatile reads and calls. A longer value lifetime
//! can displace a better register or pointer allocation, so the backends price
//! this alternative after lowering.
use super::*;

#[derive(Default)]
struct LocalUses {
    blocked: bool,
    store: Option<(usize, ValueId)>,
    loads: Vec<(usize, ValueId)>,
}

/// Removing storage changes the layout of the whole frame. An escaped
/// address or overwide access to *another* slot can observe that change.
/// Require direct, in-bounds frame accesses even for locals we keep.
fn collect(f: &Function) -> Option<Vec<LocalUses>> {
    let unique = unique_values(f);
    let mut addresses = vec![None; f.values.len()];
    let mut locals: Vec<_> = f.locals.iter().map(|_| LocalUses::default()).collect();
    for &param in &f.params {
        locals[param].blocked = true;
    }
    for inst in &f.instructions {
        if let Inst::Address { dst, address } = inst {
            match *address {
                Address::Global(_) => {}
                Address::Value(_) => return None,
                Address::Local(id) => {
                    if !unique[*dst] {
                        return None;
                    }
                    let local = &f.locals[id];
                    locals[id].blocked |= local.volatile || !matches!(local.size, 1 | 2 | 4);
                    addresses[*dst] = Some(id);
                }
            }
        }
    }

    // A partial or volatile access pins its own slot. Pointer arithmetic,
    // publication and out-of-bounds accesses pin the entire frame.
    for (at, inst) in f.instructions.iter().enumerate() {
        for value in uses(inst) {
            let Some(id) = addresses[value] else { continue };
            let info = &mut locals[id];
            let size = f.locals[id].size;
            match *inst {
                Inst::Load { dst, volatile, .. } if f.values[dst].size <= size => {
                    if volatile || f.values[dst].size != size {
                        info.blocked = true;
                    } else {
                        info.loads.push((at, dst));
                    }
                }
                Inst::Store { src, volatile, .. } if value != src && f.values[src].size <= size => {
                    if volatile
                        || info.store.is_some()
                        || f.values[src].size != size
                        || !unique[src]
                    {
                        info.blocked = true;
                    } else {
                        info.store = Some((at, src));
                    }
                }
                _ => return None,
            }
        }
    }
    Some(locals)
}

/// Direct, full-width reads dominated by a single assignment. Callers
/// must separately rule out writes into this frame through other pointers
/// or calls. Collecting this information does not extend any live range.
pub(in crate::c99) struct Snapshot {
    pub store: usize,
    pub source: ValueId,
    pub loads: Vec<(usize, ValueId)>,
}

pub(in crate::c99) fn initialized_locals(f: &Function) -> Result<Vec<Snapshot>, String> {
    let Some(locals) = collect(f) else {
        return Ok(Vec::new());
    };
    let mut edges = successors(f)?;
    let mut snapshots = Vec::new();
    for local in locals {
        let Some((store, src)) = local.store else {
            continue;
        };
        if local.blocked || local.loads.is_empty() {
            continue;
        }
        // Stop at the store. A reachable load would admit a path on which
        // the initializer did not run, even if it precedes the load in text.
        // The unique source definition dominates its store by definite
        // assignment. If it could run again and reach a load without that
        // store, the same path from its first execution would bypass it.
        let next = std::mem::take(&mut edges[store]);
        let bypass = reachable_indices(&edges);
        edges[store] = next;
        if local
            .loads
            .iter()
            .any(|&(at, dst)| bypass[at] || f.values[dst] != f.values[src])
        {
            continue;
        }
        snapshots.push(Snapshot {
            store,
            source: src,
            loads: local.loads,
        });
    }
    Ok(snapshots)
}

pub(super) fn forward(f: &mut Function) -> Result<bool, String> {
    let mut remove = vec![false; f.instructions.len()];
    for snapshot in initialized_locals(f)? {
        for (at, dst) in snapshot.loads {
            f.instructions[at] = Inst::Copy {
                dst,
                src: snapshot.source,
            };
        }
        remove[snapshot.store] = true;
    }
    if !remove.contains(&true) {
        return Ok(false);
    }
    let mut deleted = remove.into_iter();
    f.instructions.retain(|_| !deleted.next().unwrap());
    forward_copies(f);
    remove_dead_values(f)?;
    compact(f);
    Ok(true)
}

/// A unit element size is an identity, but the multiply also captures
/// the subscript. Price forwarding this snapshot with the other private
/// copies, after inlining and loop recognition. A shared constant is safe
/// only if every execution assigns the same value and it cannot escape.
fn forward_unit_scales(f: &mut Function) -> Result<bool, String> {
    if !f.instructions.iter().any(|i| {
        matches!(
            i,
            Inst::Binary {
                op: Binary::Mul,
                ..
            }
        )
    }) {
        return Ok(false);
    }
    let constants = constant_values(f);
    let mut changed = false;
    for inst in &mut f.instructions {
        let Inst::Binary {
            dst,
            op: Binary::Mul,
            lhs,
            rhs,
        } = *inst
        else {
            continue;
        };
        // Keep constant expressions intact for immediate addressing.
        // Only a dynamic subscript can eliminate a snapshot.
        let src = match (constants[lhs], constants[rhs]) {
            (None, Some(1)) => lhs,
            (Some(1), None) => rhs,
            _ => continue,
        };
        *inst = Inst::Copy { dst, src };
        changed = true;
    }
    if changed {
        forward_copies(f);
        prune_values(f)?;
    }
    Ok(changed)
}

pub(crate) fn forwarded_locals(program: &Program) -> Option<Program> {
    if program.roots.is_empty() {
        return None;
    }
    let mut trial = program.clone();
    let mut changed = false;
    for (f, private) in trial.functions.iter_mut().zip(program.private_functions()) {
        if f.locals.len() > f.params.len() && private {
            changed |= forward(f).ok()?;
        }
        changed |= forward_unit_scales(f).ok()?;
    }
    if !changed {
        return None;
    }
    verify(&trial).ok()?;
    Some(trial)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Function {
        Function {
            name: "capture".into(),
            params: vec![],
            return_type: Some(ValueType::BYTE),
            locals: vec![Local {
                name: "saved".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            }],
            values: vec![
                ValueType::WORD,
                ValueType::BYTE,
                ValueType::BYTE,
                ValueType::WORD,
            ],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Local(0),
                },
                Inst::Const { dst: 1, value: 42 },
                Inst::Store {
                    address: 0,
                    src: 1,
                    volatile: false,
                },
                Inst::Label(0),
                Inst::Load {
                    dst: 2,
                    address: 0,
                    volatile: false,
                },
                Inst::Return(Some(2)),
            ],
        }
    }

    fn unchanged(f: Function) {
        let mut trial = f.clone();
        assert!(!forward(&mut trial).unwrap());
        assert_eq!(trial, f);
    }

    fn unit_scale() -> Function {
        let mut f = example();
        f.params = vec![0];
        f.values = vec![
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::BYTE,
            ValueType::BYTE,
            ValueType::WORD,
        ];
        f.instructions.truncate(1);
        f.instructions.extend([
            Inst::Load {
                dst: 1,
                address: 0,
                volatile: true,
            },
            Inst::Const { dst: 2, value: 1 },
            Inst::Binary {
                dst: 3,
                op: Binary::Mul,
                lhs: 2,
                rhs: 1,
            },
            Inst::Return(Some(3)),
        ]);
        f
    }

    #[test]
    fn forwarding_a_unit_scale_keeps_the_original_read_and_snapshot() {
        let mut f = unit_scale();
        assert!(forward_unit_scales(&mut f).unwrap());
        assert!(matches!(f.instructions.as_slice(), [
            Inst::Address { .. }, Inst::Load { dst, volatile: true, .. },
            Inst::Return(Some(value))
        ] if dst == value));

        let mut f = unit_scale();
        f.instructions.insert(4, Inst::Const { dst: 1, value: 0 });
        assert!(forward_unit_scales(&mut f).unwrap());
        assert!(matches!(f.instructions.as_slice(), [
            Inst::Address { .. }, Inst::Load { dst, volatile: true, .. },
            Inst::Copy { src, dst: saved }, Inst::Return(Some(value))
        ] if src == dst && saved == value));
    }

    #[test]
    fn reject_a_mutable_or_exposed_scale_even_when_one_definition_is_one() {
        for change in [
            Inst::Const { dst: 2, value: 3 },
            Inst::Address {
                dst: 4,
                address: Address::Value(2),
            },
        ] {
            let mut f = unit_scale();
            f.instructions.insert(3, change);
            assert!(!forward_unit_scales(&mut f).unwrap());
        }
    }

    #[test]
    fn only_directly_called_private_frames_can_be_compacted() {
        let mut p = Program {
            roots: vec!["entry".into()],
            functions: vec![
                Function {
                    name: "entry".into(),
                    params: vec![],
                    locals: vec![],
                    values: vec![ValueType::BYTE],
                    return_type: Some(ValueType::BYTE),
                    instructions: vec![
                        Inst::Call {
                            dst: Some(0),
                            function: "capture".into(),
                            args: vec![],
                        },
                        Inst::Return(Some(0)),
                    ],
                },
                example(),
            ],
            ..Program::default()
        };
        assert!(forwarded_locals(&p).unwrap().functions[1].locals.is_empty());
        p.roots.push("capture".into());
        assert!(forwarded_locals(&p).is_none());
        p.roots.pop();
        p.functions[0].values.push(ValueType::WORD);
        p.functions[0].instructions.insert(
            0,
            Inst::Address {
                dst: 1,
                address: Address::Global("capture".into()),
            },
        );
        assert!(forwarded_locals(&p).is_none());
    }

    #[test]
    fn an_unbounded_neighbor_pins_the_whole_frame() {
        let mut f = example();
        f.locals.push(Local {
            name: "other".into(),
            ..f.locals[0].clone()
        });
        f.values.push(ValueType::WORD);
        f.instructions.insert(
            3,
            Inst::Address {
                dst: 3,
                address: Address::Local(1),
            },
        );
        f.instructions.insert(
            4,
            Inst::Load {
                dst: 4,
                address: 3,
                volatile: false,
            },
        );
        unchanged(f.clone());
        f.instructions[4] = Inst::Copy { dst: 4, src: 3 };
        unchanged(f);
    }

    #[test]
    fn only_a_dominating_store_can_supply_a_join() {
        let mut f = example();
        f.instructions.insert(
            3,
            Inst::Branch {
                condition: 1,
                yes: 0,
                no: 1,
            },
        );
        f.instructions.insert(4, Inst::Label(1));
        let mut bypass = f.clone();
        bypass.instructions.swap(2, 3);
        unchanged(bypass);
        assert!(forward(&mut f).unwrap());
        assert!(f.locals.is_empty());
        assert!(!f
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Load { .. } | Inst::Store { .. })));
    }

    #[test]
    fn loop_reuses_only_the_current_iterations_initializer() {
        let mut f = example();
        f.instructions.insert(1, Inst::Label(1));
        f.instructions.insert(
            6,
            Inst::Branch {
                condition: 2,
                yes: 1,
                no: 3,
            },
        );
        f.instructions.insert(7, Inst::Label(3));
        let mut trial = f.clone();
        assert!(forward(&mut trial).unwrap());
        assert!(trial.locals.is_empty());
        // A path straight from the definition to the read skips the store.
        f.instructions.insert(
            3,
            Inst::Branch {
                condition: 1,
                yes: 2,
                no: 0,
            },
        );
        f.instructions.insert(4, Inst::Label(2));
        unchanged(f);
    }

    #[test]
    fn storage_identity_and_mutation_prevent_reuse() {
        for inst in [
            Inst::Const { dst: 1, value: 43 },
            Inst::Address {
                dst: 3,
                address: Address::Value(1),
            },
            Inst::Address {
                dst: 3,
                address: Address::Value(0),
            },
            Inst::Const {
                dst: 0,
                value: 0x1000,
            },
            Inst::Copy { dst: 3, src: 0 },
            Inst::Store {
                address: 0,
                src: 1,
                volatile: false,
            },
            Inst::Load {
                dst: 2,
                address: 0,
                volatile: true,
            },
        ] {
            let mut f = example();
            f.instructions.insert(3, inst);
            unchanged(f);
        }
        let mut f = example();
        f.locals[0].volatile = true;
        unchanged(f);
        let mut f = example();
        f.locals[0].size = 2;
        unchanged(f);
    }
}
