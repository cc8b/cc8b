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

struct Transfer<'a> {
    lo: &'a str,
    hi: &'a str,
    pair: &'static str,
    high: &'a str,
    write: bool,
}

/// Capture A-mediated low/high transfers in bus order. Absolute addressing
/// does not depend on either half of the destination register.
fn transfer(lines: &[Line]) -> Option<Transfer<'_>> {
    let [first, second, third, fourth, ..] = lines else {
        return None;
    };
    let ("a", first) = ld(first)? else {
        return None;
    };
    let (second, "a") = ld(second)? else {
        return None;
    };
    let ("a", third) = ld(third)? else {
        return None;
    };
    let (fourth, "a") = ld(fourth)? else {
        return None;
    };
    let (lo, hi, low, high, write) = if memory(first).is_some() {
        (first, third, second, fourth, false)
    } else {
        (second, fourth, first, third, true)
    };
    let pair = match (low, high) {
        ("l", "h") => "hl",
        ("e", "d") => "de",
        ("c", "b") => "bc",
        _ => return None,
    };
    if [lo, hi]
        .iter()
        .any(|s| indexed(s) || memory(s).is_none_or(|a| register_mask(a) != 0 || a == "sp"))
    {
        return None;
    }
    Some(Transfer {
        lo,
        hi,
        pair,
        high,
        write,
    })
}

fn adjacent(slots: &Slots<'_>, first: &str, second: &str) -> bool {
    if let (Some(lo), Some(hi)) = (slots.address(first, 1), slots.address(second, 1)) {
        return lo + 1 == hi;
    }
    let Some(low) = KnownWord::parse(first) else {
        return false;
    };
    low.add(KnownWord::Number(1))
        .is_some_and(|next| Some(next) == KnownWord::parse(second))
}

pub(super) fn pair_transfers(
    lines: &[Line],
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    let mut slots = None;
    let mut live = None;
    let mut out = Vec::new();
    let mut start = 0;
    for (i, window) in lines.windows(4).enumerate() {
        if i < start {
            continue;
        }
        let Some(Transfer {
            lo,
            hi,
            pair,
            high,
            write,
        }) = transfer(window)
        else {
            continue;
        };
        let slots =
            slots.get_or_insert_with(|| Slots::with_options(values, pinned, lines, options));
        if !adjacent(slots, memory(lo)?, memory(hi)?) {
            continue;
        }
        let live = live.get_or_insert_with(|| combine_liveness(lines, slots, options));
        out.extend_from_slice(&lines[start..i]);
        let (dst, src) = if write { (lo, pair) } else { (pair, lo) };
        out.push(Line::Op("ld".into(), vec![dst.into(), src.into()]));
        if live[i + 3].registers & register_mask("a") != 0 {
            out.push(Line::Op("ld".into(), vec!["a".into(), high.into()]));
        }
        start = i + 4;
    }
    if start == 0 {
        return None;
    }
    out.extend_from_slice(&lines[start..]);
    Some(out)
}

/// Resolve a scratch-pair displacement only when both the pair and all
/// effects of ADD HL on flags can be discarded. Keep relocatable bases.
fn fixed_displacement(
    lines: &[Line],
    live: &[CombineLive],
    options: &MachineOptions,
) -> Option<u16> {
    let [first, Line::Op(add, args), ..] = lines else {
        return None;
    };
    let (pair @ ("bc" | "de"), expr) = ld(first)? else {
        return None;
    };
    if add != "add"
        || args != &["hl", pair]
        || live[1].flags != 0
        || live[1].registers & register_mask(pair) != 0
    {
        return None;
    }
    match KnownWord::parse(expr)? {
        KnownWord::Number(value) => Some(value),
        KnownWord::Address(name, offset) => {
            Some(options.fixed_bases.get(&name)?.wrapping_add(offset))
        }
    }
}

/// Fold a page-aligned base into the zero extension and doublings of a
/// byte index. Seed H with the upper bits of the page number, then insert
/// each remaining bit after its doubling. Carries from L are preserved
/// even when the array crosses a page or the address wraps at 65536.
pub(super) fn page_bases(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    let mut live = None;
    let mut out = Vec::new();
    let mut copied = 0;
    for (at, line) in lines.iter().enumerate() {
        if at < copied || ld(line) != Some(("h", "0")) {
            continue;
        }
        let shifts = lines[at + 1..]
            .iter()
            .take_while(|l| matches!(l, Line::Op(op, args) if op == "add" && args == &["hl", "hl"]))
            .count();
        if !(1..=8).contains(&shifts) {
            continue;
        }
        let end = at + 1 + shifts;
        let after = live.get_or_insert_with(|| combine_liveness(lines, slots, options));
        let Some(base) = fixed_displacement(&lines[end..], &after[end..], options) else {
            continue;
        };
        let page = base >> 8;
        // LD rr,nn / ADD HL,rr costs 4 bytes and 21 clocks. Each INC H
        // costs one byte and four clocks. Require a strict saving in both.
        let mask = (1 << shifts) - 1;
        if base & 255 != 0 || (page & mask).count_ones() >= 4 {
            continue;
        }
        out.extend_from_slice(&lines[copied..at]);
        out.push(Line::Op(
            "ld".into(),
            vec!["h".into(), (page >> shifts).to_string()],
        ));
        for (bit, shift) in (0..shifts).rev().zip(&lines[at + 1..end]) {
            out.push(shift.clone());
            if page & (1 << bit) != 0 {
                out.push(op("inc", "h"));
            }
        }
        copied = end + 2;
    }
    if copied == 0 {
        return None;
    }
    out.extend_from_slice(&lines[copied..]);
    Some(out)
}

