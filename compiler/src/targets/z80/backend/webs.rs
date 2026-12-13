//! Separate independent lifetimes that reuse one physical spill byte.
//!
//! Reaching definitions name writes, not values: executing a loop's write
//! again updates the chosen register again. Writes that reach the same read
//! must share one allocation, so they are joined into a definition/use web.
//! The entry-memory sentinel prevents promotion of any web that might read an
//! externally supplied byte before a defining write. Different webs can use
//! different registers even though the frame allocator gave them the same RAM.
use super::*;

fn root(parents: &mut [usize], mut id: usize) -> usize {
    while parents[id] != id {
        parents[id] = parents[parents[id]];
        id = parents[id];
    }
    id
}

pub(super) fn components(
    accesses: &[Option<(usize, bool)>],
    cell: usize,
    edges: &[Vec<usize>],
) -> Vec<BTreeSet<usize>> {
    let length = accesses.len();
    if length == 0 {
        return Vec::new();
    }
    let mut predecessors = vec![Vec::new(); length];
    for (at, next) in edges.iter().enumerate() {
        for &to in next {
            predecessors[to].push(at);
        }
    }
    let mut reachable = vec![false; length];
    let mut pending = vec![0];
    while let Some(at) = pending.pop() {
        if !reachable[at] {
            reachable[at] = true;
            pending.extend(&edges[at]);
        }
    }
    let mut incoming = vec![BTreeSet::new(); length];
    let mut outgoing = incoming.clone();
    let mut converged = false;
    for _ in 0..=length {
        let mut changed = false;
        for at in 0..length {
            if !reachable[at] {
                continue;
            }
            let mut next: BTreeSet<_> = predecessors[at]
                .iter()
                .flat_map(|&previous| outgoing[previous].iter().copied())
                .collect();
            if at == 0 {
                next.insert(length);
            }
            let output = if accesses[at].is_some_and(|a| a.0 == cell && a.1) {
                BTreeSet::from([at])
            } else {
                next.clone()
            };
            changed |= incoming[at] != next || outgoing[at] != output;
            incoming[at] = next;
            outgoing[at] = output;
        }
        if !changed {
            converged = true;
            break;
        }
    }
    if !converged {
        return Vec::new();
    }
    let mut parents: Vec<_> = (0..=length).collect();
    for (at, access) in accesses.iter().enumerate() {
        if !access.is_some_and(|a| a.0 == cell && !a.1) || !reachable[at] {
            continue;
        }
        if let Some(&first) = incoming[at].first() {
            for &definition in &incoming[at] {
                let left = root(&mut parents, first);
                let right = root(&mut parents, definition);
                parents[right] = left;
            }
        }
    }
    let unknown = root(&mut parents, length);
    let mut groups = BTreeMap::<usize, BTreeSet<usize>>::new();
    let mut read_groups = BTreeSet::new();
    for (at, access) in accesses.iter().enumerate() {
        let Some(access) = access.filter(|a| a.0 == cell && reachable[at]) else {
            continue;
        };
        let definition = if access.1 {
            at
        } else {
            let Some(&definition) = incoming[at].first() else {
                continue;
            };
            definition
        };
        let id = root(&mut parents, definition);
        if id == unknown {
            continue;
        }
        groups.entry(id).or_default().insert(at);
        if !access.1 {
            read_groups.insert(id);
        }
    }
    groups
        .into_iter()
        .filter_map(|(id, group)| read_groups.contains(&id).then_some(group))
        .collect()
}
