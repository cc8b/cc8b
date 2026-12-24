//! Price a bounded set of private helpers as part of their callers.
//! The front end already folds small straight-line functions. Branches and
//! early returns need a new CFG and a fresh native allocation before we can
//! tell if eliminating the call is worthwhile.
use super::{call_graph, CallGraph, CallSites, Function, Inst, Program};
use crate::c99::{copy, native_inline::inline_into_caller, opt::inline, verify};
use crate::profile::Profile;
use std::collections::{BTreeMap, BTreeSet};

const MAX_CALLEE: usize = 96;
const MAX_CALLER: usize = 512;

/// Price actual remaining calls between protected functions. A call under
/// a backward edge counts twice, even in nested loops. A call elsewhere
/// to the same helper still counts once. Unprofiled builds remain size-only.
pub(super) fn hot_calls(program: &Program, profile: &Profile) -> usize {
    let mut weight = 0;
    for caller in &program.functions {
        if profile.protects(&caller.name) {
            inline::visit_calls(caller, |name, repeated| {
                if profile.protects(name) {
                    weight += 1 + usize::from(repeated);
                }
            });
        }
    }
    weight
}

/// Allow one JSR of code per unit of hot call weight. Apply the same
/// price to single-use and repeated calls, regardless of trial order.
pub(super) fn prefer(
    new: (usize, usize),
    new_calls: usize,
    old: (usize, usize),
    old_calls: usize,
) -> bool {
    let wins = |a: usize, b: usize| (a + 3 * new_calls, new_calls) < (b + 3 * old_calls, old_calls);
    wins(new.0, old.0) && wins(new.1, old.1)
}

fn expansion_cost(f: &Function) -> usize {
    // Each value parameter needs a snapshot, address and store. Each return
    // can add a jump. The extra exit label replaces the call instruction.
    let returns = f
        .instructions
        .iter()
        .filter(|i| matches!(i, Inst::Return(_)))
        .count();
    f.instructions.len() + 3 * f.params.len() + returns
}

// One private leaf may use the caller's existing budget when its wide
// arguments are actual object addresses. A remapped pointer can then
// collapse to direct field accesses. This only controls eligibility.
// Normal IR cloning still captures the original argument snapshots.
fn address_leaf(caller: &Function, callee: &Function) -> bool {
    use crate::c99::ir::Address;
    if callee
        .instructions
        .iter()
        .any(|i| matches!(i, Inst::Call { .. }))
    {
        return false;
    }
    let Some(args) = caller.instructions.iter().find_map(|i| match i {
        Inst::Call { function, args, .. } if *function == callee.name => Some(args),
        _ => None,
    }) else {
        return false;
    };
    let mut addressed = false;
    for (&p, &arg) in callee.params.iter().zip(args) {
        match callee.locals[p].size {
            1 => {}
            2 if caller.instructions.iter().any(|inst| matches!(*inst,
                Inst::Address { dst, address: Address::Local(_) | Address::Global(_) } if dst == arg)) => {
                addressed = true;
            }
            _ => return false,
        }
    }
    addressed
}

fn eligible(callee: &Function, caller: Option<&Function>) -> bool {
    (callee.instructions.len() <= MAX_CALLEE
        && callee.params.iter().all(|&id| callee.locals[id].size == 1)
        || caller.is_some_and(|caller| address_leaf(caller, callee)))
        && callee.return_type.is_none_or(|ty| ty.size == 1)
        && callee
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Branch { .. }))
        && !callee.locals.iter().any(|local| local.volatile)
        && !callee.instructions.iter().any(|i| {
            matches!(
                i,
                Inst::Contract { .. }
                    | Inst::Guard { .. }
                    | Inst::Trap { .. }
                    | Inst::Fill { .. }
                    | Inst::Vram { .. }
                    | Inst::FarLoad { .. }
                    | Inst::FarStore { .. }
                    | Inst::Load { volatile: true, .. }
                    | Inst::Store { volatile: true, .. }
            )
        })
        && copy::direct_locals(callee)
}

/// Both proposals use the same caller and visibility facts. Neither
/// inlines into the output of the other.
pub(super) fn candidates(
    program: &Program,
    profile: &Profile,
) -> (Option<Program>, Option<Program>) {
    if program.roots.is_empty() {
        return (None, None);
    }
    let Ok(graph) = call_graph(program) else {
        return (None, None);
    };
    (
        single(program, profile, &graph),
        repeated(program, profile, &graph),
    )
}

