use super::outline::{canonical_aliases, direct_call, leaf, stack_bound};
use std::collections::HashMap;
use std::fmt::Write;

// A suffix already ending in RET is a free subroutine: a second four-byte
// copy pays for a CALL. If both copies end in RET or the same tail JP,
// share the complete ending with a jump and no additional stack word.
pub(super) fn share(source: &str, profile: &crate::profile::Profile) -> Option<String> {
    let (header, rest) = source.split_once("__cc8b_code_start:\n")?;
    let (body, tail) = rest.split_once("__cc8b_code_end:\n")?;
    let aliases = canonical_aliases(header);
    let stack = stack_bound(source)?;
    let lines: Vec<_> = body.lines().collect();
    let mut hot = true;
    let mut keys = HashMap::new();
    let mut sizes = Vec::new();
    let tokens: Vec<_> = lines
        .iter()
        .map(|line| {
            if let Some(name) = line
                .strip_prefix("__eb_fn_")
                .and_then(|s| s.strip_suffix(':'))
            {
                hot = profile.protects(name);
            }
            if line.starts_with("__eb_z80_") {
                hot = !line.starts_with("__eb_z80_outline_")
            }
            if hot {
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
        (s == "ret" || s.starts_with("jp __eb_fn_") || s.starts_with("jp __eb_z80_outline_"))
            .then_some(s)
    };
    let mut ends = HashMap::<_, Vec<_>>::new();
    for i in 0..lines.len() {
        let Some(exit) = end(i) else { continue };
        let mut leaf_only = true;
        for at in (i.saturating_sub(16)..i).rev() {
            if tokens[at].is_none() {
                break;
            }
            leaf_only &= direct_call(lines[at]).is_none();
            ends.entry(&tokens[at..i])
                .or_default()
                .push((at, exit, leaf_only));
        }
    }
    let mut options = Vec::new();
    for at in 0..lines.len() {
        let mut size = 0;
        for i in at..lines.len().min(at + 16) {
            let Some(id) = tokens[i] else { break };
            size += sizes[id];
            if let Some(sites) = ends.get(&tokens[at..=i]) {
                for &(donor, exit, is_leaf) in sites {
                    if donor == at {
                        continue;
                    }
                    let tail = end(i + 1) == Some(exit);
                    if !tail && (!is_leaf || exit != "ret" || stack > 254) {
                        continue;
                    }
                    let bytes = size
                        + if !tail {
                            0
                        } else if exit == "ret" {
                            1
                        } else {
                            3
                        };
                    if bytes > 3 {
                        options.push((std::cmp::Reverse(bytes), donor, at, i + 1, tail));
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
    for (_, donor, at, i, tail) in options {
        let stop = i + usize::from(tail);
        let finish = donor + (i - at) + 1;
        if (donor < stop && at < finish)
            || replaced[donor..finish].contains(&true)
            || keep[at..stop].contains(&true)
            || replaced[at..stop].contains(&true)
        {
            continue;
        }
        replaced[at..stop].fill(true);
        keep[donor..finish].fill(true);
        let name = format!("__eb_label_suffix_{donor}");
        labels.insert(donor, name.clone());
        let op = if tail {
            "jp"
        } else {
            extra = 2;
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
    fn reuse_a_short_returning_leaf_without_allocating_a_second_copy() {
        let block = "    ld a,(512)\n    inc a\n";
        let body=format!("__cc8b_stack_required equ 254\n__cc8b_code_start:\n__eb_fn_main:\n{block}    ld b,a\n    ret\n__eb_fn_read:\n{block}    ret\n__cc8b_code_end:\n");
        let text = share(&body, &Profile::default()).unwrap();
        assert!(text.contains("stack_required equ 256"));
        assert!(text.contains("call __eb_label_suffix_"));
        assert_eq!(text.matches(block).count(), 1);
        assert!(share(&body.replace("254", "255"), &Profile::default()).is_none());
        assert!(share(&body, &Profile::train([("main", 1)])).is_none());
        // Calling a non-leaf suffix would require a new interprocedural proof.
        assert!(share(
            &body.replace("inc a", "call __eb_fn_f"),
            &Profile::default()
        )
        .is_none());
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
