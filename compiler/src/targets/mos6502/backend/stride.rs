//! Price a private pointer recurrence or a shared subscript against
//! independent multiplies and indexed accesses.
//!
//! Rebuild the typed operations before choosing a frame. This lets local
//! forwarding, the byte-stride update and the native word selector all see
//! the recurrence, and charges any longer lifetimes to the candidate.
use super::*;
use crate::c99::{copy, cse, opt, stride, verify};

pub(super) type Advances = BTreeMap<String, BTreeMap<usize, copy::ObjectWindow>>;

pub(super) struct Trial {
    pub program: Program,
    pub advances: Advances,
}

/// Intersect the windows of the first and last records. The preheader
/// seed can be outside the object. Only the *updated* cursor has this
/// bound, even on the first trip or a path that immediately breaks.
fn extent(walk: &stride::Walk, objects: &[Object]) -> Option<copy::ObjectWindow> {
    let object = &objects[walk.object];
    if object.read_only {
        return None;
    }
    let stride = u16::from(walk.stride);
    let before = u16::try_from(i32::from(walk.initial) + i32::from(stride)).ok()?;
    let last = before.checked_add(stride * u16::from(walk.count.checked_sub(1)?))?;
    let after = u16::try_from(object.data.len().checked_sub(usize::from(last))?).ok()?;
    Some(copy::ObjectWindow { before, after })
}

/// Pruning and local forwarding renumber values and locals, but preserve
/// labels, order and the two stores to the cursor. The first store after
/// the body label is the advance by construction. Recheck the exact update
/// before associating its proof with an instruction in the final body.
fn advance_at(f: &Function, label: Label) -> Option<usize> {
    let start = f
        .instructions
        .iter()
        .position(|i| *i == Inst::Label(label))?
        + 1;
    let body = &f.instructions[start..];
    let first = body.iter().position(|i| {
        !matches!(
            i,
            Inst::Address { .. }
                | Inst::Const { .. }
                | Inst::Binary {
                    op: Binary::Add,
                    ..
                }
        )
    })?;
    let [Inst::Load {
        address,
        dst,
        volatile: false,
    }, Inst::Binary {
        op: Binary::Add,
        lhs,
        dst: next,
        ..
    }, Inst::Store {
        address: slot,
        src,
        volatile: false,
    }] = body.get(first..first + 3)?
    else {
        return None;
    };
    (address == slot && lhs == dst && src == next).then_some(start + first + 2)
}

fn walks(program: &Program, f: &Function) -> Vec<stride::Walk> {
    let layout = Frame {
        known: address_plan(f, program, &Default::default(), &[]).known,
        ..Frame::default()
    };
    stride::walks(program, f, &layout)
}

#[derive(Clone, Copy)]
enum Cursor {
    Pointer,
    Offset,
}

fn apply(f: &mut Function, objects: &[Object], walk: stride::Walk, cursor: Cursor) {
    let mut fresh = |ty| {
        f.values.push(ty);
        f.values.len() - 1
    };
    let ty = match cursor {
        Cursor::Pointer => ValueType::WORD,
        Cursor::Offset => ValueType::BYTE,
    };
    let pointer = fresh(ValueType::WORD);
    let seed = fresh(ty);
    let step = fresh(ty);
    let current = fresh(ty);
    let next = fresh(ty);

    // Only the incoming fallthrough reaches the seed. The first update
    // restores the first record address (or offset zero) before any use.
    let mut init = vec![Inst::Address {
        dst: pointer,
        address: Address::Local(walk.slot),
    }];
    match cursor {
        Cursor::Pointer => {
            let base = fresh(ty);
            let offset = fresh(ty);
            init.extend([
                Inst::Address {
                    dst: base,
                    address: Address::Global(objects[walk.object].name.clone()),
                },
                Inst::Const {
                    dst: offset,
                    value: u32::from(walk.initial.unsigned_abs()),
                },
                Inst::Binary {
                    dst: seed,
                    op: if walk.initial < 0 {
                        Binary::Sub
                    } else {
                        Binary::Add
                    },
                    lhs: base,
                    rhs: offset,
                },
            ]);
        }
        Cursor::Offset => init.push(Inst::Const {
            dst: seed,
            value: u32::from(walk.stride.wrapping_neg()),
        }),
    }
    init.extend([
        Inst::Store {
            address: pointer,
            src: seed,
            volatile: false,
        },
        Inst::Const {
            dst: step,
            value: u32::from(walk.stride),
        },
    ]);

    // Preserve all uses of the original address result. The store consumes
    // only the sum, so an in-place increment is legal even when the first
    // field read uses the result immediately. For an offset the typed
    // rewrite below expands this final load back into the original word.
    f.instructions.splice(
        walk.address.start..=walk.address.end,
        [
            Inst::Load {
                dst: current,
                address: pointer,
                volatile: false,
            },
            Inst::Binary {
                dst: next,
                op: Binary::Add,
                lhs: current,
                rhs: step,
            },
            Inst::Store {
                address: pointer,
                src: next,
                volatile: false,
            },
            Inst::Load {
                dst: walk.result,
                address: pointer,
                volatile: false,
            },
        ],
    );
    f.instructions.splice(walk.head..walk.head, init);
}

