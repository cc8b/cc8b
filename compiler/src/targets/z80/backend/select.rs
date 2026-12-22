//! Fuse the short blocks that remain after branch layout. A conditional
//! assignment can often use one LD before the branch and one on fallthrough.
//! Speculation is limited to flag-neutral, register-only moves.
use super::*;

fn next_instruction(lines: &[Line], at: usize) -> usize {
    (at + 1..lines.len())
        .find(|&i| !matches!(lines[i], Line::Label(_) | Line::Other(_)))
        .unwrap_or(lines.len())
}

fn unreferenced(lines: &[Line], incoming: &BTreeSet<&str>) -> bool {
    lines.iter().all(|line| match line {
        Line::Label(name) => name.starts_with("__eb_label_") && !incoming.contains(name.as_str()),
        Line::Other(_) => true,
        _ => false,
    })
}

// An alternate path may still read memory, provided that moving its sibling
// LD cannot change its address or value. In particular LD H,(HL) depends on H.
fn overwrite(line: &Line) -> Option<&str> {
    let Line::Op(op, args) = line else {
        return None;
    };
    if op == "xor" && args == &["a"] {
        return Some("a");
    }
    (op == "ld"
        && args.len() == 2
        && (reg8(&args[0]).is_some() || pair(&args[0]).is_some())
        && bytes(line).is_some()
        && operand_reads(&args[1]) & register_mask(&args[0]) == 0)
        .then(|| args[0].as_str())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Layout,
    AfterReloads,
}

pub(super) fn apply(lines: &[Line], options: &MachineOptions, phase: Phase) -> Vec<Line> {
    // Every explicitly addressed label (including a switch destination)
    // must keep its own path, even when it has no ordinary branch to it.
    let incoming = block_references(lines);
    let mut output = lines.to_vec();
    for (at, line) in lines.iter().enumerate() {
        let Line::Op(op, args) = line else { continue };
        if !matches!(op.as_str(), "jp" | "jr") || args.len() != 2 {
            continue;
        }
        let Some(inverse) = inverse_condition(&args[0]) else {
            continue;
        };
        let first = next_instruction(lines, at);
        let Some(Line::Op(operation, params)) = lines.get(first) else {
            continue;
        };
        if phase == Phase::AfterReloads && operation != "call" {
            continue;
        }
        if !unreferenced(&lines[at + 1..first], &incoming) {
            continue;
        }
        let jump = next_instruction(lines, first);
        let has_label = |from: usize, to: usize, target: &str| {
            lines[from + 1..to]
                .iter()
                .any(|l| matches!(l,Line::Label(name) if name==target))
        };
        if params.len() == 1
            && matches!(operation.as_str(), "call" | "jp")
            && options.calls.contains_key(&params[0])
            && has_label(first, jump, &args[1])
        {
            // CALL cc hides the edge that preserves the original register
            // and memory. Let available-load analysis try to put a following
            // reload on the call path first. If it cannot, fuse as usual.
            if phase == Phase::Layout
                && operation == "call"
                && options.instruction_combine
                && options.ordinary_loads
                && matches!(lines.get(jump), Some(Line::Op(op, args))
                    if op == "ld" && args.len() == 2 && memory(&args[1]).is_some())
            {
                continue;
            }
            // Direct compiled calls and tail jumps use the same ABI on the
            // taken path. The skipped path preserves every register and flag.
            output[at] = Line::Op(operation.clone(), vec![inverse.into(), params[0].clone()]);
            output[first] = Line::Other(String::new());
            continue;
        }
        if phase == Phase::AfterReloads {
            continue;
        }
        let Some(Line::Op(branch, target)) = lines.get(jump) else {
            continue;
        };
        if !matches!(branch.as_str(), "jp" | "jr")
            || target.len() != 1
            || !unreferenced(&lines[first + 1..jump], &incoming)
        {
            continue;
        }
        let second = next_instruction(lines, jump);
        if second == lines.len()
            || !has_label(jump, second, &args[1])
            || !has_label(second, next_instruction(lines, second), &target[0])
        {
            continue;
        }
        // JP cc,else / LD r,x / JP end / else: LD r,y / end:
        // LD r,x / JP !cc,end / else: LD r,y / end:
        // The second source must not depend on the overwritten register.
        if operation == "ld"
            && params.len() == 2
            && (number(&params[1]).is_some() || reg8(&params[1]).is_some())
            && overwrite(&lines[second]) == Some(params[0].as_str())
        {
            output[at] = lines[first].clone();
            output[first] = Line::Op("jp".into(), vec![inverse.into(), target[0].clone()]);
            output[jump] = Line::Other(String::new());
        }
    }
    output
}
