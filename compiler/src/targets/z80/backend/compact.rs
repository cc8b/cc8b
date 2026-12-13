//! Last local instruction choices after spill promotion and branch layout.
//! Every replacement shortens a straight-line window and preserves the
//! order and width of each observable byte access on the Z80 bus.
use super::*;

fn ld(line: &Line) -> Option<(&str, &str)> {
    let Line::Op(op, args) = line else {
        return None;
    };
    (op == "ld" && args.len() == 2).then(|| (args[0].as_str(), args[1].as_str()))
}

fn op(op: &str, arg: &str) -> Line {
    Line::Op(op.into(), vec![arg.into()])
}

/// LD r,A / LD A,(nn) / LD s,A / LD A,r / ALU s
/// LD HL,nn / ALU (HL) performs the same single bus read. No flags change
/// before the operation, including incoming carry for ADC/SBC.
fn memory_alu(lines: &[Line], live: &[CombineLive]) -> Option<Vec<Line>> {
    let [save, read, temp, restore, Line::Op(alu, args), ..] = lines else {
        return None;
    };
    let (r, "a") = ld(save)? else { return None };
    let ("a", src) = ld(read)? else { return None };
    let (s, "a") = ld(temp)? else { return None };
    if reg8(r).is_none()
        || reg8(s).is_none()
        || r == "a"
        || s == "a"
        || r == s
        || ld(restore)? != ("a", r)
        || !matches!(
            alu.as_str(),
            "add" | "adc" | "sub" | "sbc" | "and" | "or" | "xor" | "cp"
        )
        || !(args.len() == 1 || (args.len() == 2 && args[0] == "a"))
        || args.last()? != s
        || live[4].registers & (register_mask(r) | register_mask(s)) != 0
    {
        return None;
    }
    let addr = memory(src)?;
    let mut output = vec![];
    if addr == "hl" || indexed_address(src).is_some() {
        if operand_reads(src) & register_mask(r) != 0 {
            return None;
        }
    } else {
        // Keep numeric accesses direct so the final spill pass can still
        // detect any alias with a compiler-owned RAM cell.
        if register_mask(addr) != 0
            || addr == "sp"
            || indexed(src)
            || live[4].registers & register_mask("hl") != 0
        {
            return None;
        }
        let address @ KnownWord::Address(..) = KnownWord::parse(addr)? else {
            return None;
        };
        let address = address.text();
        output.push(Line::Op("ld".into(), vec!["hl".into(), address]));
    }
    let mut args = args.clone();
    *args.last_mut()? = if indexed_address(src).is_some() {
        src.into()
    } else {
        "(hl)".into()
    };
    output.push(Line::Op(alu.clone(), args));
    Some(output)
}

/// A repeated byte also forms a repeated word. Store low then high, the
/// exact original access order, and reuse HL through a run of adjacent pairs.
fn store_pair(lines: &[Line]) -> Option<Line> {
    let [first, second, ..] = lines else {
        return None;
    };
    let (lo, "a") = ld(first)? else { return None };
    let (hi, "a") = ld(second)? else { return None };
    let addr = memory(lo)?;
    if !addr.starts_with("__eb_obj_")
        || KnownWord::parse(addr)?.add(KnownWord::Number(1))?.text()
            != KnownWord::parse(memory(hi)?)?.text()
    {
        return None;
    }
    Some(Line::Op("ld".into(), vec![lo.into(), "hl".into()]))
}

fn stores(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    let first = store_pair(lines)?;
    if live[1].registers & register_mask("hl") != 0 {
        return None;
    }
    let mut out = vec![
        Line::Op("ld".into(), vec!["l".into(), "a".into()]),
        Line::Op("ld".into(), vec!["h".into(), "a".into()]),
        first,
    ];
    let mut at = 2;
    while let Some(store) = store_pair(&lines[at..]) {
        out.push(store);
        at += 2;
    }
    Some((at, out))
}

/// CP 1/255 can use a one-byte decrement/increment for equality. A test
/// of an end bit can branch on carry after a one-byte rotate. In both
/// cases check A on both edges and account for flags even through joins.
fn compare(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    let Line::Op(operation, args) = lines.first()? else {
        return None;
    };
    if args.len() != 1 || !matches!(operation.as_str(), "cp" | "and") {
        return None;
    }
    let n = number(&args[0])?;
    let discard = live[0].registers & register_mask("a") == 0;
    if operation == "cp" && discard && live[0].flags & !Z == 0 && matches!(n, 1 | 255) {
        return Some((1, vec![op(if n == 1 { "dec" } else { "inc" }, "a")]));
    }
    let Line::Op(branch, b) = lines.get(1)? else {
        return None;
    };
    if !(matches!(branch.as_str(), "jp" | "jr") && b.len() == 2 || branch == "ret" && b.len() == 1)
        || live[1].flags != 0
    {
        return None;
    }
    let (test, condition) = match (operation.as_str(), n, b[0].as_str()) {
        ("cp", 1, c @ ("c" | "nc")) => (op("or", "a"), if c == "c" { "z" } else { "nz" }),
        ("cp", 128, c @ ("c" | "nc")) if discard => (
            Line::Op("rlca".into(), vec![]),
            if c == "c" { "nc" } else { "c" },
        ),
        ("and", 1 | 128, c @ ("z" | "nz")) if discard => (
            Line::Op(if n == 1 { "rrca" } else { "rlca" }.into(), vec![]),
            if c == "z" { "nc" } else { "c" },
        ),
        _ => return None,
    };
    let mut b = b.clone();
    b[0] = condition.into();
    Some((2, vec![test, Line::Op(branch.clone(), b)]))
}

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    let live = combine_liveness(lines, slots, options);
    let mut at = 0;
    let mut out = Vec::new();
    while at < lines.len() {
        let rest = &lines[at..];
        let state = &live[at..];
        if let Some(mut patch) = memory_alu(rest, state) {
            out.append(&mut patch);
            at += 5;
            continue;
        }
        if let Some((n, mut patch)) = stores(rest, state).or_else(|| compare(rest, state)) {
            out.append(&mut patch);
            at += n;
            continue;
        }
        if let [Line::Op(call, callee), Line::Op(ret, args), ..] = rest {
            // The native ABI has no caller cleanup for a known direct callee.
            if options.branch_fusion
                && call == "call"
                && callee.len() == 1
                && ret == "ret"
                && args.is_empty()
                && options.calls.contains_key(&callee[0])
            {
                out.push(op("jp", &callee[0]));
                at += 2;
                continue;
            }
        }
        out.push(lines[at].clone());
        at += 1;
    }
    out
}
