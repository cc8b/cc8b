//! Try smaller IX windows using measured native costs after full cleanup.
//!
//! Replacing a two-access window is often profitable for distant fields, but
//! can grow a compact sequential HL walk. Every trial therefore uses the normal
//! function-wide register/flag liveness, private-store DCE and branch layout,
//! then accepts only a strict byte reduction with valid relative displacements.
//! The accepted legacy IX result is the starting point, so a new search never
//! gives up savings already delivered by the previous selector.
use super::*;

fn text(lines: &[Line]) -> String {
    lines.iter().map(Line::text).collect::<Vec<_>>().join("\n")
}

fn clean(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Option<(Vec<Line>, usize)> {
    let source = text(lines);
    let mut cleanup = options.clone();
    // Do not recursively enter this search (or the legacy IX selector).
    cleanup.indexed_addressing = false;
    cleanup.indexed_trials = false;
    let source = clean_with_options(&source, slots.values, &BTreeSet::new(), &cleanup);
    let bytes = encoded_bytes(&source)?;
    let lines: Vec<_> = source.lines().map(Line::parse).collect();
    relative_ranges_valid(&lines).then_some((lines, bytes))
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
    // only a trial priority; actual native byte costs decide every acceptance.
    result.sort_by_key(|candidate| std::cmp::Reverse(candidate.accesses));
    result
}

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    if !slots.retain_private || has_indexed(lines) {
        return lines.to_vec();
    }
    let Some(mut size) = encoded_bytes(&text(lines)) else {
        return lines.to_vec();
    };
    let mut current = lines.to_vec();
    let legacy = super::apply(lines, slots, options);
    if legacy != current {
        if let Some((cleaned, cost)) = clean(&legacy, slots, options) {
            if cost <= size {
                current = cleaned;
                size = cost;
            }
        }
    }
    let mut budget = 128usize;
    for _ in 0..16 {
        let memory = Slots::with_options(slots.values, &BTreeSet::new(), &current, options);
        if !memory.retain_private || budget == 0 {
            break;
        }
        let mut best: Option<(Vec<Line>, usize)> = None;
        for candidate in candidates(&current, &memory, options) {
            if budget == 0 {
                break;
            }
            budget -= 1;
            let mut rewritten = current[..candidate.start].to_vec();
            rewritten.extend(candidate.replacement);
            rewritten.extend_from_slice(&current[candidate.end..]);
            if let Some((cleaned, cost)) = clean(&rewritten, &memory, options) {
                if cost < size && best.as_ref().is_none_or(|(_, old)| cost < *old) {
                    best = Some((cleaned, cost));
                }
            }
        }
        let Some((selected, cost)) = best else { break };
        current = selected;
        size = cost;
    }
    current
}