/// For lo < hi, unsigned (A - lo) < (hi - lo) selects exactly [lo, hi).
/// Only fold two branches with the same destination. The second comparison's
/// live-out set covers A on either path, including a conditional ABI return.
fn interval(body: &[Line], lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    fn bound(line: &Line) -> Option<u8> {
        let Line::Op(op, args) = line else {
            return None;
        };
        if op != "cp" || args.len() != 1 {
            return None;
        }
        u8::try_from(number(&args[0])?).ok()
    }
    let lo = bound(lines.first()?)?;
    let Line::Op(first, below) = lines.get(1)? else {
        return None;
    };
    if below.first()? != "c" {
        return None;
    }

    // Lowering short-circuit AND can leave a fallthrough block marker.
    // A referenced label, including a switch target, is a second entry.
    let mut next = 2;
    while let Some(Line::Label(name)) = lines.get(next) {
        if !name.starts_with("__eb_label_")
            || body.iter().any(|line| match line {
                Line::Op(_, args) | Line::IndirectJump(args) => {
                    args.iter().any(|a| a.contains(name))
                }
                Line::Other(text) => text.contains(name),
                Line::Label(_) => false,
            })
        {
            return None;
        }
        next += 1;
    }
    let hi = bound(lines.get(next)?)?;
    let Line::Op(last, above) = lines.get(next + 1)? else {
        return None;
    };
    if lo >= hi
        || above.first()? != "nc"
        || live[next + 1].flags != 0
        || live[next].registers & register_mask("a") != 0
    {
        return None;
    }
    match (first.as_str(), last.as_str()) {
        ("ret", "ret") if below.len() == 1 && above.len() == 1 => {}
        ("jr" | "jp", "jr" | "jp")
            if below.len() == 2
                && above.len() == 2
                && below[1] == above[1]
                && body
                    .iter()
                    .any(|line| matches!(line, Line::Label(name) if *name == below[1])) => {}
        _ => return None,
    }
    let mut patch = vec![op("sub", &lo.to_string())];
    patch.extend_from_slice(&lines[2..next]);
    patch.push(op("cp", &(hi - lo).to_string()));
    patch.push(lines[next + 1].clone());
    Some((next + 2, patch))
}

struct Distance<'a> {
    sub: usize,
    scratch: &'a str,
    operand: &'a str,
    target: &'a str,
}

/// Run after common suffixes have been moved to their join. Until then
/// the subtraction can be duplicated in both arms of a conditional.
pub(super) fn distances(
    lines: &[Line],
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    let mut live = None;
    let mut out = Vec::new();
    let mut start = 0;
    for at in 0..lines.len() {
        if at < start {
            continue;
        }
        let Some(distance) = unsigned_distance(lines, &lines[at..]) else {
            continue;
        };
        let state = live.get_or_insert_with(|| {
            let slots = Slots::with_options(values, pinned, lines, options);
            combine_liveness(lines, &slots, options)
        });
        let after = &state[at + distance.sub];
        if after.registers & register_mask(distance.scratch) != 0 || after.flags & !(S | Z) != 0 {
            continue;
        }
        out.extend_from_slice(&lines[start..at]);
        out.push(op("sub", distance.operand));
        out.push(Line::Op(
            "jr".into(),
            vec!["nc".into(), distance.target.into()],
        ));
        out.push(Line::Op("neg".into(), vec![]));
        out.push(Line::Label(distance.target.into()));
        start = at + distance.sub + 1;
    }
    if start == 0 {
        return None;
    }
    out.extend_from_slice(&lines[start..]);
    relative_ranges_valid(&out).then_some(out)
}

/// An unsigned compare and conditional swap before SUB computes |A - r|.
/// Subtract first and negate only on borrow. S and Z still describe the
/// magnitude, but carry, half-borrow and overflow may differ after NEG.
fn unsigned_distance<'a>(body: &[Line], lines: &'a [Line]) -> Option<Distance<'a>> {
    let [copy, Line::Op(cmp, rhs), Line::Op(branch, args), save, swap, tail @ ..] = lines else {
        return None;
    };
    let (tmp, r) = ld(copy)?;
    let [condition, target] = args.as_slice() else {
        return None;
    };
    if cmp != "cp"
        || rhs != &[r]
        || !matches!(branch.as_str(), "jr" | "jp")
        || condition != "nc"
        || tmp == r
        || [tmp, r].iter().any(|s| *s == "a" || reg8(s).is_none())
        || ld(save)? != (tmp, "a")
        || ld(swap)? != ("a", r)
    {
        return None;
    }

    // A lowered empty arm can leave a jump to a second, adjacent label.
    // No other entry may bypass the subtraction, including a switch edge
    // or an address embedded in a table.
    let private_entry = |name: &str| {
        let mut refs = body.iter().flat_map(label_operands).filter(|&s| s == name);
        name.starts_with("__eb_label_") && refs.next().is_some() && refs.next().is_none()
    };
    let join = match tail {
        [Line::Label(label), rest @ ..] if label == target => rest,
        [Line::Op(jump, dest), Line::Label(label), Line::Label(next), rest @ ..]
            if matches!(jump.as_str(), "jr" | "jp")
                && label == target
                && dest == &[next.as_str()]
                && private_entry(next) =>
        {
            rest
        }
        _ => return None,
    };
    let sub = lines.len() - join.len();
    if !matches!(join.first()?, Line::Op(op, args) if op == "sub" && args == &[tmp])
        || !private_entry(target)
    {
        return None;
    }
    Some(Distance {
        sub,
        scratch: tmp,
        operand: r,
        target,
    })
}

