//! Whole-image cleanup. Local branch relaxation ran before code sharing, so
//! several cold jumps now fit into a signed byte. Retain JP in hot code: a
//! taken JR costs two more T-states. Never grow any instruction here.
use super::machine::{bytes, Line};
use std::collections::HashMap;

fn falls_through_to(lines: &[&str], target: &str) -> bool {
    lines
        .iter()
        .map_while(|s| s.strip_suffix(':'))
        .any(|label| label == target)
}

// A branch around a single call or tail jump tests exactly the opposite
// condition. No other edge may enter the skipped instruction.
fn conditional(lines: &[&str]) -> Option<String> {
    let branch = lines.first()?.trim();
    let (test, dest) = branch
        .strip_prefix("jr ")
        .or_else(|| branch.strip_prefix("jp "))?
        .split_once(',')?;
    let inverse = match test {
        "z" => "nz",
        "nz" => "z",
        "c" => "nc",
        "nc" => "c",
        _ => return None,
    };
    let (op, target) = lines.get(1)?.trim().split_once(' ')?;
    if !matches!(op, "call" | "jp" | "jr")
        || !target.starts_with("__eb_")
        || target.contains([',', ' ', ';'])
    {
        return None;
    }
    falls_through_to(&lines[2..], dest).then(|| format!("    {op} {inverse},{target}"))
}

pub(super) fn terminal(s: &str) -> bool {
    let s = s.trim();
    s == "ret"
        || s.starts_with("jp (hl)")
        || (s.starts_with("jp ") || s.starts_with("jr ")) && !s.contains(',')
}

