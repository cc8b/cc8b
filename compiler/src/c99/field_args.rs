//! Delay record-field arguments until a private predicate needs them.
//!
//! The original argument expressions precede the call, so moving a load
//! past a test needs a proof for both sides. Only ordinary bounded reads
//! may move. In the predicate, permit writes only to its own direct locals.
//! Keep one snapshot per parameter, including when both arms use it.
use super::*;
use crate::c99::{copy, verify::DefinedValues};
use crate::profile::Profile;
use std::collections::{BTreeMap, BTreeSet};

struct Wrapper<'a> {
    caller: &'a Function,
    setup: &'a [Inst],
    args: &'a [ValueId],
    test: &'a Function,
}

struct Snapshot {
    value: ValueId,
    repeated: bool,
}

impl<'a> Wrapper<'a> {
    fn parse(program: &'a Program, caller: &'a Function) -> Option<Self> {
        let [setup @ .., Inst::Call {
            dst: Some(dst),
            function,
            args,
        }, Inst::Return(Some(ret))] = caller.instructions.as_slice()
        else {
            return None;
        };
        if dst != ret
            || setup.len() > inline::MAX_BODY
            || args.len() < 2
            || caller.return_type.is_none_or(|ty| ty.size != 1)
            || !program.is_private(caller)
        {
            return None;
        }
        let test = program.functions.iter().find(|f| &f.name == function)?;
        if !program.is_private(test)
            || test.instructions.len() > inline::MAX_FUNCTION_GROWTH
            || test
                .locals
                .iter()
                .map(|l| usize::from(l.size))
                .sum::<usize>()
                > inline::MAX_LOCAL_BYTES
            || test.params.len() != args.len()
            || test.params.iter().any(|&i| test.locals[i].size != 1)
            || !test
                .instructions
                .iter()
                .any(|i| matches!(i, Inst::Branch { .. }))
        {
            return None;
        }
        // Slicing an expression must never repeat a user-memory access.
        // Only literal offsets and an ordinary local pointer may be shared.
        let mut locals = HashSet::new();
        let mut fields = HashSet::new();
        let mut defined = HashSet::new();
        for inst in setup {
            if !defined.insert(destination(inst)?) {
                return None;
            }
            match *inst {
                Inst::Address {
                    dst,
                    address: Address::Local(id),
                } if caller.params.contains(&id) => {
                    locals.insert(dst);
                }
                Inst::Const { .. }
                | Inst::Binary {
                    op: Binary::Add, ..
                } => {}
                Inst::Load {
                    dst,
                    address,
                    volatile: false,
                } if !locals.contains(&address) => {
                    if caller.values[dst].size != 1 {
                        return None;
                    }
                    fields.insert(dst);
                }
                Inst::Load {
                    volatile: false, ..
                } => {}
                _ => return None,
            }
        }
        if fields.len() != args.len()
            || args.iter().any(|arg| !fields.remove(arg))
            || setup.iter().flat_map(uses).any(|v| args.contains(&v))
        {
            return None;
        }
        Some(Self {
            caller,
            setup,
            args,
            test,
        })
    }

    /// The first address definition for a parameter must dominate every
    /// subsequent reference. Direct locals have immutable address values.
    fn first_uses(&self) -> Option<BTreeMap<usize, Snapshot>> {
        let f = self.test;
        let mut locals = BTreeMap::new();
        let mut first = BTreeMap::new();
        let mut sources = BTreeMap::<usize, Snapshot>::new();
        let defined = DefinedValues::analyze(f);
        // In this acyclic graph, a first use beyond a return can be
        // skipped without executing the field expression on that exit.
        let early_exit = f
            .instructions
            .iter()
            .position(|i| matches!(i, Inst::Return(_)))?;
        let mut deferred = false;
        for (at, inst) in f.instructions.iter().enumerate() {
            match *inst {
                Inst::Address {
                    dst,
                    address: Address::Local(local),
                } => {
                    locals.insert(dst, local);
                    let Some(i) = f.params.iter().position(|&p| p == local) else {
                        continue;
                    };
                    if let Some(&(previous, site)) = first.get(&local) {
                        if !defined.contains(at, previous) {
                            return None;
                        }
                        sources.get_mut(&site)?.repeated = true;
                    } else {
                        first.insert(local, (dst, at));
                        sources.insert(
                            at,
                            Snapshot {
                                value: self.args[i],
                                repeated: false,
                            },
                        );
                        deferred |= at > early_exit;
                    }
                }
                Inst::Store {
                    address,
                    volatile: false,
                    ..
                } if !f.params.contains(locals.get(&address)?) => {}
                Inst::Return(Some(_)) => {}
                Inst::Const { .. }
                | Inst::Copy { .. }
                | Inst::Cast { .. }
                | Inst::Unary { .. }
                | Inst::Address {
                    address: Address::Global(_),
                    ..
                }
                | Inst::Load {
                    volatile: false, ..
                }
                | Inst::Binary {
                    op:
                        Binary::Add
                        | Binary::Sub
                        | Binary::And
                        | Binary::Or
                        | Binary::Xor
                        | Binary::Lt
                        | Binary::Le
                        | Binary::Gt
                        | Binary::Ge
                        | Binary::Eq
                        | Binary::Ne,
                    ..
                }
                | Inst::Branch { .. }
                | Inst::Jump(_)
                | Inst::Label(_) => {}
                _ => return None,
            }
        }
        if !deferred
            || first.len() != f.params.len()
            || successors(f)
                .ok()?
                .iter()
                .enumerate()
                .any(|(at, next)| next.iter().any(|&to| to <= at))
        {
            return None;
        }
        Some(sources)
    }

