//! Simplify register transfers, immediate loads and constant displacements.
//! A window never crosses an entry point or reorders memory operations.
use super::*;

fn load(line: &Line) -> Option<(&str, &str)> {
    let Line::Op(op, args) = line else {
        return None;
    };
    (op == "ld" && args.len() == 2).then(|| (args[0].as_str(), args[1].as_str()))
}

fn literal(line: &Line) -> Option<(&str, u8)> {
    let (dst, src) = load(line)?;
    Some((dst, u8::try_from(number(src)?).ok()?))
}

fn ld(dst: &str, value: impl ToString) -> Line {
    Line::Op("ld".into(), vec![dst.into(), value.to_string()])
}

/// Replace (HL +/- k) + base or (HL + base) +/- k with HL + (base +/- k).
/// ADD HL leaves SZPV untouched, unlike SBC HL, so require every flag and
/// the scratch pair dead.
fn displacement(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    let (pair @ ("de" | "bc"), first) = load(lines.first()?)? else {
        return None;
    };
    if let Some(delta) = number(first) {
        let (index, delta) = match lines {
            [_, Line::Op(op, a), ..] if op == "add" && a == &["hl", pair] => (2, delta),
            [_, Line::Op(clear, a), Line::Op(op, b), ..]
                if clear == "or" && a == &["a"] && op == "sbc" && b == &["hl", pair] =>
            {
                (3, delta.wrapping_neg())
            }
            _ => return None,
        };
        let (dst, base) = load(lines.get(index)?)?;
        if dst != pair
            || !matches!(lines.get(index + 1)?, Line::Op(op, a) if op == "add" && a == &["hl", pair])
        {
            return None;
        }
        let after = live[index + 1];
        if after.flags != 0 || after.registers & register_mask(pair) != 0 {
            return None;
        }
        let adjusted = KnownWord::parse(base)?.add(KnownWord::Number(delta))?;
        let result = if matches!(adjusted, KnownWord::Number(0)) {
            Vec::new()
        } else {
            vec![ld(pair, adjusted.text()), lines[index + 1].clone()]
        };
        return Some((index + 2, result));
    }
    let base = KnownWord::parse(first)?;
    if !matches!(lines.get(1)?, Line::Op(op, a) if op == "add" && a == &["hl", pair]) {
        return None;
    }
    let (dst, second) = load(lines.get(2)?)?;
    if dst != pair {
        return None;
    }
    let delta = number(second)?;
    let (end, delta) = match &lines[3..] {
        [Line::Op(op, a), ..] if op == "add" && a == &["hl", pair] => (3, delta),
        [Line::Op(clear, a), Line::Op(op, b), ..]
            if clear == "or" && a == &["a"] && op == "sbc" && b == &["hl", pair] =>
        {
            (4, delta.wrapping_neg())
        }
        _ => return None,
    };
    let after = live[end];
    if after.flags != 0 || after.registers & register_mask(pair) != 0 {
        return None;
    }
    let adjusted = base.add(KnownWord::Number(delta))?;
    let result = if matches!(adjusted, KnownWord::Number(0)) {
        Vec::new()
    } else {
        vec![ld(pair, adjusted.text()), lines[1].clone()]
    };
    Some((end + 1, result))
}

fn a_literal_or_zero(line: &Line) -> Option<(u8, bool)> {
    if let Some(("a", b)) = literal(line) {
        Some((b, false))
    } else if matches!(
        line,
        Line::Op(op, args) if matches!(op.as_str(), "xor" | "sub") && args == &["a"]
    ) {
        Some((0, true))
    } else {
        None
    }
}

