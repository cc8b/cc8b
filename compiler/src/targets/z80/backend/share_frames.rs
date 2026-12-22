//! Place unrelated frames so repeated code can use identical RAM operands.
//! This is only a hint for a fresh lowering. No assembled address is patched.
use super::{
    layout::{self, Frame},
    outline,
};
use crate::c99::ir::Program;
use std::collections::{BTreeMap, HashMap};

// (other function, required base displacement) -> matching window count.
// These are hints only. The outliner still requires exact physical aliases.
type Affinity = BTreeMap<(usize, isize), usize>;

// Group short runs of straight-line instructions by their spelling relative
// to the first frame reference. Only runs from one frame can be shifted
// by a single displacement. Overlapping windows favor longer matching runs.
fn affinities(program: &Program, frames: &[Frame], code: &str) -> Vec<Affinity> {
    let mut offsets = HashMap::new();
    for (id, (f, frame)) in program.functions.iter().zip(frames).enumerate() {
        for (i, &at) in frame.locals.iter().enumerate() {
            offsets.insert(layout::local(f, i), (id, at));
        }
        for (i, at) in frame.values.iter().enumerate() {
            if let Some(at) = at {
                offsets.insert(layout::value(f, i), (id, *at));
            }
        }
    }
    matching_runs(code, &offsets, frames.len())
}

fn matching_runs(
    code: &str,
    offsets: &HashMap<String, (usize, usize)>,
    functions: usize,
) -> Vec<Affinity> {
    let mut groups = HashMap::<String, Vec<(usize, usize)>>::new();
    let aliases = HashMap::new();
    let input: Vec<_> = code
        .lines()
        .map(|line| {
            let (text, _) = outline::leaf(line, &aliases)?;
            let token = text
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '+')
                .find(|s| s.starts_with("__eb_value_") || s.starts_with("__eb_local_"));
            let Some(token) = token else {
                return Some((text, None));
            };
            let (name, offset) = token.split_once('+').unwrap_or((token, "0"));
            let &(id, at) = offsets.get(name)?;
            Some((
                text.replace(token, "@"),
                Some((id, at + offset.parse::<usize>().ok()?)),
            ))
        })
        .collect();
    for i in 0..input.len() {
        let mut key = String::new();
        let mut first = None;
        for (k, entry) in input[i..].iter().take(5).enumerate() {
            let Some((text, slot)) = entry else {
                break;
            };
            key.push_str(text);
            if let Some((id, at)) = *slot {
                let (owner, base) = *first.get_or_insert((id, at));
                if id != owner {
                    break;
                }
                key.push_str(&(at as isize - base as isize).to_string());
            }
            key.push('\n');
            if let Some(origin) = first.filter(|_| k != 0) {
                groups.entry(key.clone()).or_default().push(origin);
            }
        }
    }
    let mut result = vec![Affinity::new(); functions];
    // Bound pair enumeration for very common instruction pairs.
    for hits in groups.values().filter(|v| v.len() > 1 && v.len() <= 64) {
        for &(id, at) in hits {
            for &(other, offset) in hits {
                if id != other {
                    let delta = offset as isize - at as isize;
                    *result[id].entry((other, delta)).or_default() += 1;
                }
            }
        }
    }
    result
}

pub(super) fn arrange(program: &Program, frames: &mut [Frame], code: &str) -> Result<bool, String> {
    let preferences = affinities(program, frames, code);
    if preferences.iter().all(Affinity::is_empty) {
        return Ok(false);
    }
    let (graph, order) = layout::call_order(program)?;
    let old: Vec<_> = frames.iter().map(|f| f.base).collect();
    place(
        frames,
        &graph,
        &order,
        layout::arena_alignment(program),
        &preferences,
    );
    Ok(frames.iter().zip(old).any(|(frame, old)| frame.base != old))
}

// On every call edge the caller ends at or below the callee's base.
// Keeping this true on direct edges also protects every transitive caller.
fn place(
    frames: &mut [Frame],
    graph: &[Vec<usize>],
    order: &[usize],
    alignment: usize,
    preferences: &[Affinity],
) {
    let extent = frames.iter().map(|f| f.base + f.size).max().unwrap_or(0);
    let mut callers = vec![Vec::new(); frames.len()];
    // Start from the latest legal base of every frame. Sizes and extent
    // are already multiples of the arena alignment.
    for &i in order {
        for &child in &graph[i] {
            callers[child].push(i);
        }
        frames[i].base = graph[i]
            .iter()
            .map(|&c| frames[c].base)
            .min()
            .unwrap_or(extent)
            - frames[i].size;
    }
    let mut order: Vec<_> = (0..frames.len())
        .filter(|&i| !preferences[i].is_empty())
        .collect();
    order.sort_by_key(|&id| std::cmp::Reverse(preferences[id].values().sum::<usize>()));
    // Only accept strictly stronger matches. Bound work on deep graphs,
    // even if the placement has not converged.
    for _ in 0..4 {
        let mut changed = false;
        for &id in &order {
            let min = callers[id]
                .iter()
                .map(|&c| frames[c].base + frames[c].size)
                .max()
                .unwrap_or(0);
            let max = graph[id]
                .iter()
                .map(|&c| frames[c].base)
                .min()
                .unwrap_or(extent)
                - frames[id].size;
            let mut votes = BTreeMap::<usize, usize>::new();
            for (&(neighbor, delta), weight) in &preferences[id] {
                if let Some(at) = frames[neighbor].base.checked_add_signed(delta) {
                    if (min..=max).contains(&at) && at % alignment == 0 {
                        *votes.entry(at).or_default() += weight;
                    }
                }
            }
            let prior = frames[id].base;
            if let Some((&at, &weight)) = votes.iter().max_by_key(|(_, weight)| *weight) {
                if weight > votes.get(&prior).copied().unwrap_or(0) {
                    frames[id].base = at;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_runs_are_relative_to_the_first_slot() {
        let offsets = HashMap::from([
            ("__eb_local_left_0".to_owned(), (0, 0)),
            ("__eb_value_right_1".to_owned(), (1, 5)),
        ]);
        let runs = matching_runs(
            "    ld a,(__eb_local_left_0+2)\n    inc a\n    ret\n    ld a,(__eb_value_right_1)\n    inc a\n    ret\n",
            &offsets,
            2,
        );
        assert_eq!(runs[0], Affinity::from([((1, 3), 1)]));
        assert_eq!(runs[1], Affinity::from([((0, -3), 1)]));
        let split = matching_runs(
            "    ld a,(__eb_local_left_0+2)\nlabel:\n    inc a\n    ret\n    ld a,(__eb_value_right_1)\n    inc a\n",
            &offsets,
            2,
        );
        assert!(split.iter().all(Affinity::is_empty));
    }

    #[test]
    fn shared_callee_stays_above_both_paths_even_with_conflicting_hints() {
        // A diamond with two bytes of slack on the shorter path.
        let graph = [vec![1, 2], vec![3], vec![3], vec![]];
        let mut frames = [(0, 2), (2, 4), (2, 2), (6, 2)].map(|(base, size)| Frame {
            base,
            size,
            ..Frame::default()
        });
        let hints = [
            Affinity::new(),
            Affinity::new(),
            Affinity::from([((0, 0), 12), ((3, 0), 9), ((1, 1), 7), ((1, 0), 1)]),
            Affinity::new(),
        ];
        place(&mut frames, &graph, &[3, 2, 1, 0], 2, &hints);
        // Only the weakest match respects both the call graph and alignment.
        assert_eq!(frames.map(|f| f.base), [0, 2, 2, 6]);
    }
}