    fn snapshot(&self, out: &mut Function, value: ValueId, address: ValueId) {
        // Rebuild only this field's address calculation. Separate slices
        // need fresh temporaries, including copies of the base pointer.
        let mut needed = HashSet::from([value]);
        let mut slice = Vec::new();
        for inst in self.setup.iter().rev() {
            if destination(inst).is_some_and(|dst| needed.contains(&dst)) {
                needed.extend(uses(inst));
                slice.push(inst.clone());
            }
        }
        let values: Vec<_> =
            (out.values.len()..out.values.len() + self.caller.values.len()).collect();
        out.values.extend_from_slice(&self.caller.values);
        let locals: Vec<_> = (0..self.caller.locals.len()).collect();
        for mut inst in slice.into_iter().rev() {
            remap(&mut inst, &values, &locals);
            out.instructions.push(inst);
        }
        out.instructions.push(Inst::Store {
            address,
            src: values[value],
            volatile: false,
        });
    }

    fn expand(&self, loads: &BTreeMap<String, BTreeSet<usize>>) -> Option<Function> {
        for f in [self.caller, self.test] {
            if f.locals.iter().any(|l| l.volatile)
                || !copy::direct_locals(f)
                || f.instructions.iter().enumerate().any(|(at, inst)| {
                    matches!(inst, Inst::Load { .. })
                        && !loads.get(&f.name).is_some_and(|s| s.contains(&at))
                })
            {
                return None;
            }
        }
        let sources = self.first_uses()?;
        let mut out = self.caller.clone();
        out.instructions.clear();
        let base = out.locals.len();
        out.locals
            .extend(self.test.locals.iter().cloned().map(|mut local| {
                local.name = format!("{}__field_{}", self.test.name, local.name);
                local
            }));
        out.values.clone_from(&self.test.values);
        let mut start = 0;
        for (at, mut inst) in self.test.instructions.iter().cloned().enumerate() {
            if let Inst::Address {
                address: Address::Local(ref mut local),
                ..
            } = inst
            {
                *local += base;
            }
            let boundary = matches!(
                inst,
                Inst::Label(_)
                    | Inst::Branch { .. }
                    | Inst::Jump(_)
                    | Inst::Return(_)
                    | Inst::Store { .. }
            );
            let pos = out.instructions.len();
            out.instructions.push(inst);
            if let Some(arg) = sources.get(&at) {
                self.snapshot(
                    &mut out,
                    arg.value,
                    destination(&self.test.instructions[at])?,
                );
                // Place a multi-use operand before the other computations
                // in this expression. The last input can then remain in the
                // accumulator while the shared one is held across the test.
                if arg.repeated {
                    out.instructions[start..].rotate_left(pos - start);
                }
                start = out.instructions.len();
            } else if boundary {
                start = out.instructions.len();
            }
        }
        clean_inlined_function(&mut out).ok()?;
        Some(out)
    }
}

/// Use the same local backedge heuristic as the native call cost model.
/// This is a profitability estimate only. It carries no proof about how
/// often the wrapper or either arm of its predicate actually executes.
fn called_in_loop(program: &Program, name: &str) -> bool {
    program.functions.iter().any(|f| {
        let sites: Vec<_> = f
            .instructions
            .iter()
            .enumerate()
            .filter_map(|(at, inst)| {
                matches!(inst, Inst::Call { function, .. } if function == name).then_some(at)
            })
            .collect();
        !sites.is_empty()
            && successors(f).is_ok_and(|edges| {
                edges.iter().enumerate().any(|(from, next)| {
                    next.iter()
                        .any(|&to| to <= from && sites.iter().any(|at| (to..=from).contains(at)))
                })
            })
    })
}

pub(crate) struct DeferredFields {
    pub program: Program,
    /// Shared predicate bodies for which a second copy could be profitable.
    pub duplicated: BTreeSet<String>,
}

