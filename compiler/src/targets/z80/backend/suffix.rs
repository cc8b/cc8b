use super::outline::{
    branch_test, call_weights, canonical_aliases, direct_call, leaf, minimum_saving, stack_bound,
};
use std::collections::HashMap;
use std::fmt::Write;

// A suffix already ending in RET is a free subroutine: a second four-byte
// copy pays for a CALL. If both copies end in RET or jump to the same label,
// share the complete ending with a jump and no additional stack word.
pub(super) fn share(source: &str, profile: &crate::profile::Profile) -> Option<String> {
    let (header, rest) = source.split_once("__cc8b_code_start:\n")?;
    let (body, tail) = rest.split_once("__cc8b_code_end:\n")?;
    let aliases = canonical_aliases(header);
    let stack = stack_bound(source)?;
    let lines: Vec<_> = body.lines().collect();
    // A protected function can lend its existing ending at no cost: a
    // label adds neither instructions nor stack traffic on the hot path.
    // Keep startup and runtime helpers outside the candidate set entirely.
    let mut eligible = false;
    let mut hot = false;
    let mut protected = Vec::with_capacity(lines.len());
    let mut keys = HashMap::new();
    let mut sizes = Vec::new();
    let tokens: Vec<_> = lines
        .iter()
        .map(|line| {
            if let Some(name) = line
                .strip_prefix("__eb_fn_")
                .and_then(|s| s.strip_suffix(':'))
            {
                eligible = true;
                hot = profile.protects(name);
            }
            if line.starts_with("__eb_z80_") {
                eligible = line.starts_with("__eb_z80_outline_");
                hot = false;
            }
            protected.push(hot);
            if !eligible {
                return None;
            }
            let (name, size) = if direct_call(line).is_some() {
                (line.to_string(), 3)
            } else {
                leaf(line, &aliases)?
            };
            Some(*keys.entry(name).or_insert_with(|| {
                sizes.push(size);
                sizes.len() - 1
            }))
        })
        .collect();
    let end = |at: usize| {
        let s = lines.get(at)?.trim();
        if s == "ret" {
            return Some(("ret", 1));
        }
        let (op, target) = s.split_once(' ')?;
        let size = match op {
            "jp" => 3,
            "jr" => 2,
            _ => return None,
        };
        (target.starts_with("__eb_fn_")
            || target.starts_with("__eb_z80_outline_")
            || target.starts_with("__eb_label_"))
        .then_some((target, size))
    };
    let label_base = body
        .lines()
        .filter(|l| l.starts_with("__eb_label_suffix_"))
        .count();
    let mut ends = HashMap::<_, Vec<_>>::new();
    for i in 0..lines.len() {
        let mut exits = Vec::new();
        if let Some((exit, _)) = end(i) {
            exits.push((exit, i + 1));
        } else if lines[i]
            .strip_suffix(':')
            .is_some_and(|t| t.starts_with("__eb_label_"))
        {
            let mut k = i;
            while let Some(lbl) = lines
                .get(k)
                .and_then(|s| s.strip_suffix(':'))
                .filter(|t| t.starts_with("__eb_label_"))
            {
                k += 1;
                exits.push((lbl, k));
            }
            for (_, stop_k) in &mut exits {
                *stop_k = k;
            }
        }
        if exits.is_empty() {
            continue;
        }
        let mut leaf_only = true;
        for at in (i.saturating_sub(32)..i).rev() {
            if tokens[at].is_none() {
                break;
            }
            leaf_only &= direct_call(lines[at]).is_none();
            for &(exit, donor_stop) in &exits {
                ends.entry(&tokens[at..i])
                    .or_default()
                    .push((at, exit, leaf_only, donor_stop));
            }
        }
    }
    let mut block_rank = vec![usize::MAX; lines.len()];
    {
        let mut start = 0usize;
        let mut is_fn = false;
        for idx in 0..=lines.len() {
            let boundary = idx == lines.len()
                || (lines[idx].ends_with(':')
                    && (lines[idx].starts_with("__eb_fn_") || lines[idx].starts_with("__eb_z80_")));
            if boundary {
                if idx > start {
                    let rank = (idx - start) + if is_fn { 0 } else { 10_000 };
                    block_rank[start..idx].fill(rank);
                }
                if idx < lines.len() {
                    start = idx;
                    is_fn = lines[idx].starts_with("__eb_fn_");
                }
            }
        }
    }
    let weights = call_weights(&lines);
    let mut options = Vec::new();
    for at in 0..lines.len() {
        // Tokens never cross a label, so the first instruction determines
        // protection for the entire replacement, including its exit.
        if protected[at] {
            continue;
        }
        let mut size = 0;
        for i in at..lines.len().min(at + 32) {
            let Some(id) = tokens[i] else { break };
            size += sizes[id];
            if let Some(sites) = ends.get(&tokens[at..=i]) {
                let split = if branch_test(&lines, i) { sizes[id] } else { 0 };
                let minimum = minimum_saving(weights[at], split);
                for &(donor, exit, is_leaf, donor_stop) in sites {
                    if donor == at {
                        continue;
                    }
                    // A near and a far jump can share a destination. Charge
                    // only the original bytes at the site being replaced.
                    let removed = end(i + 1)
                        .filter(|&(target, _)| target == exit)
                        .map_or(0, |(_, bytes)| bytes);
                    let tail = removed != 0;
                    let call_to_tail = !tail
                        && is_leaf
                        && (exit.starts_with("__eb_fn_") || exit.starts_with("__eb_z80_outline_"))
                        && lines
                            .get(i + 1)
                            .and_then(|l| direct_call(l))
                            .is_some_and(|target| target == exit);
                    // An ordinary CALL inside a shared helper adds a round
                    // trip on every path into it. Tail transfers and an
                    // existing call redirected through a suffix are free.
                    if !tail
                        && !call_to_tail
                        && (!is_leaf || exit != "ret" || stack > 254 || size < 3 + minimum)
                    {
                        continue;
                    }
                    let bytes = size + if call_to_tail { 3 } else { removed };
                    if bytes > 3 {
                        options.push((
                            std::cmp::Reverse(bytes),
                            !protected[donor],
                            block_rank[donor],
                            donor,
                            donor_stop,
                            at,
                            i + 1,
                            tail,
                            call_to_tail,
                        ));
                    }
                }
            }
        }
    }
    options.sort_unstable();
    let mut keep = vec![false; lines.len()];
    let mut replaced = vec![false; lines.len()];
    let mut plan = HashMap::new();
    let mut labels = HashMap::new();
    let mut extra = 0;
    for (_, _, _, donor, finish, at, i, tail, call_to_tail) in options {
        let stop = i + usize::from(tail || call_to_tail);
        if (donor < stop && at < finish)
            || replaced[donor..finish].contains(&true)
            || keep[at..stop].contains(&true)
            || replaced[at..stop].contains(&true)
        {
            continue;
        }
        replaced[at..stop].fill(true);
        keep[donor..finish].fill(true);
        let name = if label_base == 0 {
            format!("__eb_label_suffix_{donor}")
        } else {
            format!("__eb_label_suffix_r{label_base}_{donor}")
        };
        labels.insert(donor, name.clone());
        let op = if tail {
            "jp"
        } else {
            if !call_to_tail {
                extra = 2;
            }
            "call"
        };
        plan.insert(at, (stop, format!("    {op} {name}")));
    }
    if plan.is_empty() {
        return None;
    }
    let mut s = String::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some(label) = labels.get(&i) {
            writeln!(s, "{label}:").unwrap();
        }
        if let Some((stop, command)) = plan.get(&i) {
            writeln!(s, "{command}").unwrap();
            i = *stop;
        } else {
            writeln!(s, "{}", lines[i]).unwrap();
            i += 1;
        }
    }
    let header = header.replacen(
        &format!("__cc8b_stack_required equ {stack}\n"),
        &format!("__cc8b_stack_required equ {}\n", stack + extra),
        1,
    );
    Some(format!(
        "{header}__cc8b_code_start:\n{s}__cc8b_code_end:\n{tail}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::Profile;

    #[test]
    fn borrowing_a_return_suffix_accounts_for_a_split_bit_test() {
        let share_before = |exit: &str| {
            let check = "    ld a,31\n    bit 2,a\n";
            let source = format!(
                "__cc8b_stack_required equ 32\n__cc8b_code_start:\n\
                 __eb_fn_f:\n{check}    ret {exit}\n    xor a\n    ret\n\
                 __eb_fn_test:\n{check}    ret\n__cc8b_code_end:\n"
            );
            share(&source, &Profile::default())
        };
        assert!(share_before("nz").is_none());
        assert!(share_before("nc").is_some());
    }

    #[test]
    fn sharing_accounts_for_incoming_calls_to_functions_and_helpers() {
        for helper in ["__eb_z80_outline_0", "__eb_fn_worker"] {
            let trial = |block: &str, after: &str| {
                let source = format!(
                    "__cc8b_stack_required equ 32\n__cc8b_code_start:\n\
                 __eb_fn_f:\n    call {helper}\n    call {helper}\n    jp {helper}\n\
                 __eb_fn_read:\n{block}    ret\n\
                 {helper}:\n{block}{after}    ret\n__cc8b_code_end:\n"
                );
                share(&source, &Profile::train([("read", 1)]))
            };
            // Three callers would each pay an extra round trip for one byte.
            let short = "    ld a,(512)\n    inc a\n";
            assert!(trial(short, "    ld b,a\n").is_none());
            let longer = trial(&format!("{short}    inc a\n"), "    ld b,a\n").unwrap();
            assert!(longer.contains(&format!("{helper}:\n    call __eb_label_suffix_")));
            assert!(longer.contains("stack_required equ 34"));
            // A tail jump adds no return address.
            let tail = trial(short, "").unwrap();
            assert!(tail.contains(&format!("{helper}:\n    jp __eb_label_suffix_")));
            assert!(tail.contains("stack_required equ 32"));
        }
    }

    #[test]
    fn reuse_a_short_returning_leaf_without_allocating_a_second_copy() {
        let block = "    ld a,(512)\n    inc a\n";
        let body=format!("__cc8b_stack_required equ 254\n__cc8b_code_start:\n__eb_fn_main:\n{block}    ld b,a\n    ret\n__eb_fn_read:\n{block}    ret\n__cc8b_code_end:\n");
        let text = share(&body, &Profile::default()).unwrap();
        assert!(text.contains("stack_required equ 256"));
        assert!(text.contains("call __eb_label_suffix_"));
        assert_eq!(text.matches(block).count(), 1);
        assert!(share(&body.replace("254", "255"), &Profile::default()).is_none());
        assert!(share(&body, &Profile::train([("main", 1)])).is_none());
        let text = share(&body, &Profile::train([("read", 1)])).unwrap();
        assert!(text.contains("__eb_fn_main:\n    call __eb_label_suffix_"));
        let read = text.split_once("__eb_fn_read:\n").unwrap().1;
        assert!(read.starts_with("__eb_label_suffix_"));
        assert!(read.ends_with(&format!(":\n{block}    ret\n__cc8b_code_end:\n")));
        // Calling a non-leaf suffix would require a new interprocedural proof.
        assert!(share(
            &body.replace("inc a", "call __eb_fn_f"),
            &Profile::default()
        )
        .is_none());
    }

    #[test]
    fn local_exits_share_only_when_the_same_unconditional_edge_pays() {
        let body = "__cc8b_stack_required equ 256\n__cc8b_code_start:\n__eb_fn_f:\n    ld a,1\n    jp __eb_label_x\n__eb_label_y:\n    ld a,1\n    jr __eb_label_x\n__eb_label_x:\n    ret\n__cc8b_code_end:\n";
        let share_size = |s: &str| share(s, &Profile::default());
        assert_eq!(share_size(body).unwrap().matches("ld a,1").count(), 1);
        assert!(share_size(&body.replace("jr ", "jr nz,")).is_none());
        assert!(share_size(&body.replace("jr __eb_label_x", "jr __eb_label_y")).is_none());
        assert!(share_size(&body.replace("jp ", "jr ").replace("ld a,1", "inc a")).is_none());
    }

    #[test]
    fn identical_terminal_sequences_use_no_extra_stack() {
        let body = "__cc8b_stack_required equ 256\n__cc8b_code_start:\n__eb_fn_f:\n    ld a,1\n    jp __eb_fn_g\n__eb_fn_h:\n    ld a,1\n    jp __eb_fn_g\n__cc8b_code_end:\n";
        let text = share(body, &Profile::default()).unwrap();
        assert!(text.contains("jp __eb_label_suffix_"));
        assert_eq!(text.matches("jp __eb_fn_g").count(), 1);
        assert!(share(
            &body.replacen("jp __eb_fn_g", "jp __eb_fn_k", 1),
            &Profile::default()
        )
        .is_none());
    }
}
