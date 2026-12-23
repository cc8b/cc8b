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

/// Count direct callers without recursively expanding the call graph.
/// Charge one extra visit inside a loop, even for overlapping backedges.
/// A single prefix maximum covers all the intervals in linear time.
pub(super) fn estimate<'a>(
    lines: &[&'a str],
    classify: impl Fn(&'a str) -> Site<'a>,
) -> Vec<usize> {
    let mut labels = HashMap::new();
    let mut incoming = HashMap::new();
    let mut ends = vec![0; lines.len()];
    let mut entries = Vec::new();
    for (at, &line) in lines.iter().enumerate() {
        match classify(line) {
            Site::Entry(name) => {
                labels.clear();
                entries.push((at, name));
            }
            Site::Label(name) => {
                labels.insert(name, at);
            }
            Site::Transfer(name) => *incoming.entry(name).or_insert(0) += 1,
            Site::Branch(name) => {
                if let Some(&start) = labels.get(name) {
                    ends[start] = at;
                }
            }
            Site::Other => {}
        }
    }
    let mut entries = entries.into_iter().peekable();
    let mut end = 0;
    let mut weight = 1;
    for (at, last) in ends.iter_mut().enumerate() {
        if let Some((_, label)) = entries.next_if(|(start, _)| *start == at) {
            weight = incoming.get(label).copied().unwrap_or(1);
        }
        end = end.max(*last);
        *last = weight * (1 + usize::from(at < end));
    }
    ends
}
