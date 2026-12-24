//! Static call costs for code sharing. Each target identifies routine
//! boundaries, incoming transfers (including tail calls) and local edges.
//! These weights are a ranking heuristic, never an execution bound.
use std::collections::HashMap;

pub(super) enum Site<'a> {
    Entry(&'a str),
    Label(&'a str),
    Transfer(&'a str),
    Branch(&'a str),
    Other,
}

/// Count direct sites and charge an extra visit when a site or a caller
/// is inside a loop. A wrapper must not hide the cost of a new helper call.
/// Propagate loop membership once per routine, never a product of trip counts.
pub(super) fn estimate<'a>(
    lines: &[&'a str],
    classify: impl Fn(&'a str) -> Site<'a>,
) -> Vec<usize> {
    let mut labels = HashMap::new();
    let mut entries = Vec::new();
    let mut calls = Vec::new();
    let mut weights = vec![0; lines.len()];
    for (at, &line) in lines.iter().enumerate() {
        match classify(line) {
            Site::Entry(name) => {
                labels.clear();
                entries.push((at, name));
            }
            Site::Label(name) => {
                labels.insert(name, at);
            }
            Site::Transfer(name) => calls.push((at, entries.last().map(|&(_, f)| f), name)),
            Site::Branch(name) => {
                if let Some(&start) = labels.get(name) {
                    weights[start] = at;
                }
            }
            Site::Other => {}
        }
    }
    // The prefix maximum merges overlapping and nested backedges.
    let mut end = 0;
    for (at, weight) in weights.iter_mut().enumerate() {
        end = end.max(*weight);
        *weight = 1 + usize::from(at < end);
    }

    #[derive(Default)]
    struct Routine<'a> {
        incoming: usize,
        callees: Vec<&'a str>,
        repeated: bool,
    }
    let mut routines = HashMap::<_, Routine>::new();
    let mut pending = Vec::new();
    for (at, caller, callee) in calls {
        routines.entry(callee).or_default().incoming += 1;
        if weights[at] > 1 {
            pending.push(callee);
        } else if let Some(name) = caller {
            routines.entry(name).or_default().callees.push(callee);
        }
    }
    while let Some(name) = pending.pop() {
        let routine = routines
            .get_mut(name)
            .expect("every call has an incoming count");
        if !routine.repeated {
            routine.repeated = true;
            pending.append(&mut routine.callees);
        }
    }

    let mut entries = entries.into_iter().peekable();
    while let Some((start, name)) = entries.next() {
        let Some(routine) = routines.get(name) else {
            continue;
        };
        let end = entries.peek().map_or(lines.len(), |&(at, _)| at);
        for weight in &mut weights[start..end] {
            // A loop inside an already repeated callee gets no second
            // multiplier. Keep the old direct-site count for uncapped fan-in.
            let visits = if routine.repeated { 2 } else { *weight };
            *weight = routine.incoming.max(1) * visits;
        }
    }
    weights
}