fn single(program: &Program, profile: &Profile, graph: &CallGraph) -> Option<Program> {
    // A chain of small wrappers can form a large routine. Charge every
    // expansion to its surviving caller, including argument snapshots.
    let mut owner: Vec<_> = (0..program.functions.len()).collect();
    let mut sizes: Vec<_> = program
        .functions
        .iter()
        .map(|f| f.instructions.len())
        .collect();
    let mut targets = BTreeMap::new();
    for &id in &graph.order {
        let f = &program.functions[id];
        let CallSites::One(caller) = graph.sites[id] else {
            continue;
        };
        let parent = owner[caller];
        let cost = expansion_cost(f);
        if sizes[parent] + cost > MAX_CALLER
            || profile.protects(&f.name) && !profile.protects(&program.functions[parent].name)
            || !graph.private[id]
            || !eligible(f, Some(&program.functions[caller]))
        {
            continue;
        }
        owner[id] = parent;
        sizes[parent] += cost;
        targets.insert(f.name.clone(), f.clone());
    }
    if targets.is_empty() {
        return None;
    }
    let mut trial = program.clone();
    trial.functions.retain(|f| !targets.contains_key(&f.name));
    let mut tag = 0;
    for f in &mut trial.functions {
        inline_into_caller(f, &targets, &mut tag).ok()?;
    }
    verify::verify(&trial).ok()?;
    Some(trial)
}

