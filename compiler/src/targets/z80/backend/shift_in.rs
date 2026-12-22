//! Fold (x << 1) | predicate into a rotate through carry. A comparison
//! produces carry directly. After RLCA, carry is also the new low bit.
//! Keep both data reads in order and restore the OR flags if observed.
use super::*;

fn operands<'a>(line: &'a Line, op: &str) -> Option<&'a [String]> {
    match line {
        Line::Op(name, args) if name == op => Some(args),
        _ => None,
    }
}

fn matches_op(line: &Line, op: &str, args: &[&str]) -> bool {
    operands(line, op).is_some_and(|actual| actual == args)
}

fn select(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    let [shift, save, load, rest @ ..] = lines else {
        return None;
    };
    if !matches_op(shift, "add", &["a", "a"]) {
        return None;
    }
    let stack = matches_op(save, "push", &["af"]);
    let [dst, source] = operands(load, "ld")? else {
        return None;
    };
    let address = memory(source)?;
    if dst != "a" || register_mask(address) != 0 || indexed(source) || bytes(load).is_none() {
        return None;
    }
    let mut count = rest
        .iter()
        .take_while(|line| matches_op(line, "rlca", &[]))
        .count();
    let keep = if count == 0 {
        let [compare, ..] = rest else { return None };
        let [n] = operands(compare, "cp")? else {
            return None;
        };
        if number(n)? > 255
            || !matches_op(rest.get(1)?, "ld", &["a", "0"])
            || !matches_op(rest.get(2)?, "rla", &[])
        {
            return None;
        }
        count = 3;
        1
    } else {
        let rotations = count;
        // A truncated logical shift can leave more than one mask.
        loop {
            let [mask] = operands(rest.get(count)?, "and")? else {
                return None;
            };
            let n = number(mask)?;
            if n & 1 == 0 {
                return None;
            }
            count += 1;
            if n == 1 {
                break;
            }
        }
        rotations
    };
    let [capture, restore, merge, ..] = rest.get(count..)? else {
        return None;
    };
    let [bit, a] = operands(capture, "ld")? else {
        return None;
    };
    if a != "a" || reg8(bit)? == 0 || !matches_op(merge, "or", &[bit]) {
        return None;
    }
    let reg = if stack {
        if !matches_op(restore, "pop", &["af"]) {
            return None;
        }
        bit
    } else {
        let [r, src] = operands(save, "ld")? else {
            return None;
        };
        if src != "a" || reg8(r)? == 0 || r == bit || !matches_op(restore, "ld", &["a", r]) {
            return None;
        }
        r
    };
    let n = 6 + count;
    if live[n - 1].registers & (register_mask(reg) | register_mask(bit)) != 0 {
        return None;
    }
    let mut patch = vec![
        Line::Op("ld".into(), vec![reg.clone(), "a".into()]),
        load.clone(),
    ];
    patch.extend_from_slice(&rest[..keep]);
    patch.push(Line::Op("ld".into(), vec!["a".into(), reg.clone()]));
    patch.push(Line::Op("rla".into(), vec![]));
    if live[n - 1].flags != 0 {
        patch.push(Line::Op("or".into(), vec!["a".into()]));
    }
    Some((n, patch))
}

pub(super) fn apply(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    if !lines
        .iter()
        .any(|line| matches_op(line, "add", &["a", "a"]))
    {
        return None;
    }
    let live = combine_liveness(lines, slots, options);
    let mut out = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        if let Some((n, replacement)) = select(&lines[at..], &live[at..]) {
            out.extend(replacement);
            at += n;
        } else {
            out.push(lines[at].clone());
            at += 1;
        }
    }
    (out.len() < lines.len()).then_some(out)
}