/// A low-byte store followed by the high byte can use the documented
/// low-first bus order of LD (nn),HL. Leave compiler spill slots alone.
fn adjacent_stores(lines: &[Line], live: &[CombineLive]) -> Option<Vec<Line>> {
    let [lo_line, first, hi_line, second, ..] = lines else {
        return None;
    };
    let (lo, f1) = a_literal_or_zero(lo_line)?;
    let (hi, f2) = a_literal_or_zero(hi_line)?;
    let (first, "a") = load(first)? else {
        return None;
    };
    let (second, "a") = load(second)? else {
        return None;
    };
    let address = memory(first)?;
    let flags_live = live[3].flags != 0;
    if !address.starts_with("__eb_obj_")
        || ((f1 || f2) && flags_live)
        || live[3].registers & (register_mask("a") | register_mask("hl")) != 0
        || KnownWord::parse(address)?.add(KnownWord::Number(1))?.text()
            != KnownWord::parse(memory(second)?)?.text()
    {
        return None;
    }
    Some(vec![
        ld("hl", u16::from_le_bytes([lo, hi])),
        ld(first, "hl"),
    ])
}

/// INC and DEC have identical flag effects on every byte register. Updating
/// the source directly can expose a counted loop to branch relaxation. Keep
/// a copy of the result in A if either successor consumes it.
fn update_register(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    let ("a", reg) = load(lines.first()?)? else {
        return None;
    };
    let Line::Op(op, args) = lines.get(1)? else {
        return None;
    };
    if !matches!(op.as_str(), "inc" | "dec")
        || args != &["a"]
        || reg8(reg).is_none()
        || reg == "a"
        || load(lines.get(2)?)? != (reg, "a")
    {
        return None;
    }
    let mut patch = vec![Line::Op(op.clone(), vec![reg.to_owned()])];
    // A test of the just-updated value is redundant only for the
    // result flags. In particular DEC preserves carry and sets N.
    let tested = matches!(lines.get(3), Some(Line::Op(op, args))
        if op == "or" && args.len() == 1 && (args[0] == reg || args[0] == "a")
            && live[3].flags & !(S | Z) == 0);
    let count = if tested { 4 } else { 3 };
    if live[count - 1].registers & register_mask("a") != 0 {
        patch.push(ld("a", reg));
    }
    Some((count, patch))
}

pub(super) fn apply(lines: &[Line], live: &[CombineLive]) -> Option<Vec<Line>> {
    let mut out: Vec<Line> = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < lines.len() {
        if let Some(mut patch) = adjacent_stores(&lines[i..], &live[i..]) {
            out.extend_from_slice(&lines[start..i]);
            out.append(&mut patch);
            i += 4;
            start = i;
            continue;
        }
        let Some((dst, _)) = load(&lines[i]) else {
            i += 1;
            continue;
        };
        let mut step = 1;
        let mut patch = if let Some((count, patch)) = update_register(&lines[i..], &live[i..]) {
            step = count;
            patch
        } else if let Some((count, patch)) = displacement(&lines[i..], &live[i..]) {
            step = count;
            patch
        } else if let Some(("a", value)) = literal(&lines[i]) {
            if let Some((to, "a")) = lines.get(i + 1).and_then(load).filter(|(to, _)| {
                (*to == "(hl)" || reg8(to).is_some() && *to != "a")
                    && live[i + 1].registers & register_mask("a") == 0
            }) {
                step = 2;
                vec![ld(to, value)]
            } else if value == 0 && live[i].flags == 0 {
                vec![Line::Op("xor".into(), vec!["a".into()])]
            } else {
                i += 1;
                continue;
            }
        } else if matches!(dst, "c" | "e" | "l") {
            let Some((_, lo)) = literal(&lines[i]) else {
                i += 1;
                continue;
            };
            let Some((hi_dst, hi)) = lines.get(i + 1).and_then(literal) else {
                i += 1;
                continue;
            };
            let pair = match (dst, hi_dst) {
                ("c", "b") => "bc",
                ("e", "d") => "de",
                ("l", "h") => "hl",
                _ => {
                    i += 1;
                    continue;
                }
            };
            step = 2;
            vec![ld(pair, u16::from_le_bytes([lo, hi]))]
        } else {
            i += 1;
            continue;
        };
        out.extend_from_slice(&lines[start..i]);
        out.append(&mut patch);
        i += step;
        start = i;
    }
    if start == 0 {
        return None;
    }
    out.extend_from_slice(&lines[start..]);
    Some(out)
}