pub(super) fn candidate(program: &Program, proofs: &mut copy::ProofCache) -> Option<Trial> {
    let mut trial = None;
    let mut labels = Vec::new();
    let mut bounded = None;
    for (id, f) in program.functions.iter().enumerate() {
        let products = f
            .instructions
            .iter()
            .filter(|i| stride::is_product(i))
            .count();
        if products == 0 || !copy::direct_locals(f) {
            continue;
        }
        let walks = walks(program, f);
        // The counter and the cursor must survive every instruction in
        // the loop, including indirect writes in any reachable callee.
        if (walks.is_empty() && products < 2)
            || !bounded
                .get_or_insert_with(|| proofs.bounded_writes(program))
                .contains(&f.name)
        {
            continue;
        }
        let mut out = f.clone();
        let has_walk = !walks.is_empty();
        // A walk has a single backedge and no nested cycle. Later walks
        // come first so each plan still indexes the original instructions.
        for walk in walks.into_iter().rev() {
            if let Some(bound) = extent(&walk, &program.objects) {
                labels.push((id, walk.body, bound));
            }
            apply(&mut out, &program.objects, walk, Cursor::Pointer);
        }
        let shared = products > 1 && cse::reuse_products(program, &mut out);
        if has_walk || shared {
            opt::prune_values(&mut out).ok()?;
            trial.get_or_insert_with(|| program.clone()).functions[id] = out;
        }
    }
    let trial = trial?;
    verify::verify(&trial).ok()?;
    let program = opt::forwarded_locals(&trial).unwrap_or(trial);
    let mut advances = Advances::new();
    for (id, label, bound) in labels {
        let f = &program.functions[id];
        if let Some(at) = advance_at(f, label) {
            advances
                .entry(f.name.clone())
                .or_default()
                .insert(at, bound);
        }
    }
    Some(Trial { program, advances })
}

/// Narrow the call interface and the matching record walks together.
/// An unrelated function retains its chosen body and instruction-specific
/// bounds. Rewriting either invalidates those instruction positions.
pub(super) fn relative_arguments(
    program: &Program,
    proofs: &mut copy::ProofCache,
    windows: &global_writes::ProgramBounds,
    selected: Option<Trial>,
) -> Option<Trial> {
    let isolated = windows.isolated(program, &call_graph(program).ok()?);
    let plan = copy::relative::Plan::analyze(program, proofs, &isolated)?;
    let mut trial = program.clone();
    for f in &mut trial.functions {
        if !plan.affects(f) {
            continue;
        }
        let mut cursors = BTreeMap::new();
        if f.instructions.iter().any(stride::is_product) {
            for walk in walks(program, f).into_iter().rev() {
                if let Some(base) = plan.cursor(f, &walk) {
                    cursors.insert(walk.slot, base);
                    apply(f, &program.objects, walk, Cursor::Offset);
                }
            }
        }
        plan.rewrite(f, cursors)?;
        opt::prune_values(f).ok()?;
    }
    verify::verify(&trial).ok()?;
    let mut program = opt::forwarded_locals(&trial).unwrap_or(trial);
    let mut advances = Advances::new();
    if let Some(previous) = selected {
        advances = previous.advances;
        for (f, old) in program.functions.iter_mut().zip(previous.program.functions) {
            if plan.affects(f) {
                advances.remove(&f.name);
            } else {
                *f = old;
            }
        }
    }
    Some(Trial { program, advances })
}

