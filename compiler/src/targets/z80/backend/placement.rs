//! Place whole functions along tail-call chains after outlining. A function
//! ending in JP to the very next entry can fall through without touching the
//! stack. Keep runtime sections, tables, and all entry labels intact.
use super::finish::terminal as closed;
use super::machine::{relative_ranges_valid, Line};
use std::collections::HashMap;
use std::ops::Range;

fn entry(line: &str) -> Option<&str> {
    line.strip_suffix(':')
        .filter(|s| s.starts_with("__eb_fn_") || s.starts_with("__eb_z80_outline_"))
}

pub(super) fn optimize(source: &str) -> Option<String> {
    let (head, rest) = source.split_once("__cc8b_code_start:\n")?;
    let (code, tail) = rest.split_once("__cc8b_code_end:\n")?;
    let mut lines: Vec<_> = code.lines().collect();
    let end = lines
        .iter()
        .position(|l| l.starts_with("__eb_z80_") || l.starts_with("__eb_contract_fail:"))
        .unwrap_or(lines.len());
    let helpers = lines
        .iter()
        .position(|l| l.starts_with("__eb_z80_outline_"))
        .unwrap_or(lines.len());
    let end = if helpers > end && helpers < lines.len() {
        lines[end..].rotate_left(helpers - end);
        end + lines.len() - helpers
    } else {
        end
    };
    let mut starts: Vec<_> = lines[..end]
        .iter()
        .enumerate()
        .filter_map(|(i, line)| entry(line).map(|_| i))
        .collect();
    if starts.first() != Some(&0) {
        return None;
    }
    starts.push(end);
    let blocks: Vec<_> = starts.windows(2).map(|w| &lines[w[0]..w[1]]).collect();
    let mut names = HashMap::new();
    for (id, block) in blocks.iter().enumerate() {
        if !closed(block.last()?) || block.iter().any(|l| l.contains('$')) {
            return None;
        }
        names.insert(entry(block[0])?, id);
    }
    let mut next = vec![None; blocks.len()];
    let mut incoming = vec![false; blocks.len()];
    let mut order: Vec<usize> = (0..blocks.len()).collect();
    order.sort_by_key(|&id| (!blocks[id][0].starts_with("__eb_fn_"), blocks[id].len(), id));
    for id in order {
        let block = blocks[id];
        let Some(name) = block.last()?.trim().strip_prefix("jp ") else {
            continue;
        };
        let Some(&to) = names.get(name) else { continue };
        // Keep exported entry addresses distinct, including tiny wrappers.
        if incoming[to]
            || block[..block.len() - 1]
                .iter()
                .all(|l| l.ends_with(':') || l.trim().is_empty())
        {
            continue;
        }
        next[id] = Some(to);
        incoming[to] = true;
    }
    let mut out = Vec::with_capacity(lines.len());
    let mut emitted = 0;
    for (id, &has_predecessor) in incoming.iter().enumerate() {
        if has_predecessor {
            continue;
        }
        let mut cursor = Some(id);
        while let Some(index) = cursor {
            cursor = next[index];
            let block = blocks[index];
            out.extend_from_slice(&block[..block.len() - usize::from(cursor.is_some())]);
            emitted += 1;
        }
    }
    // A cycle has no chain head. Refuse the candidate in that case.
    if emitted != blocks.len() || out.len() == end {
        return None;
    }
    out.extend_from_slice(&lines[end..]);
    // Recheck even preexisting branches into shared suffixes.
    let parsed = out.iter().map(|s| Line::parse(s)).collect::<Vec<_>>();
    relative_ranges_valid(&parsed).then(|| {
        format!(
            "{head}__cc8b_code_start:\n{}\n__cc8b_code_end:\n{tail}",
            out.join("\n")
        )
    })
}

/// Keep every relative branch and its target together. The prefix maximum
/// of the protected intervals tells us where a chain can safely be cut.
/// Only whole entries after an unconditional transfer are possible cuts.
fn groups(lines: &[&str], offsets: &[usize], relative: &[(usize, usize)]) -> Vec<Range<usize>> {
    let mut through = vec![0; lines.len()];
    for &(from, to) in relative {
        let start = offsets.partition_point(|&pc| pc < from.min(to));
        through[start] = through[start].max(from.max(to));
    }
    let mut groups = Vec::new();
    let mut first = 0;
    let mut pinned = through[0];
    for (i, line) in lines.iter().enumerate().skip(1) {
        if offsets[i] > pinned && entry(line).is_some() && closed(lines[i - 1]) {
            groups.push(first..i);
            first = i;
        }
        pinned = pinned.max(through[i]);
    }
    groups.push(first..lines.len());
    groups
}