/// EX DE,HL implements a complete pair copy in one byte when both
/// halves of its source are dead. It has no effect on the flags.
fn exchange(lines: &[Line], live: &[CombineLive]) -> Option<Line> {
    let [first, second, ..] = lines else {
        return None;
    };
    let source = match (ld(first)?, ld(second)?) {
        (("l", "e"), ("h", "d")) | (("h", "d"), ("l", "e")) => "de",
        (("e", "l"), ("d", "h")) | (("d", "h"), ("e", "l")) => "hl",
        _ => return None,
    };
    (live[1].registers & register_mask(source) == 0)
        .then(|| Line::Op("ex".into(), vec!["de".into(), "hl".into()]))
}

/// Narrow a dead-pair word load followed by `LD A,L` or `LD A,H` back to a
/// single direct byte read, avoiding any unused high/low bus access on slots.
fn narrow_word_to_a(lines: &[Line], slots: &Slots<'_>, live: &[CombineLive]) -> Option<Line> {
    let [first, second, ..] = lines else {
        return None;
    };
    let (pair @ ("hl" | "de" | "bc"), src) = ld(first)? else {
        return None;
    };
    let ("a", half) = ld(second)? else {
        return None;
    };
    let [lo, hi] = super::pair(pair)?;
    let offset = if half == reg_name(lo) {
        0u16
    } else if half == reg_name(hi) {
        1u16
    } else {
        return None;
    };
    if live[1].registers & register_mask(pair) != 0 {
        return None;
    }
    let addr = memory(src)?;
    let cell = slots.address(addr, 2)?;
    if slots.pinned(cell, 2) {
        return None;
    }
    let target = KnownWord::parse(addr)?
        .add(KnownWord::Number(offset))?
        .text();
    if slots.address(&target, 1) != Some(cell + usize::from(offset)) {
        return None;
    }
    Some(Line::Op(
        "ld".into(),
        vec!["a".into(), format!("({target})")],
    ))
}

/// Bypass A in a byte transfer. Only (HL) and (IX+d) accept arbitrary
/// byte registers. A direct load into H or L reads the old address first.
fn direct_byte(lines: &[Line], live: &[CombineLive]) -> Option<Line> {
    let [first, second, ..] = lines else {
        return None;
    };
    let (("a", src), (dst, "a")) = (ld(first)?, ld(second)?) else {
        return None;
    };
    if live[1].registers & register_mask("a") != 0 || src == "a" || dst == "a" {
        return None;
    }
    let indirect = |arg: &str| arg == "(hl)" || indexed_address(arg).is_some();
    let byte = reg8(src).is_some() || number(src).is_some_and(|n| n <= 255);
    // One side must be a register or an immediate. A memory-to-memory
    // transfer must keep both bus accesses, even at the same address.
    if reg8(dst).is_some() && (byte || indirect(src)) || indirect(dst) && byte {
        Some(Line::Op("ld".into(), vec![dst.into(), src.into()]))
    } else {
        None
    }
}

