//! Bypass private jump-only blocks after suffix sharing and placement.
//! Widen short incoming jumps only when removing the block pays for them.
use super::finish::terminal;
use super::machine::{
    bytes, complete_dispatches, label_operands, offsets, relative_ranges_valid, Line,
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn optimize(source: &str, profile: &crate::profile::Profile) -> Option<String> {
    let (head, rest) = source.split_once("__cc8b_code_start:\n")?;
    let (body, tail) = rest.split_once("__cc8b_code_end:\n")?;
    let raw: Vec<_> = body.lines().collect();
    let lines: Vec<_> = raw.iter().map(|s| Line::parse(s)).collect();
    if !complete_dispatches(&lines) {
        return None;
    }
    let (positions, labels) = offsets(&lines)?;
    let mut pinned = BTreeSet::new();
    for part in [head, tail] {
        pinned.extend(
            part.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .filter(|s| s.starts_with("__eb_label_")),
        );
    }
    // Only compiler-generated absolute switch slots contain a code address
    // used purely as a destination. Keep relative tables, address expressions
    // and DJNZ fixed. The JP (HL) successor list follows its table below.
    let dispatch: BTreeSet<_> = lines
        .iter()
        .filter_map(|line| match line {
            Line::IndirectJump(targets) => Some(targets),
            _ => None,
        })
        .flatten()
        .collect();
    let mut short = BTreeMap::<_, Vec<usize>>::new();
    let mut table = false;
    let mut hot = false;
    let mut blocks = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        match line {
            Line::Label(name) => {
                table = name.starts_with("__eb_z80_switch_table_");
                if let Some(name) = name.strip_prefix("__eb_fn_") {
                    hot = profile.protects(name);
                }
            }
            Line::IndirectJump(_) => {}
            Line::Op(op, args)
                if table && op == "dw" && args.iter().all(|s| dispatch.contains(s)) => {}
            Line::Op(op, args)
                if matches!(op.as_str(), "jr" | "jp")
                    && args.last().is_some_and(|s| labels.contains_key(s)) =>
            {
                let dest = args.last()?.as_str();
                if op == "jr" {
                    if hot && args.len() == 2 {
                        // JP costs three extra T-states on the untaken path.
                        pinned.insert(dest);
                    }
                    short.entry(dest).or_default().push(at);
                }
                if args.len() == 1 {
                    let mut first = at;
                    while first > 0 && matches!(lines[first - 1], Line::Label(_)) {
                        first -= 1;
                    }
                    if first > 0 && first < at && terminal(raw[first - 1]) {
                        blocks.push((first, at, dest));
                        pinned.insert(dest); // Never erase a replacement target, including cycles.
                    }
                }
            }
            _ => pinned.extend(label_operands(line)),
        }
    }

    let mut redirects = BTreeMap::new();
    let mut removed = BTreeSet::new();
    let mut widen = BTreeSet::new();
    for (first, at, dest) in blocks {
        let names: Vec<_> = lines[first..at]
            .iter()
            .filter_map(|line| match line {
                Line::Label(name) => Some(name.as_str()),
                _ => None,
            })
            .collect();
        if names
            .iter()
            .any(|s| !s.starts_with("__eb_label_") || pinned.contains(s))
        {
            continue;
        }
        let far: Vec<_> = names
            .iter()
            .filter_map(|name| short.get(name))
            .flatten()
            .copied()
            .filter(|&i| {
                !(-128..=127).contains(&(labels[dest] as isize - positions[i] as isize - 2))
            })
            .collect();
        if far.len() >= bytes(&lines[at])? {
            continue;
        }
        widen.extend(far);
        removed.extend(first..=at);
        redirects.extend(names.into_iter().map(|name| (name, dest)));
    }
    if removed.is_empty() {
        return None;
    }
    let mut output = String::new();
    let mut layout = Vec::with_capacity(lines.len() - removed.len());
    for (at, line) in lines.iter().enumerate() {
        if removed.contains(&at) {
            continue;
        }
        let mut next = line.clone();
        if let Line::Op(op, _) = &mut next {
            if widen.contains(&at) {
                *op = "jp".into();
            }
        }
        if let Line::Op(_, args) | Line::IndirectJump(args) = &mut next {
            for arg in args {
                if let Some(&name) = redirects.get(arg.as_str()) {
                    *arg = name.to_owned();
                }
            }
        }
        if next == *line {
            output.push_str(raw[at]);
        } else {
            output.push_str(&next.text());
        }
        output.push('\n');
        layout.push(next);
    }
    // A longer conditional jump can displace another branch or switch slot.
    relative_ranges_valid(&layout)
        .then(|| format!("{head}__cc8b_code_start:\n{output}__cc8b_code_end:\n{tail}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::Profile;

    fn wrap(body: &str) -> String {
        format!("__cc8b_code_start:\n__eb_fn_f:\n{body}\n__cc8b_code_end:\n")
    }

    #[test]
    fn switch_aliases_follow_their_destination() {
        let source = wrap(
            "    jp (hl) ; cc8b targets: __eb_label_a,__eb_label_b
__eb_label_a:
__eb_label_b:
    jp __eb_fn_g
__eb_fn_g:
    ret
__eb_z80_switch_table_f_0:
    dw __eb_label_b,__eb_label_a",
        );
        let output = optimize(&source, &Profile::default()).unwrap();
        assert!(!output.contains("__eb_label_"));
        assert!(output.contains("dw __eb_fn_g,__eb_fn_g"));
        assert!(output.contains("cc8b targets: __eb_fn_g"));
        let data = source.replace("__eb_z80_switch_table_f_0", "__eb_obj_data");
        assert!(optimize(&data, &Profile::default()).is_none());
        let unknown = source.replace(" ; cc8b targets: __eb_label_a,__eb_label_b", "");
        assert!(optimize(&unknown, &Profile::default()).is_none());
    }

    #[test]
    fn widen_only_profitable_cold_branches_and_recheck_other_ranges() {
        let source = wrap(&format!("    jr c,__eb_label_a\n    ret\n__eb_label_a:\n    jp __eb_fn_g\n{}__eb_fn_g:\n    ret", "    nop\n".repeat(130)));
        assert!(optimize(&source, &Profile::default())
            .unwrap()
            .contains("jp c,__eb_fn_g"));
        assert!(optimize(&source, &Profile::train([("f", 1)])).is_none());
        for blocked in [
            source.replace("    ret\n__eb_label_a:", "    nop\n__eb_label_a:"),
            source.replace("jr c,__eb_label_a", "djnz __eb_label_a"),
            source.replace("__eb_label_a:", "__eb_fn_external:\n__eb_label_a:"),
            source.replace("    jr c,", "    ld hl,__eb_label_a+1\n    jr c,"),
            source.replace(
                "    jr c,",
                "    jr z,__eb_label_a\n    jr nz,__eb_label_a\n    jr c,",
            ),
        ] {
            assert!(
                optimize(&blocked, &Profile::default()).is_none(),
                "{blocked}"
            );
        }
        let limit = wrap(&format!("    jr __eb_label_edge\n{}    jr c,__eb_label_a\n__eb_label_edge:\n    ret\n__eb_label_a:\n    jp __eb_fn_f", "    nop\n".repeat(125)));
        assert!(optimize(&limit, &Profile::default()).is_none());
    }
}