/// If two groups fit within JR range, try both orders. Prefer short spans
/// and use the original order as a deterministic tie breaker. No jump is
/// changed until the final relaxation sees its actual encoded displacement.
fn nearby_order(
    groups: &[Range<usize>],
    offsets: &[usize],
    jumps: &[(usize, usize)],
) -> Option<Vec<usize>> {
    let owner = |pc| groups.partition_point(|g| offsets[g.end] <= pc);
    let mut pairs = Vec::new();
    for &(from, to) in jumps {
        let (a, b) = (owner(from), owner(to));
        if a == b {
            continue;
        }
        // Forward targets move one byte closer when the JP itself shrinks.
        let ahead = (offsets[groups[a].end] - (from + 3)) + (to - offsets[groups[b].start]);
        let behind = (offsets[groups[b].end] - to) + (from + 2 - offsets[groups[a].start]);
        if ahead <= 127 {
            pairs.push((ahead, a, b));
        }
        if behind <= 128 {
            pairs.push((behind, b, a));
        }
    }
    if pairs.is_empty() {
        return None;
    }
    pairs.sort_unstable();
    let mut next = vec![None; groups.len()];
    let mut incoming = vec![false; groups.len()];
    for (_, a, b) in pairs {
        if next[a].is_some() || incoming[b] {
            continue;
        }
        let mut last = b;
        while let Some(to) = next[last] {
            last = to;
        }
        if last != a {
            next[a] = Some(b);
            incoming[b] = true;
        }
    }
    Some(
        (0..groups.len())
            .filter(|&i| !incoming[i])
            .flat_map(|i| std::iter::successors(Some(i), |&id| next[id]))
            .collect(),
    )
}