/// If a pair was zeroed by copying the first zero to its other half,
/// discard the first assignment when the next instruction overwrites it.
fn clear_half(lines: &[Line]) -> Option<Vec<Line>> {
    let [first, second, third, ..] = lines else {
        return None;
    };
    let (r, "0") = ld(first)? else { return None };
    let (s, src) = ld(second)?;
    let (dst, value) = ld(third)?;
    if r != src
        || dst != r
        || r == s
        || value == r
        || reg8(value).is_none()
        || reg8(r).is_none()
        || reg8(s).is_none()
    {
        return None;
    }
    Some(vec![
        Line::Op("ld".into(), vec![s.into(), "0".into()]),
        third.clone(),
    ])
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

/// 4-instruction variant of `memory_alu` when the left operand is already in
/// a register `r != a`: `LD A,(nn) / LD s,A / LD A,r / ALU s` -> `LD HL,nn / LD A,r / ALU (HL)`.
fn short_memory_alu(lines: &[Line], live: &[CombineLive]) -> Option<Vec<Line>> {
    let [read, temp, restore, Line::Op(alu, args), ..] = lines else {
        return None;
    };
    let ("a", src) = ld(read)? else { return None };
    let (s, "a") = ld(temp)? else { return None };
    let ("a", r) = ld(restore)? else { return None };
    if reg8(r).is_none()
        || reg8(s).is_none()
        || r == "a"
        || s == "a"
        || r == s
        || !matches!(
            alu.as_str(),
            "add" | "adc" | "sub" | "sbc" | "and" | "or" | "xor" | "cp"
        )
        || !(args.len() == 1 || (args.len() == 2 && args[0] == "a"))
        || args.last()? != s
        || live[3].registers & register_mask(s) != 0
    {
        return None;
    }
    let addr = memory(src)?;
    // For an equality test, compare in the order the operands are
    // already available. This also keeps HL free for the next access.
    // Reversing CP preserves only Z, and leaves the other operand in A.
    if alu == "cp" && live[3].flags & !Z == 0 && live[3].registers & register_mask("a") == 0 {
        return Some(vec![read.clone(), op("cp", r)]);
    }
    let mut output = vec![];
    if addr == "hl" || indexed_address(src).is_some() {
        // Direct `(hl)` or `(ix+d)` operand needs no HL load.
    } else {
        if register_mask(addr) != 0
            || addr == "sp"
            || indexed(src)
            || r == "h"
            || r == "l"
            || live[3].registers & register_mask("hl") != 0
        {
            return None;
        }
        let address @ KnownWord::Address(..) = KnownWord::parse(addr)? else {
            return None;
        };
        output.push(Line::Op("ld".into(), vec!["hl".into(), address.text()]));
    }
    output.push(Line::Op("ld".into(), vec!["a".into(), r.into()]));
    let mut args = args.clone();
    *args.last_mut()? = if indexed_address(src).is_some() {
        src.into()
    } else {
        "(hl)".into()
    };
    output.push(Line::Op(alu.clone(), args));
    Some(output)
}

/// Eliminate stack/register pair shuffles exposed after `stack_spills`.
fn stack_shuffle(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    if let [Line::Op(p1, a1), Line::Op(p2, a2), ..] = lines {
        if p1 == "push" && p2 == "pop" && a1.len() == 1 && a2.len() == 1 {
            if a1[0] == a2[0] {
                return Some((2, vec![]));
            }
            if (a1[0] == "hl" && a2[0] == "de" && live[1].registers & register_mask("hl") == 0)
                || (a1[0] == "de" && a2[0] == "hl" && live[1].registers & register_mask("de") == 0)
            {
                return Some((
                    2,
                    vec![Line::Op("ex".into(), vec!["de".into(), "hl".into()])],
                ));
            }
        }
    }
    if let [Line::Op(p1, a1), Line::Op(ex, a_ex), Line::Op(p2, a2), ..] = lines {
        if p1 == "push"
            && ex == "ex"
            && a_ex == &["de", "hl"]
            && p2 == "pop"
            && ((a1 == &["hl"] && a2 == &["de"]) || (a1 == &["de"] && a2 == &["hl"]))
        {
            return Some((
                3,
                vec![Line::Op("ex".into(), vec!["de".into(), "hl".into()])],
            ));
        }
    }
    if let [c1, c2, Line::Op(pop_op, pop_args), c3, c4, ..] = lines {
        if pop_op == "pop" && pop_args.len() == 1 && live[4].registers & register_mask("bc") == 0 {
            let m = (ld(c1), ld(c2), pop_args[0].as_str(), ld(c3), ld(c4));
            if matches!(
                m,
                (
                    Some(("c", "l")),
                    Some(("b", "h")),
                    "hl",
                    Some(("e", "c")),
                    Some(("d", "b"))
                ) | (
                    Some(("b", "h")),
                    Some(("c", "l")),
                    "hl",
                    Some(("e", "c")),
                    Some(("d", "b"))
                )
            ) {
                return Some((
                    5,
                    vec![
                        Line::Op("ex".into(), vec!["de".into(), "hl".into()]),
                        Line::Op("pop".into(), vec!["hl".into()]),
                    ],
                ));
            }
            if matches!(
                m,
                (
                    Some(("c", "e")),
                    Some(("b", "d")),
                    "de",
                    Some(("l", "c")),
                    Some(("h", "b"))
                ) | (
                    Some(("b", "d")),
                    Some(("c", "e")),
                    "de",
                    Some(("l", "c")),
                    Some(("h", "b"))
                )
            ) {
                return Some((
                    5,
                    vec![
                        Line::Op("ex".into(), vec!["de".into(), "hl".into()]),
                        Line::Op("pop".into(), vec!["de".into()]),
                    ],
                ));
            }
        }
    }
    None
}

fn memory_inc_dec(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    let [first, Line::Op(step, args), third, ..] = lines else {
        return None;
    };
    let ("a", mem1) = ld(first)? else { return None };
    let (mem2, "a") = ld(third)? else { return None };
    if mem1 != mem2 || (mem1 != "(hl)" && indexed_address(mem1).is_none()) {
        return None;
    }
    if live[2].registers & register_mask("a") != 0 {
        return None;
    }
    let op_name = match (step.as_str(), args.as_slice()) {
        ("inc", [a]) if a == "a" => "inc",
        ("dec", [a]) if a == "a" => "dec",
        ("add", [a, n]) if a == "a" && live[2].flags & C == 0 => match number(n)? {
            1 => "inc",
            255 => "dec",
            _ => return None,
        },
        ("sub", [n]) if live[2].flags & C == 0 => match number(n)? {
            1 => "dec",
            255 => "inc",
            _ => return None,
        },
        _ => return None,
    };
    Some((3, vec![op(op_name, mem1)]))
}

/// Let the ALU read through the pointer itself, freeing the temporary
/// for a value live around a loop. The only memory read we can move
/// ahead of the operand is an isolated, unpinned private byte.
fn indirect_alu(
    lines: &[Line],
    live: &[CombineLive],
    slots: &Slots<'_>,
    ordinary_loads: bool,
) -> Option<(usize, Vec<Line>)> {
    let (tmp @ ("b" | "c" | "d" | "e"), src) = ld(lines.first()?)? else {
        return None;
    };
    if src != "(hl)" && indexed_address(src).is_none() {
        return None;
    }
    let mut at = 1;
    if let Some(("a", input)) = ld(lines.get(at)?) {
        let private = slots.retain_private
            && slot_access(&lines[at], slots).is_some_and(|a| !slots.pinned(a.at, a.width));
        // This exchanges the order of two reads. A named byte of a
        // declared object is eligible only in a nonvolatile function.
        let global = ordinary_loads && slots.global_access(&lines[at]);
        if !(private
            || global
            || (reg8(input).is_some() && input != tmp)
            || number(input).is_some())
        {
            return None;
        }
        at += 1;
        // The left operand may also be saved for a second comparison.
        // Never overwrite the source address or the pending operand.
        if let Some((dst @ ("b" | "c" | "d" | "e"), "a")) = ld(lines.get(at)?) {
            if dst == tmp {
                return None;
            }
            at += 1;
        }
    }
    let Line::Op(alu, args) = lines.get(at)? else {
        return None;
    };
    if !matches!(
        alu.as_str(),
        "add" | "adc" | "sub" | "sbc" | "and" | "or" | "xor" | "cp"
    ) || !(args.len() == 1 || (args.len() == 2 && args[0] == "a"))
        || args.last()? != tmp
        || live[at].registers & register_mask(tmp) != 0
    {
        return None;
    }
    let mut patch = lines[1..at].to_vec();
    let mut args = args.clone();
    *args.last_mut()? = src.into();
    patch.push(Line::Op(alu.clone(), args));
    Some((at + 1, patch))
}

/// A register or literal return value can be prepared before the branch
/// without changing its flags. The continuation must discard A. Exclude
/// memory sources, which would introduce a read on the continuation.
fn skipped_return<'a>(lines: &'a [Line], live: &[CombineLive]) -> Option<(&'a str, Line)> {
    let [Line::Op(jump, args), value, Line::Op(ret, none), Line::Label(label), ..] = lines else {
        return None;
    };
    if !matches!(jump.as_str(), "jr" | "jp")
        || args.len() != 2
        || &args[1] != label
        || ret != "ret"
        || !none.is_empty()
        || live[0].registers & register_mask("a") != 0
    {
        return None;
    }
    let load = match value {
        Line::Op(clear, a) if clear == "xor" && a == &["a"] => {
            Line::Op("ld".into(), vec!["a".into(), "0".into()])
        }
        _ => {
            let ("a", src) = ld(value)? else { return None };
            if reg8(src).is_none() && number(src).is_none_or(|n| n > 255) {
                return None;
            }
            value.clone()
        }
    };
    Some((&args[0], load))
}

