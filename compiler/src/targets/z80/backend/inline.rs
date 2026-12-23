//! Bottom-up native-size-selected inlining of private non-recursive callees.
//!
//! Only whole-program linking (`options.outline`) invokes this pass, after
//! structural function merging (`c99::merge`). Single-callsite private helpers
//! disappear completely when their inlined caller does not grow in encoded Z80
//! bytes; tiny multi-callsite wrappers are kept only when total native CODE
//! and static RAM do not increase.
use super::{emit_native, layout, EmitOptions, Lowering, TrialCache};
use crate::c99::{ir::*, native_inline::inline_into_caller, verify};
use std::collections::{BTreeMap, BTreeSet};

const MAX_CALLEE_INSTS: usize = 96;
const MAX_CALLER_INSTS: usize = 280;

fn eligible(program: &Program, f: &Function) -> bool {
    !program.roots.is_empty()
        && program.is_private(f)
        && !f.instructions.is_empty()
        && f.instructions.len() <= MAX_CALLEE_INSTS
        && !f.locals.iter().any(|l| l.volatile)
        && !f
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Contract { .. }))
}

pub(super) fn optimize(
    program: &Program,
    options: EmitOptions,
    cache: &mut TrialCache,
) -> Result<Option<Lowering>, String> {
    if program.roots.is_empty() {
        return Ok(None);
    }
    // Reject recursive programs up front.
    if layout::call_order(program).is_err() {
        return Ok(None);
    }
    let mut current = program.clone();
    let mut current_out = emit_native(&current, options, cache)?;
    let baseline_ram = current_out.ram_bytes;
    let fits_ram = |ram: usize| ram.div_ceil(256) <= baseline_ram.div_ceil(256);
    let mut any_accepted = false;
    let mut rejected = BTreeSet::<(String, String)>::new();
    let mut tag = 0usize;

    // Phase 1: bounded bottom-up single-callsite private function inlining.
    for _ in 0..3 {
        let Some(old_sizes) = current_out.function_code_sizes() else {
            break;
        };
        let Some(old_spills) = current_out.function_frame_accesses() else {
            break;
        };
        let inst_lens: BTreeMap<String, usize> = current
            .functions
            .iter()
            .map(|f| (f.name.clone(), f.instructions.len()))
            .collect();
        let mut call_counts = BTreeMap::<String, usize>::new();
        let mut unique_caller = BTreeMap::<String, String>::new();
        let mut callees_of = BTreeMap::<String, BTreeSet<String>>::new();
        for f in &current.functions {
            let entry = callees_of.entry(f.name.clone()).or_default();
            for inst in &f.instructions {
                if let Inst::Call { function, .. } = inst {
                    *call_counts.entry(function.clone()).or_default() += 1;
                    unique_caller.insert(function.clone(), f.name.clone());
                    entry.insert(function.clone());
                }
            }
        }
        let e1: BTreeSet<String> = current
            .functions
            .iter()
            .filter(|f| {
                eligible(&current, f)
                    && call_counts.get(&f.name) == Some(&1)
                    && unique_caller.get(&f.name).is_some_and(|caller| {
                        caller != &f.name
                            && !rejected.contains(&(caller.clone(), f.name.clone()))
                            && inst_lens.get(caller).copied().unwrap_or(MAX_CALLER_INSTS)
                                + f.instructions.len()
                                <= MAX_CALLER_INSTS
                    })
            })
            .map(|f| f.name.clone())
            .collect();
        if e1.is_empty() {
            break;
        }
        let raw_leaves: Vec<String> = e1
            .iter()
            .filter(|&name| {
                callees_of
                    .get(name)
                    .is_none_or(|cs| cs.iter().all(|c| !e1.contains(c)))
            })
            .cloned()
            .collect();
        if raw_leaves.is_empty() {
            break;
        }
        // Pack leaves greedily per caller within MAX_CALLER_INSTS (smallest first)
        // so a caller never balloons into a multi-hundred-line function.
        let mut sorted_leaves = raw_leaves;
        sorted_leaves.sort_by_key(|n| (inst_lens[n], n.clone()));
        let mut caller_budget: BTreeMap<String, usize> = inst_lens.clone();
        let mut leaves = BTreeSet::<String>::new();
        for leaf in sorted_leaves {
            let caller = &unique_caller[&leaf];
            let next_len = caller_budget[caller] + inst_lens[&leaf];
            if next_len <= MAX_CALLER_INSTS {
                caller_budget.insert(caller.clone(), next_len);
                leaves.insert(leaf);
            }
        }
        if leaves.is_empty() {
            break;
        }

        let leaf_map: BTreeMap<String, Function> = current
            .functions
            .iter()
            .filter(|f| leaves.contains(&f.name))
            .map(|f| (f.name.clone(), f.clone()))
            .collect();
        let mut absorbed_by = BTreeMap::<String, Vec<String>>::new();
        for leaf in &leaves {
            absorbed_by
                .entry(unique_caller[leaf].clone())
                .or_default()
                .push(leaf.clone());
        }

        let mut trial = current.clone();
        for f in &mut trial.functions {
            if let Some(names) = absorbed_by.get(&f.name) {
                let subset: BTreeMap<String, Function> = names
                    .iter()
                    .map(|n| (n.clone(), leaf_map[n].clone()))
                    .collect();
                inline_into_caller(f, &subset, &mut tag)?;
            }
        }
        trial.functions.retain(|f| !leaves.contains(&f.name));
        verify::verify(&trial)?;
        let trial_out = emit_native(&trial, options, cache)?;
        let Some(new_sizes) = trial_out.function_code_sizes() else {
            break;
        };
        let Some(new_spills) = trial_out.function_frame_accesses() else {
            break;
        };

        let mut winning_leaves = BTreeSet::<String>::new();
        let mut round_rejected = false;
        for (caller, callees) in &absorbed_by {
            let budget = old_sizes.get(caller).copied().unwrap_or(0)
                + callees
                    .iter()
                    .map(|c| old_sizes.get(c).copied().unwrap_or(0))
                    .sum::<usize>();
            let spill_budget = old_spills.get(caller).copied().unwrap_or(0)
                + callees
                    .iter()
                    .map(|c| old_spills.get(c).copied().unwrap_or(0))
                    .sum::<usize>();
            if new_sizes.get(caller).is_some_and(|&new| new < budget)
                && new_spills.get(caller).is_some_and(|&sp| sp <= spill_budget)
            {
                winning_leaves.extend(callees.iter().cloned());
            } else {
                round_rejected = true;
                // If multiple leaves targeted one caller, reject only the largest
                // callee so the remaining leaves can still win on the next round.
                if let Some(worst) = callees
                    .iter()
                    .max_by_key(|c| old_sizes.get(*c).copied().unwrap_or(0))
                {
                    rejected.insert((caller.clone(), worst.clone()));
                }
            }
        }

        if winning_leaves.is_empty() {
            continue;
        }
        if !round_rejected && fits_ram(trial_out.ram_bytes) {
            current = trial;
            current_out = trial_out;
            any_accepted = true;
            continue;
        }

        // Re-emit with only the winning callers when some callers grew.
        let mut filtered = current.clone();
        let win_map: BTreeMap<String, Function> = leaf_map
            .into_iter()
            .filter(|(k, _)| winning_leaves.contains(k))
            .collect();
        for f in &mut filtered.functions {
            inline_into_caller(f, &win_map, &mut tag)?;
        }
        filtered
            .functions
            .retain(|f| !winning_leaves.contains(&f.name));
        verify::verify(&filtered)?;
        let filtered_out = emit_native(&filtered, options, cache)?;
        if fits_ram(filtered_out.ram_bytes) {
            current = filtered;
            current_out = filtered_out;
            any_accepted = true;
        } else {
            for leaf in winning_leaves {
                rejected.insert((unique_caller[&leaf].clone(), leaf));
            }
        }
    }

    // Phase 2: inline tiny 2..=3-callsite private wrappers (<= 12 B) when total CODE shrinks.
    if let Some(sizes) = current_out.function_code_sizes() {
        let mut call_counts = BTreeMap::<String, usize>::new();
        for f in &current.functions {
            for inst in &f.instructions {
                if let Inst::Call { function, .. } = inst {
                    *call_counts.entry(function.clone()).or_default() += 1;
                }
            }
        }
        let mut tiny: Vec<(usize, String)> = current
            .functions
            .iter()
            .filter(|f| {
                let c = call_counts.get(&f.name).copied().unwrap_or(0);
                eligible(&current, f)
                    && (2..=3).contains(&c)
                    && sizes.get(&f.name).is_some_and(|&s| s <= 12)
                    && !f
                        .instructions
                        .iter()
                        .any(|i| matches!(i, Inst::Call { function, .. } if function == &f.name))
            })
            .map(|f| (sizes[&f.name], f.name.clone()))
            .collect();
        tiny.sort();
        for (_, name) in tiny.into_iter().take(6) {
            let Some(callee) = current.functions.iter().find(|f| f.name == name).cloned() else {
                continue;
            };
            let target = BTreeMap::from([(name.clone(), callee)]);
            let mut trial = current.clone();
            let mut touched = false;
            for f in &mut trial.functions {
                if f.name != name {
                    touched |= inline_into_caller(f, &target, &mut tag)?;
                }
            }
            if !touched {
                continue;
            }
            trial.functions.retain(|f| f.name != name);
            // Only drop `name` if no calls to `name` remain anywhere.
            if trial.functions.iter().any(|f| {
                f.instructions
                    .iter()
                    .any(|i| matches!(i, Inst::Call { function, .. } if function == &name))
            }) {
                continue;
            }
            if verify::verify(&trial).is_err() {
                continue;
            }
            let Ok(trial_out) = emit_native(&trial, options, cache) else {
                continue;
            };
            let spills_ok = match (
                trial_out.function_frame_accesses(),
                current_out.function_frame_accesses(),
            ) {
                (Some(new_sp), Some(old_sp)) => {
                    new_sp.values().sum::<usize>() <= old_sp.values().sum::<usize>()
                }
                _ => false,
            };
            if spills_ok
                && matches!((trial_out.cost(), current_out.cost()),
                    (Some((code, ram)), Some((old_code, _))) if code < old_code && fits_ram(ram))
            {
                current = trial;
                current_out = trial_out;
                any_accepted = true;
            }
        }
    }

    if !any_accepted {
        return Ok(None);
    }
    Ok(Some(Lowering {
        program: current,
        options,
        output: current_out,
    }))
}
