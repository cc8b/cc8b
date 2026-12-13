//! Hoist identical loads from the two successors of a forward conditional
//! branch. LD preserves the tested flags and the two paths still perform
//! precisely the same reads in the same order.
use super::machine::{bytes, Line};
use std::collections::HashMap;

fn load(line: &str) -> bool {
    if !line.starts_with("    ld ") || line.contains(['$', ';']) {
        return false;
    }
    let parsed = Line::parse(line);
    let Line::Op(_, args) = &parsed else {
        return false;
    };
    // LD A,I and LD A,R affect flags. R also depends on instruction position.
    args.len() == 2
        && matches!(
            args[0].as_str(),
            "a" | "b" | "c" | "d" | "e" | "h" | "l" | "bc" | "de" | "hl" | "ix"
        )
        && !args[1].eq_ignore_ascii_case("i")
        && !args[1].eq_ignore_ascii_case("r")
        && bytes(&parsed).is_some()
}

pub(super) fn optimize(source: &str) -> Option<String> {
    let (head, rest) = source.split_once("__cc8b_code_start:\n")?;
    let (body, tail) = rest.split_once("__cc8b_code_end:\n")?;
    let lines: Vec<_> = body.lines().collect();

    // Count definitions, indirect target annotations, tables and aliases.
    // A taken edge must be the label's only entry. The previous instruction
    // must terminate control flow, ruling out a second fallthrough entry.
    let mut references = HashMap::new();
    for label in source
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|s| s.starts_with("__eb_label_"))
    {
        *references.entry(label).or_insert(0usize) += 1;
    }
    let mut targets = HashMap::new();
    for (i, line) in lines.iter().enumerate() {
        if line.trim().starts_with("jp (") && !matches!(Line::parse(line), Line::IndirectJump(_)) {
            return None;
        }
        let Some(label) = line.strip_suffix(':') else {
            continue;
        };
        if i == 0 || references.get(label) != Some(&2) {
            continue;
        }
        let pred = lines[i - 1].trim();
        if pred == "ret"
            || ((pred.starts_with("jp ") || pred.starts_with("jr ")) && !pred.contains(','))
        {
            targets.insert(label, i);
        }
    }

    // Moving the branch after these loads reduces its own displacement.
    // No intervening labels can be entered. Deleting the second copy can
    // only shorten other relative spans, including DJNZ loop backedges.
    let mut removed = vec![false; lines.len()];
    let mut output = Vec::with_capacity(lines.len());
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        at += 1;
        if removed[at - 1] {
            continue;
        }
        if let Some(("jp" | "jr", args)) = line.trim().split_once(' ') {
            if let Some(("z" | "nz" | "nc" | "c", label)) = args.split_once(',') {
                if let Some(&target) = targets.get(label) {
                    let mut next = target + 1;
                    while at < target
                        && next < lines.len()
                        && lines[at] == lines[next]
                        && load(lines[at])
                    {
                        output.push(lines[at]);
                        removed[next] = true;
                        at += 1;
                        next += 1;
                    }
                }
            }
        }
        output.push(line);
    }
    if output.len() == lines.len() {
        return None;
    }
    Some(format!(
        "{head}__cc8b_code_start:\n{}\n__cc8b_code_end:\n{tail}",
        output.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(arm: &str, terminal: &str) -> String {
        format!("header\n__cc8b_code_start:\n__eb_fn_test:\n    or a\n    jr z,__eb_label_yes\n{arm}    call no\n{terminal}__eb_label_yes:\n{arm}    call yes\n    ret\n__cc8b_code_end:\ntail\n")
    }

    #[test]
    fn lift_a_whole_common_chain_without_moving_or_duplicating_user_reads() {
        let loads = "    ld hl,(ptr)\n    ld a,(hl)\n    ld e,a\n";
        let input = image(loads, "    ret\n");
        let result = optimize(&input).unwrap();
        assert_eq!(
            result,
            image("", "    ret\n").replace("    jr z,", &format!("{loads}    jr z,"))
        );
        assert!(optimize(&result).is_none());
        let other = input.replace("    jr z,", "    jp nc,");
        assert_eq!(
            optimize(&other).unwrap(),
            result.replace("    jr z,", "    jp nc,")
        );
    }

    #[test]
    fn keep_alternate_entries_special_loads_stores_and_nonidentical_sources() {
        let arm = "    ld a,(port)\n";
        let input = image(arm, "    ret\n");
        for additional in [
            "    dw __eb_label_yes",
            "    call __eb_label_yes",
            "    jp (hl) ; cc8b targets: __eb_label_yes",
            "    jp (hl)",
        ] {
            assert!(optimize(&input.replace(
                "__cc8b_code_end:",
                &format!("{additional}\n__cc8b_code_end:")
            ))
            .is_none());
        }
        for terminal in [
            "",
            "    ret nz\n",
            "    jr nz,another\n",
            "    ret\nother:\n",
        ] {
            assert!(optimize(&image(arm, terminal)).is_none());
        }
        for line in [
            "ld a,r",
            "ld a,i",
            "ld a,R",
            "ld hl,$+5",
            "ld (port),a",
            "or a",
            "pop hl",
        ] {
            assert!(optimize(&image(&format!("    {line}\n"), "    ret\n")).is_none());
        }
        assert!(optimize(&input.replacen("(port)", "(port+1)", 1)).is_none());
    }
}
