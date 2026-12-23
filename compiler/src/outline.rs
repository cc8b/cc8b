//! Choose repeated straight-line sequences for the whole-program size profile.
//! Both CPUs use a three-byte call and a one-byte return. Each backend proves
//! which instructions may move into a leaf and supplies exact encoded sizes.
use std::collections::{BinaryHeap, HashMap};

const MAX_WINDOW: usize = 32;
const CALL: usize = 3;
const RETURN: usize = 1;

pub(crate) struct Group {
    pub starts: Vec<usize>,
    pub length: usize,
    pub saved: usize,
}

/// Apply the same threshold to shared runs and to existing return suffixes.
pub(crate) fn minimum_saving(calls: usize, split_bytes: usize) -> usize {
    calls.div_ceil(2).max(split_bytes)
}

/// Each token identifies one instruction including all operands. None is a
/// hard barrier (label, control transfer, stack operation, unknown size...).
/// Use slices of the token stream as keys so long candidates need no copies.
/// A site immediately followed by an unlabelled return can use a jump
/// and discard that return. Credit it before deciding whether a leaf pays.
#[cfg(test)]
pub(crate) fn plan(
    tokens: &[Option<usize>],
    sizes: &[usize],
    tail: impl Fn(usize) -> bool,
) -> Vec<Group> {
    plan_if(tokens, sizes, tail, |_| true)
}

/// Let a backend decline an extraction after overlaps have been resolved,
/// before reserving its sites. Other candidates can still use those sites.
pub(crate) fn plan_if(
    tokens: &[Option<usize>],
    sizes: &[usize],
    tail: impl Fn(usize) -> bool,
    accept: impl Fn(&Group) -> bool,
) -> Vec<Group> {
    let saving = |bytes: usize, length: usize, starts: &[usize]| {
        let returns = starts.iter().filter(|&&at| tail(at + length)).count();
        ((bytes - CALL) * starts.len() + RETURN * returns).saturating_sub(bytes + RETURN)
    };
    let mut patterns = HashMap::<_, Vec<usize>>::new();
    for start in 0..tokens.len() {
        let mut bytes = 0;
        for (i, token) in tokens[start..].iter().take(MAX_WINDOW).enumerate() {
            let Some(id) = token else { break };
            bytes += sizes[*id];
            // A call that replaces exactly three bytes only costs time.
            if bytes > CALL || bytes == CALL && tail(start + i + 1) {
                patterns
                    .entry((&tokens[start..=start + i], bytes))
                    .or_default()
                    .push(start);
            }
        }
    }

    // Profit is an upper bound until previously selected regions and
    // self-overlaps have been removed. Re-rank partial matches so a large
    // fragment cannot crowd out a more useful intact run. Ties are stable.
    let mut queue = BinaryHeap::new();
    for ((key, bytes), starts) in patterns {
        let saved = saving(bytes, key.len(), &starts);
        if saved > 0 {
            queue.push((saved, bytes, key.len(), std::cmp::Reverse(starts)));
        }
    }
    let mut used = vec![false; tokens.len()];
    let mut groups = Vec::new();
    while let Some((estimate, bytes, length, std::cmp::Reverse(starts))) = queue.pop() {
        let mut available = Vec::new();
        let mut end = 0;
        for &at in &starts {
            if at >= end && !used[at..at + length].contains(&true) {
                available.push(at);
                end = at + length;
            }
        }
        let saved = saving(bytes, length, &available);
        if saved == 0 {
            continue;
        }
        if saved < estimate {
            // Retain overlapping alternatives until selection. A new
            // obstacle can change which member of an overlap should win.
            queue.push((saved, bytes, length, std::cmp::Reverse(starts)));
            continue;
        }
        let group = Group {
            starts: available,
            length,
            saved,
        };
        if accept(&group) {
            for &at in &group.starts {
                used[at..at + length].fill(true);
            }
            groups.push(group);
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_declined_group_does_not_block_profitable_subsequences() {
        let tokens = [Some(0), Some(1), Some(2), None].repeat(3);
        let groups = plan_if(&tokens, &[3, 3, 2], |_| false, |g| g.length < 3);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].length, 2);
        assert_eq!(groups[0].starts, [0, 4, 8]);
        assert_eq!(groups[0].saved, 2);
    }

    #[test]
    fn even_short_sequences_are_useful_when_repeated() {
        let ids = [Some(0), Some(1), None].repeat(4);
        let groups = plan(&ids, &[3, 2], |_| false);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].starts, [0, 3, 6, 9]);
        assert_eq!(groups[0].length, 2);
        assert_eq!(groups[0].saved, 2);
        // Three occurrences only break even.
        assert!(plan(&ids[..9], &[3, 2], |_| false).is_empty());
    }
    #[test]
    fn overlaps_and_barriers_cannot_inflate_profit() {
        assert!(plan(&[Some(0); 5], &[3], |_| false).is_empty());
        assert!(plan(
            &[Some(0), None, Some(0), Some(0), None, Some(0), Some(0)],
            &[3],
            |_| false
        )
        .is_empty());
        let groups = plan(&[Some(0); 6], &[3], |_| false);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].starts, [0, 3]);
        assert_eq!(groups[0].saved, 2);
    }
    #[test]
    fn two_six_byte_tails_are_profitable_only_with_both_returns() {
        let ids = [Some(0), Some(1), None].repeat(2);
        assert!(plan(&ids, &[3, 3], |end| end == 2).is_empty());
        let groups = plan(&ids, &[3, 3], |end| end == 2 || end == 5);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].saved, 1);
    }
}