/// A single-use predicate disappears. Duplicating a shared predicate is
/// reserved for loops or measured hot callers. Bound the cumulative cost
/// even if many wrappers of the same predicate are eligible.
pub(crate) fn deferred_fields(
    program: &Program,
    cache: &mut copy::ProofCache,
    profile: &Profile,
) -> Option<DeferredFields> {
    if program.roots.is_empty() {
        return None;
    }
    verify(program).ok()?;
    let mut result = None;
    let mut duplicated = BTreeSet::new();
    let counts = inline::call_counts(program);
    let mut remaining = inline::MAX_PROGRAM_GROWTH;
    for (id, f) in program.functions.iter().enumerate() {
        let Some(w) = Wrapper::parse(program, f) else {
            continue;
        };
        let shared = counts.get(w.test.name.as_str()) != Some(&1);
        if shared && !profile.protects(&f.name) && !called_in_loop(program, &f.name) {
            continue;
        }
        let Some(body) = w.expand(cache.bounded_loads(program)) else {
            continue;
        };
        let growth = body.instructions.len().saturating_sub(f.instructions.len());
        if growth > remaining.min(inline::MAX_FUNCTION_GROWTH) {
            continue;
        }
        remaining -= growth;
        if shared {
            duplicated.insert(w.test.name.clone());
        }
        result.get_or_insert_with(|| program.clone()).functions[id] = body;
    }
    let mut result = result?;
    shake(&mut result);
    verify(&result).ok()?;
    Some(DeferredFields {
        program: result,
        duplicated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = include_str!("../../tests/fixtures/field_args.c");

    fn program(src: &str) -> Program {
        crate::c99::compile(src, &[], &["read_packet".into()], true).unwrap()
    }

    fn trial(p: &Program) -> Option<Program> {
        deferred_fields(p, &mut copy::ProofCache::default(), &Profile::default()).map(|s| s.program)
    }

    #[test]
    fn a_private_predicate_uses_the_same_parameter_on_each_arm() {
        let p = program(SOURCE);
        let selected = trial(&p).unwrap();
        assert!(selected.functions.iter().all(|f| f.name != "within"));
        assert_eq!(selected.roots, p.roots);
        assert_eq!(selected.objects, p.objects);
        let body = selected
            .functions
            .iter()
            .find(|f| f.name == "decode")
            .unwrap();
        assert!(!body
            .instructions
            .iter()
            .any(|inst| matches!(inst, Inst::Call { .. })));
        let mut public = p;
        public.roots.push("decode".into());
        assert!(trial(&public).is_none());
    }

    #[test]
    fn sharing_needs_a_hot_wrapper_and_preserves_other_callers() {
        let source = SOURCE.replace(
            "return decode(packets + index);",
            "if (!index) return within(1, 7, packets[0], 2);
             return decode(packets + index);",
        );
        let p = program(&source);
        assert!(trial(&p).is_none());
        let profile = Profile::train([("decode", 100)]);
        let hot = deferred_fields(&p, &mut copy::ProofCache::default(), &profile).unwrap();
        assert_eq!(hot.duplicated, BTreeSet::from(["within".into()]));
        assert!(hot.program.functions.iter().any(|f| f.name == "within"));
        let body = |p: &Program| {
            p.functions
                .iter()
                .find(|f| f.name == "read_packet")
                .unwrap()
                .clone()
        };
        assert_eq!(body(&p), body(&hot.program));

        let looping = source.replace(
            "return decode(packets + index);",
            "while (index) {
                if (decode(packets + index)) return index;
                --index;
             }
             return 0;",
        );
        let selected = trial(&program(&looping)).unwrap();
        assert!(selected.functions.iter().any(|f| f.name == "within"));
    }

    #[test]
    fn delayed_arguments_need_bounded_unobservable_reads_and_no_aliasing_writes() {
        for source in [
            SOURCE.replace("p[1]", "p[257]"),
            SOURCE.replace("const uint8_t *p", "const volatile uint8_t *p"),
            SOURCE.replace("uint8_t tag,", "volatile uint8_t tag,"),
            SOURCE.replace(
                "if (sample < low)",
                "packets[sample] = low; if (sample < low)",
            ),
            SOURCE.replace("return within", "packets[5]++; return within"),
            SOURCE.replace(
                "if (sample > high)",
                "if (sample > packets[high]) high++; if (sample > high)",
            ),
            SOURCE.replace(
                "if (sample < low)",
                "if (sample < *(volatile uint8_t *)0x9000u) return high; if (sample < low)",
            ),
            SOURCE.replace("p[8]", "p[p[3]]"),
            SOURCE.replace(
                "if (sample < low)",
                "while (sample > 100u) { sample -= 7u; } if (sample < low)",
            ),
        ] {
            let p = program(&source);
            assert!(trial(&p).is_none(), "{source}");
        }
    }

    #[test]
    fn mutually_exclusive_first_uses_cannot_share_one_snapshot() {
        let source = SOURCE.replace(
            "if (sample > high) return 0;",
            "if (sample > high) return tag;",
        );
        let p = program(&source);
        assert!(trial(&p).is_none());
    }
}