fn conditional_return(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    let (skip, value) = skipped_return(lines, live)?;
    Some((3, vec![value, op("ret", inverse_condition(skip)?)]))
}

/// Commutative ALU and comparison shuffles:
/// `LD r,A / LD A,X / OP r` -> `OP X` when `r` is dead (or `LD r,A / OP X` when `r` is live).
fn shuffled_alu(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    let [first, second, Line::Op(alu, args), ..] = lines else {
        return None;
    };
    let (r, "a") = ld(first)? else { return None };
    let ("a", x) = ld(second)? else { return None };
    if reg8(r).is_none()
        || r == "a"
        || !(args.len() == 1 || (args.len() == 2 && args[0] == "a"))
        || args.last()? != r
    {
        return None;
    }
    let valid_x = (reg8(x).is_some() && x != r && x != "a")
        || number(x).is_some_and(|n| n <= 255)
        || (x == "(hl)" && r != "h" && r != "l")
        || indexed_address(x).is_some();
    if !valid_x {
        return None;
    }
    // X < A skips the return. Comparing A with X instead lets RET C
    // and RET Z cover the two failure cases, including equality at 255.
    if alu == "cp"
        && live[2].registers & register_mask(r) == 0
        && live.get(3).is_some_and(|state| state.flags == 0)
    {
        if let Some(("c", value)) = skipped_return(&lines[3..], &live[3..]) {
            return Some((6, vec![op("cp", x), value, op("ret", "c"), op("ret", "z")]));
        }
    }
    let ok = matches!(alu.as_str(), "add" | "adc" | "and" | "or" | "xor")
        || (alu == "cp" && live[2].registers & register_mask("a") == 0 && live[2].flags & !Z == 0);
    if !ok {
        return None;
    }
    let mut new_args = args.clone();
    *new_args.last_mut()? = x.into();
    if live[2].registers & register_mask(r) == 0 {
        Some((3, vec![Line::Op(alu.clone(), new_args)]))
    } else {
        Some((3, vec![first.clone(), Line::Op(alu.clone(), new_args)]))
    }
}

/// Eliminate `EX DE,HL` around pair INC/DEC and use native `(BC)`/`(DE)`
/// accumulator accesses instead of copying `BC`/`DE` through `HL`.
fn indirect_pair(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    if let [Line::Op(ex1, a1), Line::Op(step, a2), Line::Op(ex2, a3), ..] = lines {
        if ex1 == "ex"
            && a1 == &["de", "hl"]
            && matches!(step.as_str(), "inc" | "dec")
            && a2 == &["hl"]
            && ex2 == "ex"
            && a3 == &["de", "hl"]
        {
            return Some((3, vec![op(step, "de")]));
        }
    }
    let pair_copy = |a: &Line, b: &Line| -> Option<&'static str> {
        match (ld(a)?, ld(b)?) {
            (("l", "e"), ("h", "d")) | (("h", "d"), ("l", "e")) => Some("de"),
            (("l", "c"), ("h", "b")) | (("h", "b"), ("l", "c")) => Some("bc"),
            _ => None,
        }
    };
    let rewrite_hl_acc = |line: &Line, p: &str| -> Option<Line> {
        match ld(line)? {
            ("a", "(hl)") => Some(Line::Op("ld".into(), vec!["a".into(), format!("({p})")])),
            ("(hl)", "a") => Some(Line::Op("ld".into(), vec![format!("({p})"), "a".into()])),
            _ => None,
        }
    };
    if let [Line::Op(p1, pa1), c1, c2, acc, Line::Op(p2, pa2), ..] = lines {
        if p1 == "push" && pa1 == &["hl"] && p2 == "pop" && pa2 == &["hl"] {
            if let Some(p) = pair_copy(c1, c2) {
                if let Some(direct) = rewrite_hl_acc(acc, p) {
                    return Some((5, vec![direct]));
                }
            }
        }
    }
    if let [c1, c2, acc, ..] = lines {
        if live[2].registers & register_mask("hl") == 0 {
            if let Some(p) = pair_copy(c1, c2) {
                if let Some(direct) = rewrite_hl_acc(acc, p) {
                    return Some((3, vec![direct]));
                }
            }
        }
    }
    None
}

