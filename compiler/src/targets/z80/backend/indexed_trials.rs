//! Try smaller IX windows using measured native costs after full cleanup.
//!
//! Replacing a two-access window is often profitable for distant fields, but
//! can grow a compact sequential HL walk. Every trial therefore uses the normal
//! function-wide register/flag liveness, private-store DCE and branch layout,
//! then accepts smaller code, or an equal size with a proven T-state saving.
//! The accepted legacy IX result is the starting point, so a new search never
//! gives up savings already delivered by the previous selector.
use super::*;
use timing::FunctionCost;

// Instructions are a diagnostic, never a speed proxy. Keep the old selection
// on size ties unless both straight-line timings are known.
fn better(new: FunctionCost, old: FunctionCost) -> bool {
    new.bytes < old.bytes
        || new.bytes == old.bytes
            && matches!((new.t_states,old.t_states), (Some(a),Some(b)) if a < b)
}

fn text(lines: &[Line]) -> String {
    lines.iter().map(Line::text).collect::<Vec<_>>().join("\n")
}

fn clean(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Option<(Vec<Line>, FunctionCost)> {
    let source = text(lines);
    let mut cleanup = options.clone();
    // Do not recursively enter this search (or the legacy IX selector).
    cleanup.indexed_addressing = false;
    cleanup.indexed_trials = false;
    let source = clean_with_options(&source, slots.values, &BTreeSet::new(), &cleanup);
    let lines: Vec<_> = source.lines().map(Line::parse).collect();
    let cost = timing::cost(&lines)?;
    relative_ranges_valid(&lines).then_some((lines, cost))
}

struct Candidate {
    start: usize,
    end: usize,
    replacement: Vec<Line>,
    accesses: usize,
}

fn candidates(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Candidate> {
    let constants = constant_inputs(lines, slots, options);
    let labels = lines
        .iter()
        .filter_map(|line| match line {
            Line::Label(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let mut ranges = vec![];
    let mut start = 0;
    for (at, line) in lines.iter().enumerate() {
        if boundary(line) {
            ranges.push(start..at);
            start = at + 1;
        }
    }
    ranges.push(start..lines.len());
    let mut result = vec![];
    for range in ranges {
        let block = &lines[range.clone()];
        if block.is_empty() || has_indexed(block) {
            continue;
        }
        let state = analyze_block(block, slots, options, &labels, constants[range.start]);
        for base in state.bases.iter().filter(|base| base.accesses.len() >= 2) {
            result.push(Candidate {
                start: range.start,
                end: range.end,
                replacement: rewrite_block(block, base),
                accesses: base.accesses.len(),
            });
        }
    }
    // Stable ordering makes the bounded search reproducible. More accesses are
    // only a trial priority; native bytes and T-states decide acceptance.
    result.sort_by_key(|candidate| std::cmp::Reverse(candidate.accesses));
    result
}

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    if !slots.retain_private || has_indexed(lines) {
        return lines.to_vec();
    }
    let Some(mut current_cost) = timing::cost(lines) else {
        return lines.to_vec();
    };
    let mut current = lines.to_vec();
    let legacy = super::apply(lines, slots, options);
    if legacy != current {
        if let Some((cleaned, cost)) = clean(&legacy, slots, options) {
            if cost.bytes <= current_cost.bytes && !better(current_cost, cost) {
                current = cleaned;
                current_cost = cost;
            }
        }
    }
    let mut budget = 128usize;
    for _ in 0..16 {
        let memory = Slots::with_options(slots.values, &BTreeSet::new(), &current, options);
        if !memory.retain_private || budget == 0 {
            break;
        }
        let mut best: Option<(Vec<Line>, FunctionCost)> = None;
        for candidate in candidates(&current, &memory, options) {
            if budget == 0 {
                break;
            }
            budget -= 1;
            let mut rewritten = current[..candidate.start].to_vec();
            rewritten.extend(candidate.replacement);
            rewritten.extend_from_slice(&current[candidate.end..]);
            if let Some((cleaned, cost)) = clean(&rewritten, &memory, options) {
                if better(cost, current_cost)
                    && best.as_ref().is_none_or(|(_, old)| better(cost, *old))
                {
                    best = Some((cleaned, cost));
                }
            }
        }
        let Some((selected, cost)) = best else { break };
        current = selected;
        current_cost = cost;
    }
    // A single field in each arm of a branch may be cheap if the IX load
    // is shared. Try the accepted windows and an independent dense selection.
    // Never mix new window choices into an already shared live range.
    let dense = super::select(lines, slots, options, 1);
    for shared in [
        flow::share(&current, slots, options),
        flow::share(&dense, slots, options),
    ]
    .into_iter()
    .flatten()
    {
        if let Some((cleaned, cost)) = clean(&shared, slots, options) {
            if better(cost, current_cost) {
                current = cleaned;
                current_cost = cost;
            }
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ties_use_known_t_states_even_if_the_faster_listing_is_longer_by_count() {
        let slow = FunctionCost {
            bytes: 4,
            instructions: 2,
            t_states: Some(26),
        };
        let fast = FunctionCost {
            bytes: 4,
            instructions: 3,
            t_states: Some(21),
        };
        let unknown = FunctionCost {
            t_states: None,
            ..slow
        };
        assert!(better(fast, slow));
        assert!(!better(slow, fast));
        assert!(!better(unknown, fast));
        assert!(!better(fast, unknown));
    }
}