/// Mix only function bodies. The call graph and signatures of these
/// alternatives agree, but frame layout and generated code do not.
pub(super) fn retain_smaller(
    walks: &mut Trial,
    baseline: &Program,
    sizes: &[Option<usize>],
    original: &[Option<usize>],
) -> bool {
    let mut kept = false;
    let mut restored = false;
    for ((f, old), (&size, &prior)) in walks
        .program
        .functions
        .iter_mut()
        .zip(&baseline.functions)
        .zip(sizes.iter().zip(original))
    {
        debug_assert_eq!(f.name, old.name);
        if f == old {
            continue;
        }
        if matches!((size, prior), (Some(a), Some(b)) if a <= b) {
            kept = true;
        } else {
            walks.advances.remove(&f.name);
            *f = old.clone();
            restored = true;
        }
    }
    kept && restored
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative(source: &str, roots: &[&str]) -> Option<Program> {
        let roots: Vec<_> = roots.iter().map(|s| s.to_string()).collect();
        let p = crate::c99::compile(source, &[], &roots, true).unwrap();
        let mut proofs = copy::ProofCache::default();
        let windows = global_writes::ProgramBounds::analyze(&p, &mut proofs);
        let result = relative_arguments(&p, &mut proofs, &windows, None)?;
        verify::verify(&result.program).unwrap();
        Some(result.program)
    }

    #[test]
    fn every_call_must_share_one_private_byte_interval() {
        for (later, before, update, accepted) in [
            ("rows + 510", "", "", true),
            ("rows + 511", "", "", false),
            ("other + 255", "", "", false),
            ("rows + 510", "if (*raw) return 0;", "", false),
            ("rows + 510", "", "if (*p) p = rows;", false),
            ("rows + 510", "", "if (((uint8_t *)&p)[1]) return 0;", false),
            (
                "rows + 510",
                "",
                "if (*(volatile uint8_t *)p) return 0;",
                false,
            ),
        ] {
            let source = format!(
                r#"
                #include <stdint.h>
                uint8_t rows[512], other[512];
                uint8_t lookup(uint8_t *p) {{
                    {update}
                    return (uint8_t)(p[0] + p[1]);
                }}
                uint8_t scan(uint8_t i, const uint8_t *raw) {{
                    {before}
                    if (i) return lookup(rows + 255);
                    return lookup({later});
                }}
                "#
            );
            let trial = relative(&source, &["scan"]);
            assert_eq!(trial.is_some(), accepted, "{source}");
            if let Some(program) = trial {
                let lookup = program
                    .functions
                    .iter()
                    .find(|f| f.name == "lookup")
                    .unwrap();
                assert_eq!(lookup.locals[lookup.params[0]].size, 1);
                let scan = program.functions.iter().find(|f| f.name == "scan").unwrap();
                assert_eq!(scan.locals[scan.params[1]].size, 2);
                assert!(relative(&source, &["scan", "lookup"]).is_none());
            }
        }
    }

    #[test]
    fn byte_cursors_require_every_slot_read_to_follow_the_update() {
        let source = include_str!("../../../../tests/fixtures/record_arguments.c");
        let shared = source
            .replace("uint8_t sum = 0;", "uint8_t sum = 0; record_t *p;")
            .replace("record_t *p = ", "p = ");
        // Comparing the final pointer observes the slot without introducing
        // an unproved memory access after the loop.
        let observed = shared.replace("return sum;", "return sum ^ (p == &samples.records[15]);");
        for (variant, width) in [(&shared, 1), (&observed, 2)] {
            let program = relative(variant, &["scan"]).unwrap();
            let scan = program.functions.iter().find(|f| f.name == "scan").unwrap();
            let slot = scan.locals.iter().find(|local| local.name == "p").unwrap();
            assert_eq!(slot.size, width, "{variant}");
        }
        // A conditional reassignment also loses the all-callers bound.
        let reassigned = shared.replace(
            "if (!p->valid)",
            "if (mask == i) p = samples.records; if (!p->valid)",
        );
        assert!(relative(&reassigned, &["scan"]).is_none());
    }

    #[test]
    fn bank_window_belongs_only_to_the_updated_cursor() {
        let source = include_str!("../../../../tests/fixtures/record_scan.c");
        let p = crate::c99::compile(source, &[], &["scan".into()], true).unwrap();
        let mut trial = candidate(&p, &mut copy::ProofCache::default()).unwrap();
        let stores = &trial.advances["scan"];
        assert_eq!(stores.len(), 1);
        let (&at, &window) = stores.first_key_value().unwrap();
        assert_eq!(
            window,
            copy::ObjectWindow {
                before: 0,
                after: 23
            }
        );
        let f = &trial.program.functions[0];
        assert!(matches!(f.instructions[at], Inst::Store { .. }));
        let frames = super::super::frames(&trial.program).unwrap();
        let fields = |available| {
            let mut advances = trial.advances.clone();
            advances
                .get_mut("scan")
                .unwrap()
                .get_mut(&at)
                .unwrap()
                .after = available;
            let bounds = global_writes::AccessBounds {
                program: &Default::default(),
                advances: &advances,
            };
            let accesses = global_writes::bounded_accesses(&trial.program, &frames, &bounds);
            accesses[0]
                .iter()
                .filter_map(|&id| match frames[0].known[id] {
                    Some(Known::Offset(_, displacement)) => Some(displacement),
                    _ => None,
                })
                .collect::<BTreeSet<_>>()
        };
        // The key is displaced 22 from the record. The payload access
        // uses displacement 15 from data, whose base is one byte later.
        assert_eq!(fields(23), BTreeSet::from([15, 22]));
        assert_eq!(fields(22), BTreeSet::from([15]));
        assert_eq!(fields(17), BTreeSet::from([15]));
        assert!(fields(16).is_empty());

        // Reverting a larger body must also drop its instruction-indexed facts.
        assert!(!retain_smaller(&mut trial, &p, &[Some(2)], &[Some(1)]));
        assert!(trial.advances.is_empty());
        assert_eq!(trial.program, p);
    }

    #[test]
    fn only_an_uninterrupted_recurrence_can_overwrite_the_cursor() {
        for (limit, before, body, accepted) in [
            ("11u", "", "if (flag) break;", true),
            ("11u", "", "if (!p->tag) continue;", true),
            ("0u", "", "", false),
            ("flag", "", "", false),
            ("11u", "if (flag) continue;", "", false),
            ("11u", "", "if (flag) i += 1u;", false),
            ("11u", "", "if (flag) p = rows;", false),
            ("11u", "", "((uint8_t *)&p)[1] = flag;", false),
            ("11u", "", "*unknown = flag;", false),
            ("11u", "", "eb_poke_far(0u, (uint16_t)unknown, i);", false),
        ] {
            let source = format!(
                r#"
                #include <cc8b.h>
                typedef struct {{ uint8_t tag, payload[22]; }} Row;
                Row rows[11];
                uint8_t entry(uint8_t flag, uint8_t *unknown) {{
                    uint8_t i, total = 0;
                    Row *p;
                    for (i = 0; i < {limit}; ++i) {{
                        {before}
                        p = &rows[i];
                        {body}
                        total ^= p->payload[15];
                    }}
                    return total;
                }}
            "#
            );
            let p = crate::c99::compile(&source, &[], &["entry".into()], true).unwrap();
            let trial = candidate(&p, &mut copy::ProofCache::default());
            assert_eq!(trial.is_some(), accepted, "{source}");
        }
    }
}