/// Fold 2+ sequential (`+1`/`-1`) direct byte stores to the same `__eb_obj_*`
/// into an `HL` cursor walk (`LD HL,obj+d / LD (HL),k / INC|DEC HL / ...`)
/// whenever strictly smaller and no slower, preserving exact bus write order.
fn sequential_global_stores(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    #[derive(Clone, Copy)]
    enum Val {
        IncomingA,
        Imm(u8),
    }
    struct Step {
        delta: i16,
        val: Val,
        end_idx: usize,
        any_flag_write: bool,
        had_a_change: bool,
        last_a_imm: Option<u8>,
        old_bytes: usize,
        old_t: usize,
    }
    let a_set = |line: &Line| -> Option<(u8, bool, usize, usize)> {
        if let Some(("a", src)) = ld(line) {
            if let Some(b) = number(src).and_then(|n| u8::try_from(n).ok()) {
                return Some((b, false, 2, 7));
            }
        }
        if matches!(line, Line::Op(op, args) if matches!(op.as_str(), "xor" | "sub") && args == &["a"])
        {
            return Some((0, true, 1, 4));
        }
        None
    };

    let mut pos = 0usize;
    let mut base_sym = String::new();
    let mut base_off = 0u16;
    let mut prev_off = 0u16;
    let mut cur_a = Val::IncomingA;
    let mut any_flag_write = false;
    let mut had_a_change = false;
    let mut last_a_imm = None;
    let mut old_bytes = 0usize;
    let mut old_t = 0usize;
    let mut steps = Vec::<Step>::new();

    while pos < lines.len() && steps.len() < 16 {
        let mut step_bytes = 0usize;
        let mut step_t = 0usize;
        let mut step_flag = false;
        let mut step_a_change = false;
        let mut next_pos = pos;
        let mut step_val = cur_a;
        let mut step_imm = last_a_imm;

        if let Some((imm, fw, b, t)) = a_set(&lines[next_pos]) {
            step_val = Val::Imm(imm);
            step_imm = Some(imm);
            step_flag = fw;
            step_a_change = true;
            step_bytes += b;
            step_t += t;
            next_pos += 1;
        }
        let Some(store_line) = lines.get(next_pos) else {
            break;
        };
        let Some((dst, "a")) = ld(store_line) else {
            break;
        };
        let Some(addr) = memory(dst) else {
            break;
        };
        if !addr.starts_with("__eb_obj_") {
            break;
        }
        let Some(KnownWord::Address(sym, off)) = KnownWord::parse(addr) else {
            break;
        };
        let delta = if steps.is_empty() {
            base_sym = sym;
            base_off = off;
            0
        } else {
            if sym != base_sym {
                break;
            }
            let d = off.wrapping_sub(prev_off) as i16;
            if !matches!(d, 1 | -1) {
                break;
            }
            d
        };
        prev_off = off;
        cur_a = step_val;
        any_flag_write |= step_flag;
        had_a_change |= step_a_change;
        last_a_imm = step_imm;
        old_bytes += step_bytes + 3;
        old_t += step_t + 13;
        steps.push(Step {
            delta,
            val: step_val,
            end_idx: next_pos,
            any_flag_write,
            had_a_change,
            last_a_imm,
            old_bytes,
            old_t,
        });
        pos = next_pos + 1;
    }

    if steps.len() < 2 {
        return None;
    }

    let start_addr = KnownWord::Address(base_sym, base_off).text();
    for len in (2..=steps.len()).rev() {
        let last = &steps[len - 1];
        if live[last.end_idx].registers & register_mask("hl") != 0 {
            continue;
        }
        let flags_live = live[last.end_idx].flags != 0;
        if last.any_flag_write && flags_live {
            continue;
        }
        let a_live = live[last.end_idx].registers & register_mask("a") != 0;
        if a_live && last.had_a_change {
            continue;
        }
        let mut patch = vec![Line::Op("ld".into(), vec!["hl".into(), start_addr.clone()])];
        let mut new_bytes = 3usize;
        let mut new_t = 10usize;
        for (idx, st) in steps[..len].iter().enumerate() {
            if idx > 0 {
                patch.push(op(if st.delta > 0 { "inc" } else { "dec" }, "hl"));
                new_bytes += 1;
                new_t += 6;
            }
            let is_last_with_live_a =
                idx + 1 == len && a_live && last.had_a_change && last.last_a_imm.is_some();
            if is_last_with_live_a {
                let k = last.last_a_imm.unwrap();
                if k == 0 && !flags_live {
                    patch.push(op("xor", "a"));
                    new_bytes += 1;
                    new_t += 4;
                } else {
                    patch.push(Line::Op("ld".into(), vec!["a".into(), k.to_string()]));
                    new_bytes += 2;
                    new_t += 7;
                }
                patch.push(Line::Op("ld".into(), vec!["(hl)".into(), "a".into()]));
                new_bytes += 1;
                new_t += 7;
            } else {
                match st.val {
                    Val::IncomingA => {
                        patch.push(Line::Op("ld".into(), vec!["(hl)".into(), "a".into()]));
                        new_bytes += 1;
                        new_t += 7;
                    }
                    Val::Imm(k) => {
                        patch.push(Line::Op("ld".into(), vec!["(hl)".into(), k.to_string()]));
                        new_bytes += 2;
                        new_t += 10;
                    }
                }
            }
        }
        if new_bytes < last.old_bytes && new_t <= last.old_t {
            return Some((last.end_idx + 1, patch));
        }
    }
    None
}

