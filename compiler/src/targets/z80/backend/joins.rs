//! Share a straight-line suffix at a control-flow join. For example, the
//! initial and updated values of a loop counter often end up in A. Both
//! paths can execute the same store at the head of the loop.
use super::*;

fn movable(line: &Line) -> bool {
    let Line::Op(op, args) = line else {
        return false;
    };
    // A jump has no observable effect between two ordinary instructions.
    // Exclude control flow, stack operations, and position-dependent code.
    if args.iter().any(|s| s.contains('$')) || bytes(line).is_none() {
        return false;
    }
    match op.as_str() {
        "call" => args.len() == 1 && args[0].starts_with("__eb_fn_"),
        "ld" | "add" | "adc" | "sub" | "sbc" | "and" | "or" | "xor" | "cp" | "inc" | "dec" => true,
        _ => false,
    }
}

pub(super) fn apply(lines: &[Line]) -> Option<Vec<Line>> {
    let mut jumps = BTreeMap::<_, Vec<usize>>::new();
    let mut fixed = BTreeSet::new();
    for (at, line) in lines.iter().enumerate() {
        if let Line::Op(op, args) = line {
            if matches!(op.as_str(), "jr" | "jp")
                && args.len() == 1
                && label_operands(line).next() == Some(args[0].as_str())
            {
                jumps.entry(args[0].as_str()).or_default().push(at);
                continue;
            }
        }
        // A conditional branch, dispatch entry, or address expression can
        // enter *after* the suffix. Its target must stay where it was.
        fixed.extend(label_operands(line));
    }

    let mut result = None;
    for (at, line) in lines.iter().enumerate() {
        let Line::Label(name) = line else { continue };
        let Some(sites) = jumps.get(name.as_str()) else {
            continue;
        };
        if fixed.contains(name.as_str()) {
            continue;
        }
        // Every suffix ends immediately before a label or an unconditional
        // jump. Neither can occur inside a suffix, so edits are disjoint.
        let len = (1..=at)
            .take_while(|&n| {
                let instruction = &lines[at - n];
                movable(instruction)
                    && sites
                        .iter()
                        .all(|&site| site >= n && lines[site - n] == *instruction)
            })
            .count();
        if len == 0 {
            continue;
        }
        let out = result.get_or_insert_with(|| lines.to_vec());
        out[at - len..=at].rotate_right(1);
        for &site in sites {
            out[site - len..site].fill(Line::Other(String::new()));
        }
    }
    let mut out = result?;
    out.retain(|line| !matches!(line, Line::Other(text) if text.is_empty()));
    relative_ranges_valid(&out).then_some(out)
}
