//! Price a bounded set of single-use private helpers as part of their callers.
//! The front end already folds small straight-line functions. Branches and
//! early returns need a new CFG and a fresh native allocation before we can
//! tell if eliminating the call is worthwhile.
use super::{call_graph, Function, Inst, Program};
use crate::c99::{copy, native_inline::inline_into_caller, verify};
use crate::profile::Profile;
use std::collections::BTreeMap;

const MAX_CALLEE: usize = 96;
const MAX_CALLER: usize = 512;

fn eligible(program: &Program, callee: &Function) -> bool {
    // Focus on control flow with a byte interface. Straight-line leaves
    // already have an IR inliner. Wide argument and result transfers use
    // register pairs and have a different pressure cost.
    callee.instructions.len() <= MAX_CALLEE
        && callee.return_type.is_none_or(|ty| ty.size == 1)
        && callee.params.iter().all(|&id| callee.locals[id].size == 1)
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
        && program.is_private(callee)
        && copy::direct_locals(callee)
}

pub(super) fn candidate(program: &Program, profile: &Profile) -> Option<Program> {
    if program.roots.is_empty() {
        return None;
    }
    let graph = call_graph(program).ok()?;
    // A call graph edge can represent several sites. Expansion must not
    // duplicate even a single body in this trial.
    let mut callers = BTreeMap::new();
    for (id, f) in program.functions.iter().enumerate() {
        for inst in &f.instructions {
            if let Inst::Call { function, .. } = inst {
                callers
                    .entry(function.as_str())
                    .and_modify(|caller| *caller = None)
                    .or_insert(Some(id));
            }
        }
    }
    // A chain of small wrappers can form a large routine. Charge every
    // expansion to its surviving caller, including argument snapshots.
    let mut owner: Vec<_> = (0..program.functions.len()).collect();
    let mut sizes: Vec<_> = program
        .functions
        .iter()
        .map(|f| f.instructions.len())
        .collect();
    let mut targets = BTreeMap::new();
    for id in graph.order {
        let f = &program.functions[id];
        let Some(&Some(caller)) = callers.get(f.name.as_str()) else {
            continue;
        };
        let parent = owner[caller];
        // A returned byte can require both a copy and a jump. The extra
        // exit label replaces the original call instruction in this bound.
        let returns = f
            .instructions
            .iter()
            .filter(|i| matches!(i, Inst::Return(_)))
            .count();
        let cost = f.instructions.len() + 3 * f.params.len() + returns;
        if sizes[parent] + cost > MAX_CALLER
            || profile.protects(&f.name) && !profile.protects(&program.functions[parent].name)
            || !eligible(program, f)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::c99;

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