pub(super) fn optimize(source: &str, profile: &crate::profile::Profile) -> Option<String> {
    let (header, rest) = source.split_once("__cc8b_code_start:\n")?;
    let (body, tail) = rest.split_once("__cc8b_code_end:\n")?;
    // An extracted helper can collapse to one jump into an existing
    // suffix. Redirect direct callers, provided no table or other code
    // references the helper and no preceding instruction falls through.
    let raw: Vec<_> = body.lines().collect();
    let mut aliases = HashMap::new();
    for w in raw.windows(4) {
        if let (Some(name), Some(dest)) = (w[1].strip_suffix(':'), w[2].trim().strip_prefix("jp "))
        {
            if terminal(w[0])
                && name.starts_with("__eb_z80_outline_")
                && (dest.starts_with("__eb_label_suffix_")
                    || dest.starts_with("__eb_z80_outline_")
                    || dest.starts_with("__eb_fn_"))
                && !dest.contains(',')
                && dest != name
                && w[3].ends_with(':')
            {
                aliases.insert(name, dest);
            }
        }
    }
    if !aliases.is_empty() {
        for &line in &raw {
            if line.ends_with(':') {
                continue;
            }
            for name in line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                if aliases.contains_key(name)
                    && super::outline::direct_call(line) != Some(name)
                    && line.trim().strip_prefix("jp ") != Some(name)
                {
                    aliases.remove(name);
                }
            }
        }
    }
    let mut lines = Vec::new();
    let mut sizes = Vec::new();
    let mut labels = HashMap::new();
    let mut jumps = Vec::new();
    let mut hot = true;
    let mut dead = false;
    let mut saved = 0;
    let mut skip = false;
    for (i, &line) in raw.iter().enumerate() {
        if skip {
            skip = false;
            continue;
        }
        if line
            .strip_suffix(':')
            .is_some_and(|name| aliases.contains_key(name))
        {
            skip = true;
            saved += 3;
            continue;
        }
        if dead && line.trim() == "ret" {
            saved += 1;
            continue;
        }
        // Merging tails can leave several labels on the next instruction.
        // Keep interprocedural tail edges explicit for stack accounting.
        if let Some(("jr" | "jp", args)) = line.trim().split_once(' ') {
            let dest = args.rsplit(',').next()?;
            if dest.starts_with("__eb_label_") && falls_through_to(&raw[i + 1..], dest) {
                saved += bytes(&Line::parse(line))?;
                continue;
            }
        }
        if let Some(replacement) = conditional(&raw[i..]) {
            let target = replacement.split_once(',')?.1;
            if !aliases.contains_key(target) {
                saved += bytes(&Line::parse(line))?;
                sizes.push(bytes(&Line::parse(&replacement))?);
                lines.push(replacement);
                dead = false;
                skip = true;
                continue;
            }
        }
        let rewritten;
        let line = if let Some(target) =
            super::outline::direct_call(line).or_else(|| line.trim().strip_prefix("jp "))
        {
            let tail = super::outline::direct_call(line).is_some()
                && raw.get(i + 1).is_some_and(|s| s.trim() == "ret");
            if tail || aliases.contains_key(target) {
                let op = if tail || line.trim().starts_with("jp ") {
                    "jp"
                } else {
                    "call"
                };
                rewritten = format!(
                    "    {op} {}",
                    aliases.get(target).copied().unwrap_or(target)
                );
                rewritten.as_str()
            } else {
                line
            }
        } else {
            line
        };
        dead = terminal(line);
        if let Some(name) = raw[i].strip_suffix(':') {
            if let Some(name) = name.strip_prefix("__eb_fn_") {
                hot = profile.protects(name);
            }
            if name.starts_with("__eb_z80_outline_") {
                hot = false;
            }
            labels.insert(name, lines.len());
        } else if !hot && line == raw[i] {
            if let Some(args) = raw[i].trim().strip_prefix("jp ") {
                let target = match args.split_once(',') {
                    Some(("nc" | "c" | "z" | "nz", target)) => Some(target),
                    None => Some(args),
                    _ => None,
                };
                if let Some(name) = target.filter(|s| {
                    s.starts_with("__eb_label_")
                        || s.starts_with("__eb_fn_")
                        || s.starts_with("__eb_z80_outline_")
                }) {
                    jumps.push((lines.len(), name));
                }
            }
        }
        sizes.push(bytes(&Line::parse(line))?);
        lines.push(line.to_owned());
    }
    let mut changed = true;
    while changed {
        changed = false;
        let mut pc = 0isize;
        let positions: Vec<_> = sizes
            .iter()
            .map(|&n| {
                let at = pc;
                pc += n as isize;
                at
            })
            .collect();
        for &(i, name) in &jumps {
            if sizes[i] != 3 {
                continue;
            }
            let j = *labels.get(name)?;
            let displacement = positions[j] - positions[i] - 2 - isize::from(j > i);
            if (-128..=127).contains(&displacement) {
                lines[i] = lines[i].replacen("jp ", "jr ", 1);
                sizes[i] = 2;
                changed = true;
                saved += 1;
            }
        }
    }
    (saved > 0).then(|| {
        format!(
            "{header}__cc8b_code_start:\n{}\n__cc8b_code_end:\n{tail}",
            lines.join("\n")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::Profile;
    fn wrap(body: &str) -> String {
        format!("__cc8b_code_start:\n__eb_fn_f:\n{body}__cc8b_code_end:\n")
    }
    #[test]
    fn branch_boundaries_and_hot_jumps() {
        let program = |n| {
            wrap(&format!(
                "    jp z,__eb_label_end\n{}__eb_label_end:\n    ret\n",
                "    nop\n".repeat(n)
            ))
        };
        assert!(optimize(&program(127), &Profile::default())
            .unwrap()
            .contains("jr z,"));
        assert!(optimize(&program(128), &Profile::default()).is_none());
        assert!(optimize(&program(5), &Profile::train([("f", 1)])).is_none());
        let backward = |n| {
            wrap(&format!(
                "__eb_label_head:\n{}    jp nz,__eb_label_head\n    ret\n",
                "    nop\n".repeat(n)
            ))
        };
        assert!(optimize(&backward(126), &Profile::default())
            .unwrap()
            .contains("jr nz,"));
        assert!(optimize(&backward(127), &Profile::default()).is_none());
    }
    #[test]
    fn remove_direct_jumps_across_label_aliases_only() {
        let labels = "__eb_label_a:\n__eb_label_b:\n    ret\n";
        for jump in ["jr ", "jp ", "jr nz,", "jp c,"] {
            let body = wrap(&format!("    {jump}__eb_label_b\n{labels}"));
            assert_eq!(optimize(&body, &Profile::default()).unwrap(), wrap(labels));
        }
        for keep in [
            "djnz __eb_label_b",
            "call __eb_label_b",
            "jr __eb_label_b\n    inc b",
        ] {
            let body = wrap(&format!("    {keep}\n{labels}"));
            assert!(optimize(&body, &Profile::default()).is_none());
        }
    }
    #[test]
    fn skip_one_call_or_jump_inverts_only_a_single_entry_path() {
        for op in ["call", "jp", "jr"] {
            let body = format!("    jr c,__eb_label_done\n    {op} __eb_fn_g\n__eb_label_done:\n    ret\n__eb_fn_g:\n    ret\n");
            let result = optimize(&wrap(&body), &Profile::default()).unwrap();
            assert!(result.contains(&format!("{op} nc,__eb_fn_g")));
            let alternate = body.replace(
                &format!("    {op} __eb_fn_g"),
                &format!("__eb_label_enter:\n    {op} __eb_fn_g"),
            );
            assert!(conditional(&alternate.lines().collect::<Vec<_>>()).is_none());
        }
    }
    #[test]
    fn collapse_trampolines_but_keep_address_taken_and_labelled_returns() {
        let s=wrap("    call __eb_z80_outline_0\n    ret\n__eb_z80_outline_0:\n    jp __eb_label_suffix_7\n__eb_label_suffix_7:\n    ret\n");
        let t = optimize(&s, &Profile::default()).unwrap();
        assert!(!t.contains("outline_0"));
        assert!(t.contains("jp __eb_label_suffix_7\n__eb_label_suffix_7:\n    ret"));
        let with_table = s.replace(
            "__cc8b_code_end:",
            "    dw __eb_z80_outline_0\n__cc8b_code_end:",
        );
        assert!(optimize(&with_table, &Profile::default())
            .unwrap()
            .contains("__eb_z80_outline_0:"));
    }
}
