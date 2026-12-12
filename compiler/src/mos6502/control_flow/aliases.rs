//! Reuse a local's fixed slot for immutable snapshots when no live snapshot
//! crosses a store to that local. This is storage coalescing, not propagation
//! of a later local value into an earlier SSA value.
use super::*;

pub(super) fn local_sources(
    body: &Body,
    live_out: &[BTreeSet<ValueId>],
    copy_sources: &[Option<ValueId>],
) -> Vec<Option<usize>> {
    // Each family is rooted at a particular load, not merely a local name:
    // a later load after a write may safely alias when an earlier snapshot may
    // not. Descendant cast/refinement lifetimes must protect the whole family.
    let count = body.value_types.len();
    let mut origins = vec![None; count];
    let mut resolved = vec![false; count];
    for inst in body.blocks.iter().flat_map(|b| &b.instructions) {
        if let Inst::Load { dest, local, .. } = inst {
            origins[*dest] = Some((*local, *dest));
            resolved[*dest] = true;
        }
    }
    for start in 0..count {
        if resolved[start] {
            continue;
        }
        let mut path = Vec::new();
        let mut current = start;
        while !resolved[current] {
            if path.len() == count {
                return vec![None; count];
            }
            path.push(current);
            let Some(source) = copy_sources[current] else {
                break;
            };
            current = source;
        }
        let root = origins[current];
        for value in path {
            resolved[value] = true;
            origins[value] = root;
        }
    }
    let mut blocked = vec![false; count];
    for (block_id, block) in body.blocks.iter().enumerate() {
        let mut live = live_out[block_id].clone();
        live.extend(block.terminator.operands());
        for inst in block.instructions.iter().rev() {
            if let Inst::Store { local, .. } = inst {
                for &value in &live {
                    if let Some((source_local, root)) = origins[value] {
                        if source_local == *local {
                            blocked[root] = true;
                        }
                    }
                }
            }
            if let Some(dest) = inst.dest() {
                live.remove(&dest);
            }
            live.extend(inst.operands());
        }
    }
    origins
        .into_iter()
        .map(|origin| origin.and_then(|(local, root)| (!blocked[root]).then_some(local)))
        .collect()
}

#[cfg(test)]
mod tests;