/// Try one extra layout for small repeated branch leaves. A measured
/// profile controls both ends of each expanded call. Without one, try
/// helpers called in loops, including their other sites so a private
/// definition can disappear. The unprofiled trial must still win on both
/// code and linked size, with no credit for presumed execution counts.
fn repeated(program: &Program, profile: &Profile, graph: &CallGraph) -> Option<Program> {
    let measured = program.functions.iter().any(|f| profile.protects(&f.name));
    let mut targets: BTreeMap<_, _> = program
        .functions
        .iter()
        .enumerate()
        .filter(|&(id, f)| {
            (!measured || profile.protects(&f.name))
                && matches!(graph.sites[id], CallSites::Many(_))
                && graph.private[id]
                && f.params.len() == 1
                && f.return_type.is_some()
                && inline::cheap_branch_leaf(f)
                && eligible(f, None)
        })
        .map(|(_, f)| (f.name.clone(), f.clone()))
        .collect();
    if !measured && !targets.is_empty() {
        let loops = inline::loop_callees(program);
        targets.retain(|name, _| loops.contains(name.as_str()));
    }
    if targets.is_empty() {
        return None;
    }
    let mut trial = program.clone();
    let mut growth = 0;
    let mut sites = 0;
    for caller in &mut trial.functions {
        if measured && !profile.protects(&caller.name) {
            continue;
        }
        let cost: usize = caller
            .instructions
            .iter()
            .filter_map(|inst| match inst {
                Inst::Call { function, .. } => targets.get(function).map(expansion_cost),
                _ => None,
            })
            .sum();
        if cost == 0
            || cost > inline::MAX_FUNCTION_GROWTH
            || growth + cost > inline::MAX_PROGRAM_GROWTH
        {
            continue;
        }
        inline_into_caller(caller, &targets, &mut sites).ok()?;
        growth += cost;
    }
    if sites < 2 {
        return None;
    }
    let called: BTreeSet<_> = trial
        .functions
        .iter()
        .flat_map(|f| &f.instructions)
        .filter_map(|inst| match inst {
            Inst::Call { function, .. } => Some(function.clone()),
            _ => None,
        })
        .collect();
    trial
        .functions
        .retain(|f| !targets.contains_key(&f.name) || called.contains(&f.name));
    verify::verify(&trial).ok()?;
    Some(trial)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::c99;

    fn candidate(program: &Program, profile: &Profile) -> Option<Program> {
        candidates(program, profile).0
    }

    fn repeated_leaves(program: &Program, profile: &Profile) -> Option<Program> {
        candidates(program, profile).1
    }

    const SOURCE: &str = r#"
#include <stdint.h>
uint8_t helper(uint8_t x) {
    if (x & 128u) return x ^ 63u;
    return x + 1u;
}
uint8_t entry(uint8_t x) {
    if (x == 42u) return 0u;
    return helper(x);
}
"#;

    fn parse(source: &str) -> Program {
        c99::compile(source, &[], &["entry".into()], true).unwrap()
    }

    #[test]
    fn one_hot_call_buys_one_jsr_across_both_size_limits() {
        let current = (100, 120);
        assert!(prefer((103, 123), 0, current, 1));
        assert!(!prefer((104, 123), 0, current, 1));
        assert!(!prefer((103, 124), 0, current, 1));
        assert!(!prefer((97, 117), 1, current, 0));
        assert!(prefer((96, 116), 1, current, 0));
        assert!(!prefer((99, 120), 0, current, 0));
        assert!(prefer((99, 119), 0, current, 0));
        let single = parse(SOURCE);
        let hot = Profile::train([("helper", 1), ("entry", 1)]);
        assert_eq!(hot_calls(&single, &hot), 1);
        assert_eq!(hot_calls(&candidate(&single, &hot).unwrap(), &hot), 0);
    }

    #[test]
    fn profile_expands_only_hot_calls_and_preserves_cold_or_public_helpers() {
        let source = r#"
            #include <stdint.h>
            uint8_t fold(uint8_t x) { return (x & 128u) ? (uint8_t)~x : x; }
            uint8_t entry(uint8_t x) { return fold(x) + fold((uint8_t)(x + 3u)); }
            uint8_t cold(uint8_t x) { return fold(x); }
        "#;
        let hot = Profile::train([("fold", 1), ("entry", 1)]);
        let body = parse(source);
        for one in ["fold", "entry"] {
            assert!(repeated_leaves(&body, &Profile::train([(one, 1)])).is_none());
        }
        let expanded = repeated_leaves(&body, &hot).unwrap();
        assert_eq!(hot_calls(&body, &hot), 2);
        assert_eq!(hot_calls(&expanded, &hot), 0);
        assert_eq!(expanded.functions.len(), 1);
        let mixed = c99::compile(source, &[], &["entry".into(), "cold".into()], true).unwrap();
        let expanded = repeated_leaves(&mixed, &hot).unwrap();
        assert_eq!(hot_calls(&mixed, &hot), 2);
        assert_eq!(hot_calls(&expanded, &hot), 0);
        assert!(expanded.functions.iter().any(|f| f.name == "fold"));
        for f in &expanded.functions {
            let calls = f
                .instructions
                .iter()
                .any(|i| matches!(i, Inst::Call { .. }));
            assert_eq!(calls, f.name == "cold", "{}", f.name);
        }
        let mut public = body;
        public.roots.push("fold".into());
        assert!(repeated_leaves(&public, &hot).is_none());
    }

    #[test]
    fn only_the_repeated_hot_site_gets_a_loop_premium() {
        let input = include_str!("../../../../tests/fixtures/loop_fold.c");
        let nested = input.replace("while (n)", "while (n) while (n)");
        for source in [input, &nested] {
            let p = parse(source);
            let hot = Profile::train([("entry", 1), ("fold", 1)]);
            // One initial site and one under at least one backward edge.
            assert_eq!(hot_calls(&p, &hot), 3);
            for name in ["entry", "fold"] {
                assert_eq!(hot_calls(&p, &Profile::train([(name, 1)])), 0);
            }
            let expanded = repeated_leaves(&p, &hot).unwrap();
            assert_eq!(hot_calls(&expanded, &hot), 0);
        }
    }

    #[test]
    fn infer_repeated_helpers_only_from_loop_calls_without_a_profile() {
        let source = include_str!("../../../../tests/fixtures/loop_fold.c");
        let plain = Profile::default();
        let p = parse(source);
        let expanded = repeated_leaves(&p, &plain).unwrap();
        assert_eq!(expanded.functions.len(), 1);
        assert_eq!(hot_calls(&p, &plain), 0);
        assert_eq!(hot_calls(&expanded, &plain), 0);
        for marked in ["fold", "entry"] {
            let partial = Profile::train([(marked, 1)]);
            assert!(repeated_leaves(&p, &partial).is_none());
        }
        let straight = source.replace("while (n)", "if (n)");
        assert!(repeated_leaves(&parse(&straight), &plain).is_none());
        let outside = source
            .replace("v = fold((uint8_t)(v + n));", "v += n;")
            .replace("return v;", "return fold(v);");
        assert!(repeated_leaves(&parse(&outside), &plain).is_none());
    }

    #[test]
    fn repeated_leaf_requires_acyclic_control_flow_and_bounded_expansion() {
        let hot = Profile::train([("helper", 1), ("entry", 1)]);
        let repeated = SOURCE.replace("return helper(x);", "return helper(helper(x));");
        for source in [
            repeated.replace("if (x & 128u) return x ^ 63u;", "while (x & 128u) --x;"),
            repeated.replace("x ^ 63u", "x / 3u"),
            repeated
                .replace("uint8_t helper", "volatile uint8_t port; uint8_t helper")
                .replace("x & 128u", "port & 128u"),
            SOURCE.replace(
                "return helper(x);",
                &format!("{}return x;", "x = helper(x);".repeat(16)),
            ),
        ] {
            assert!(repeated_leaves(&parse(&source), &hot).is_none(), "{source}");
        }
    }

    #[test]
    fn keep_shared_exported_and_profile_protected_calls() {
        let mut program = parse(SOURCE);
        let cold = Profile::default();
        assert_eq!(candidate(&program, &cold).unwrap().functions.len(), 1);
        let hot = Profile::train([("helper", 1)]);
        assert!(candidate(&program, &hot).is_none());
        program.roots.push("helper".into());
        assert!(candidate(&program, &cold).is_none());
        program.roots.clear();
        assert!(candidate(&program, &cold).is_none());
        let twice = parse(&SOURCE.replace("return helper(x);", "return helper(helper(x));"));
        assert_eq!(
            twice
                .functions
                .iter()
                .flat_map(|f| &f.instructions)
                .filter(|i| matches!(i, Inst::Call { .. }))
                .count(),
            2
        );
        assert!(candidate(&twice, &cold).is_none());
    }

    #[test]
    fn refuse_volatile_reads_and_unrepresentable_label_ranges() {
        let volatile = SOURCE
            .replace("uint8_t helper", "volatile uint8_t input; uint8_t helper")
            .replace("x & 128u", "input & 128u");
        assert!(candidate(&parse(&volatile), &Profile::default()).is_none());

        let mut program = parse(SOURCE);
        let caller = program
            .functions
            .iter_mut()
            .find(|f| f.name == "entry")
            .unwrap();
        caller.instructions.insert(0, Inst::Label(usize::MAX));
        assert!(candidate(&program, &Profile::default()).is_none());
    }
}