/// Tail placement has already removed profitable jumps. Pack the remaining
/// chains near the cold code that branches to them, including shared tails.
pub(super) fn cluster(source: &str, profile: &crate::profile::Profile) -> Option<String> {
    let (head, rest) = source.split_once("__cc8b_code_start:\n")?;
    let (body, tail) = rest.split_once("__cc8b_code_end:\n")?;
    let lines: Vec<_> = body.lines().collect();
    entry(lines.first()?)?;
    let end = lines
        .iter()
        .position(|s| {
            s.starts_with("__eb_contract_fail:") || s.starts_with("__eb_z80_") && entry(s).is_none()
        })
        .unwrap_or(lines.len());
    if !closed(lines[end - 1]) || body.contains('$') {
        return None;
    }
    let parsed: Vec<_> = lines.iter().map(|s| Line::parse(s)).collect();
    let (mut pc, labels) = super::machine::offsets(&parsed)?;
    pc.push(pc.last()? + super::machine::bytes(parsed.last()?)?);
    let mut jumps = Vec::new();
    let mut relative = Vec::new();
    let mut hot = false;
    for (at, inst) in parsed[..end].iter().enumerate() {
        if let Some(name) = entry(lines[at]) {
            hot = name
                .strip_prefix("__eb_fn_")
                .is_some_and(|f| profile.protects(f));
        }
        let Line::Op(op, args) = inst else { continue };
        let Some(&to) = args.last().and_then(|label| labels.get(label)) else {
            continue;
        };
        if to >= pc[end] {
            continue;
        }
        if matches!(op.as_str(), "jr" | "djnz") {
            relative.push((pc[at], to));
        } else if !hot
            && op == "jp"
            && (args.len() == 1 || matches!(args[0].as_str(), "z" | "nz" | "c" | "nc"))
        {
            jumps.push((pc[at], to));
        }
    }
    let groups = groups(&lines[..end], &pc, &relative);
    let order = nearby_order(&groups, &pc, &jumps)?;
    let mut out = Vec::with_capacity(lines.len());
    for i in order {
        out.extend_from_slice(&lines[groups[i].clone()]);
    }
    out.extend_from_slice(&lines[end..]);
    let candidate = format!(
        "{head}__cc8b_code_start:\n{}\n__cc8b_code_end:\n{tail}",
        out.join("\n")
    );
    let result = super::finish::optimize(&candidate, profile)?;
    // Also re-check any runtime edges and unsigned switch-table offsets.
    let code = result
        .split_once("__cc8b_code_start:\n")?
        .1
        .split_once("__cc8b_code_end:\n")?
        .0;
    let parsed = code.lines().map(Line::parse).collect::<Vec<_>>();
    relative_ranges_valid(&parsed).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_keeps_all_entries_and_one_copy_of_each_body() {
        let input = "__cc8b_code_start:\n__eb_fn_a:\n    ld a,3\n    jp __eb_fn_c\n__eb_fn_b:\n    jp __eb_fn_c\n__eb_fn_c:\n    inc a\n    ret\n__cc8b_code_end:\n";
        let result = optimize(input).unwrap();
        assert!(result.contains("ld a,3\n__eb_fn_c:\n    inc a\n    ret\n__eb_fn_b:"));
        assert_eq!(result.matches("jp __eb_fn_c").count(), 1);
        assert!(optimize(&input.replace("ld a,3", "__eb_label_only:")).is_none());
        assert!(optimize(&input.replace("    ret", "    jp __eb_fn_a")).is_none());
    }

    fn image(first: &str, last: &str) -> String {
        format!("__cc8b_code_start:\n__eb_fn_first:\n{first}__eb_fn_middle:\n{}    ret\n__eb_fn_last:\n{last}__cc8b_code_end:\n", "    nop\n".repeat(150))
    }

    #[test]
    fn distance_limits_account_for_the_shorter_branch_itself() {
        let groups = [0..1, 1..2];
        let pc = [0, 300, 600];
        // The other ordering is too far away in each of these cases.
        let order = |from, to| nearby_order(&groups, &pc, &[(from, to)]);
        assert_eq!(order(170, 300), Some(vec![0, 1])); // +127
        assert!(order(169, 300).is_none());
        assert_eq!(order(300, 174), Some(vec![0, 1])); // -128
        assert!(order(300, 173).is_none());
    }

    #[test]
    fn cold_conditional_branch_moves_near_its_target_but_hot_code_stays_long() {
        let code = image("    jp c,__eb_fn_last\n    ret\n", "    inc a\n    ret\n");
        let result = cluster(&code, &Default::default()).unwrap();
        assert!(result.contains("jr c,__eb_fn_last\n    ret\n__eb_fn_last:"));
        assert_eq!(result.matches("nop").count(), 150);
        assert!(cluster(&code, &crate::profile::Profile::train([("first", 1)])).is_none());
        for other in ["jp p,", "jp pe,"] {
            assert!(cluster(&code.replace("jp c,", other), &Default::default()).is_none());
        }
    }

    #[test]
    fn relative_edges_fallthrough_and_alternate_entries_stay_together() {
        let chain = "    jr z,__eb_label_tail\n    jp __eb_fn_last\n__eb_fn_two:\n    ld b,a\n__eb_fn_three:\n__eb_label_tail:\n    ret\n";
        let code = image(chain, "    inc a\n    ret\n");
        let result = cluster(&code, &Default::default()).unwrap();
        assert!(result.contains(&chain.replace("jp ", "jr ")), "{result}");
        assert_eq!(result.matches("__eb_fn_two:").count(), 1);
        let djnz = code.replace("jr z,", "djnz ");
        let result = cluster(&djnz, &Default::default()).unwrap();
        assert!(result.contains(&chain.replace("jr z,", "djnz ").replace("jp ", "jr ")));
    }

    #[test]
    fn refuse_moving_a_switch_base_past_its_target_or_absolute_code() {
        let code = image(
            "    jp z,__eb_fn_last\n    ret\n",
            "__eb_label_target:\n    inc a\n    ret\n",
        );
        let switch = code.replace("__eb_fn_middle:\n","__eb_fn_middle:\n__eb_label_base:\n")
            .replace("__cc8b_code_end:", "__eb_z80_switch_table_f_0:\n    db __eb_label_target-__eb_label_base\n__cc8b_code_end:");
        assert!(cluster(&switch, &Default::default()).is_none());
        assert!(cluster(&code.replace("inc a", "ld hl,$+3"), &Default::default()).is_none());
    }
}