/// Retarget a byte load to the register that takes its only use. The
/// source is read at its original position, so its address and value may
/// change before the copy. Both registers must be untouched in between.
fn coalesce_copy(
    lines: &[Line],
    live: &[CombineLive],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Option<(usize, Vec<Line>)> {
    let (tmp, src) = ld(lines.first()?)?;
    reg8(tmp)?;
    // Only these operands are legal for every byte destination.
    if !(reg8(src).is_some()
        || number(src).is_some_and(|n| n <= 255)
        || src == "(hl)"
        || indexed_address(src).is_some())
    {
        return None;
    }
    let empty_labels = BTreeSet::new();
    let tmp_mask = register_mask(tmp);
    let mut touched = 0;
    // Bound the scan to the next copy and at most twelve intervening ops.
    for (at, line) in lines.iter().enumerate().take(14).skip(1) {
        if let Some((dst, from)) = ld(line) {
            if from == tmp && reg8(dst).is_some() {
                if dst == tmp
                    || touched & register_mask(dst) != 0
                    || live[at].registers & tmp_mask != 0
                {
                    return None;
                }
                let mut patch = Vec::with_capacity(at);
                patch.push(Line::Op("ld".into(), vec![dst.into(), src.into()]));
                patch.extend_from_slice(&lines[1..at]);
                return Some((at + 1, patch));
            }
        }
        let Line::Op(op, _) = line else { break };
        if matches!(
            op.as_str(),
            "jr" | "jp" | "djnz" | "call" | "ret" | "halt" | "ldir" | "lddr" | "ldi" | "ldd"
        ) || bytes(line).is_none()
        {
            break;
        }
        let (read, write, _) = register_effects(line, slots, options, &empty_labels);
        touched |= read | write;
        if touched & tmp_mask != 0 {
            break;
        }
    }
    None
}

/// Fold post-increment/decrement zero test (`if (x++)` / `if (x--)`):
/// `LD A,(nn) / LD r,A / INC|DEC A / LD (nn),A / LD A,r / OR r|A` (10 B, 41 T)
/// -> `LD HL,nn / LD A,(HL) / INC|DEC A / LD (HL),A / DEC|INC A` (7 B, 32 T),
/// preserving the exact 1-read, 1-write bus order, `A = old_val`, and `S|Z` flags.
fn post_inc_test(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    let [l0, l1, Line::Op(step, s_args), l3, l4, Line::Op(test_op, t_args), ..] = lines else {
        return None;
    };
    let ("a", mem_src) = ld(l0)? else { return None };
    let (r, "a") = ld(l1)? else { return None };
    let (mem_dst, "a") = ld(l3)? else { return None };
    let ("a", r2) = ld(l4)? else { return None };
    if reg8(r).is_none()
        || r == "a"
        || r2 != r
        || !matches!(step.as_str(), "inc" | "dec")
        || s_args != &["a"]
        || test_op != "or"
        || t_args.len() != 1
        || (t_args[0] != r && t_args[0] != "a")
    {
        return None;
    }
    let addr1 = memory(mem_src)?;
    let addr2 = memory(mem_dst)?;
    if register_mask(addr1) != 0
        || addr1 == "sp"
        || indexed(mem_src)
        || indexed(mem_dst)
        || live[5].registers & (register_mask(r) | register_mask("hl")) != 0
        || live[5].flags & !(S | Z) != 0
    {
        return None;
    }
    let w1 @ KnownWord::Address(..) = KnownWord::parse(addr1)? else {
        return None;
    };
    let w2 = KnownWord::parse(addr2)?;
    if w1.text() != w2.text() {
        return None;
    }
    let undo = if step == "inc" { "dec" } else { "inc" };
    Some((
        6,
        vec![
            Line::Op("ld".into(), vec!["hl".into(), w1.text()]),
            Line::Op("ld".into(), vec!["a".into(), "(hl)".into()]),
            op(step, "a"),
            Line::Op("ld".into(), vec!["(hl)".into(), "a".into()]),
            op(undo, "a"),
        ],
    ))
}

/// Branchless carry constant materialization and compact Z/NZ diamond arms:
/// `LD A,k1 / JR cc,lbl / LD A,k2 / lbl:` when flags are dead at `lbl:`.
fn constant_diamond(lines: &[Line], live: &[CombineLive]) -> Option<(usize, Vec<Line>)> {
    let [first, Line::Op(br, b_args), third, Line::Label(lbl), ..] = lines else {
        return None;
    };
    if !matches!(br.as_str(), "jr" | "jp") || b_args.len() != 2 || &b_args[1] != lbl {
        return None;
    }
    let ("a", k1_s) = ld(first)? else { return None };
    let ("a", k2_s) = ld(third)? else { return None };
    let k1 = u8::try_from(number(k1_s)?).ok()?;
    let k2 = u8::try_from(number(k2_s)?).ok()?;
    if k1 == k2 || live[2].flags != 0 {
        return None;
    }
    match b_args[0].as_str() {
        "c" | "nc" => {
            let (kc, knc) = if b_args[0] == "c" { (k1, k2) } else { (k2, k1) };
            let mut seq = if kc == 255 && knc == 0 {
                vec![Line::Op("sbc".into(), vec!["a".into(), "a".into()])]
            } else if kc == 255 {
                vec![
                    Line::Op("sbc".into(), vec!["a".into(), "a".into()]),
                    op("or", &knc.to_string()),
                ]
            } else if knc == 0 {
                vec![
                    Line::Op("sbc".into(), vec!["a".into(), "a".into()]),
                    op("and", &kc.to_string()),
                ]
            } else if knc == 255 {
                vec![
                    Line::Op("ccf".into(), vec![]),
                    Line::Op("sbc".into(), vec!["a".into(), "a".into()]),
                    op("or", &kc.to_string()),
                ]
            } else if kc == 0 {
                vec![
                    Line::Op("ccf".into(), vec![]),
                    Line::Op("sbc".into(), vec!["a".into(), "a".into()]),
                    op("and", &knc.to_string()),
                ]
            } else if kc == knc.wrapping_add(1) {
                vec![
                    Line::Op("ld".into(), vec!["a".into(), knc.to_string()]),
                    Line::Op("adc".into(), vec!["a".into(), "0".into()]),
                ]
            } else if knc == kc.wrapping_add(1) {
                vec![
                    Line::Op("ld".into(), vec!["a".into(), knc.to_string()]),
                    Line::Op("sbc".into(), vec!["a".into(), "0".into()]),
                ]
            } else {
                vec![
                    Line::Op("sbc".into(), vec!["a".into(), "a".into()]),
                    op("and", &(kc ^ knc).to_string()),
                    op("xor", &knc.to_string()),
                ]
            };
            seq.push(Line::Label(lbl.clone()));
            Some((4, seq))
        }
        "z" | "nz" => {
            let short_second = if k2 == 0 {
                op("xor", "a")
            } else if k2 == k1.wrapping_add(1) {
                op("inc", "a")
            } else if k1 == k2.wrapping_add(1) {
                op("dec", "a")
            } else if k2 == !k1 {
                Line::Op("cpl".into(), vec![])
            } else {
                return None;
            };
            Some((
                4,
                vec![
                    first.clone(),
                    lines[1].clone(),
                    short_second,
                    Line::Label(lbl.clone()),
                ],
            ))
        }
        _ => None,
    }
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
        if let Some(delta) = fixed_displacement(rest, state, options) {
            if delta == 0 {
                at += 2;
                continue;
            }
            // Whole-page numeric displacements leave L intact. Preserve
            // symbolic operands for subsequent folding and relocation.
            if options.spill_webs
                && delta & 255 == 0
                && ld(&lines[at]).and_then(|(_, src)| number(src)).is_some()
            {
                match delta >> 8 {
                    1 => out.push(Line::Op("inc".into(), vec!["h".into()])),
                    255 => out.push(Line::Op("dec".into(), vec!["h".into()])),
                    _ if state[1].registers & register_mask("a") == 0 => {
                        out.push(Line::Op("ld".into(), vec!["a".into(), "h".into()]));
                        out.push(Line::Op(
                            "add".into(),
                            vec!["a".into(), (delta >> 8).to_string()],
                        ));
                        out.push(Line::Op("ld".into(), vec!["h".into(), "a".into()]));
                    }
                    _ => {
                        out.extend_from_slice(&rest[..2]);
                    }
                }
                at += 2;
                continue;
            }
        }
        if let Some((n, mut patch)) = stack_shuffle(rest, state)
            .or_else(|| indirect_pair(rest, state))
            .or_else(|| memory_inc_dec(rest, state))
            .or_else(|| post_inc_test(rest, state))
            .or_else(|| indirect_alu(rest, state, slots, options.ordinary_loads))
            .or_else(|| shuffled_alu(rest, state))
            .or_else(|| conditional_return(rest, state))
            .or_else(|| constant_diamond(rest, state))
        {
            out.append(&mut patch);
            at += n;
            continue;
        }
        if let Some((n, mut patch)) = interval(lines, rest, state) {
            out.append(&mut patch);
            at += n;
            continue;
        }
        if let Some(transfer) = exchange(rest, state)
            .or_else(|| direct_byte(rest, state))
            .or_else(|| narrow_word_to_a(rest, slots, state))
        {
            out.push(transfer);
            at += 2;
            continue;
        }
        if let Some(mut patch) = clear_half(rest) {
            out.append(&mut patch);
            at += 3;
            continue;
        }
        if let Some(mut patch) = memory_alu(rest, state) {
            out.append(&mut patch);
            at += 5;
            continue;
        }
        if let Some(mut patch) = short_memory_alu(rest, state) {
            out.append(&mut patch);
            at += 4;
            continue;
        }
        if let Some((n, mut patch)) = coalesce_copy(rest, state, slots, options)
            .or_else(|| stores(rest, state))
            .or_else(|| sequential_global_stores(rest, state))
            .or_else(|| compare(rest, state))
        {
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
