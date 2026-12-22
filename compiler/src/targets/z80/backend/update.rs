//! Native byte updates selected from exact load/update/store sequences.
//!
//! No memory read is invented or removed, including for volatile memory.
//! An INC/DEC (HL) requires a dead accumulator and a check of all changed
//! flags, including undocumented X/Y. A live result can still use HL for
//! both accesses while keeping the original calculation in A.
use super::*;

#[derive(Clone, Copy)]
struct Update {
    opcode: &'static str,
    different_flags: u8,
}

fn byte_update(line: &Line) -> Option<Update> {
    let Line::Op(opcode, arguments) = line else {
        return None;
    };
    match (opcode.as_str(), arguments.as_slice()) {
        ("inc", [register]) if register == "a" => Some(Update {
            opcode: "inc",
            different_flags: 0,
        }),
        ("dec", [register]) if register == "a" => Some(Update {
            opcode: "dec",
            different_flags: 0,
        }),
        ("add", [register, amount]) if register == "a" && number(amount) == Some(1) => {
            Some(Update {
                opcode: "inc",
                different_flags: C,
            })
        }
        ("sub", [amount]) if number(amount) == Some(1) => Some(Update {
            opcode: "dec",
            different_flags: C,
        }),
        _ => None,
    }
}

/// Identity tests leave A unchanged, but their flags are not identical to
/// arithmetic flags: parity differs from overflow, and CP takes X/Y from its
/// operand. The common S/Z result may be retained only when every difference
/// is dead after the test.
fn zero_test_difference(line: &Line) -> Option<u8> {
    let Line::Op(opcode, arguments) = line else {
        return None;
    };
    if arguments.len() != 1 {
        return None;
    }
    let operand = &arguments[0];
    match opcode.as_str() {
        "or" if operand == "a" || number(operand) == Some(0) => Some(C | N | P | H),
        "xor" if number(operand) == Some(0) => Some(C | N | P | H),
        "and" if operand == "a" || number(operand) == Some(255) => Some(C | N | P | H),
        "cp" if number(operand) == Some(0) => Some(C | N | P | H | 0x28),
        _ => None,
    }
}

fn next_operation(lines: &[Line], after: usize) -> Option<usize> {
    let at = (after + 1..lines.len()).find(|&at| !matches!(lines[at], Line::Other(_)))?;
    matches!(lines[at], Line::Op(..)).then_some(at)
}

fn same_address(left: &str, right: &str, slots: &Slots<'_>) -> bool {
    if left == right {
        return true;
    }
    if let (Some(left), Some(right)) = (slots.address(left, 1), slots.address(right, 1)) {
        return left == right;
    }
    match (KnownWord::parse(left), KnownWord::parse(right)) {
        (Some(left), Some(right)) => left.text() == right.text(),
        _ => false,
    }
}

/// Return flag-neutral address setup only when no live register is destroyed.
/// BC/DE indirect operations are supported with two byte moves to HL; an
/// already-live HL pointer needs no setup and remains unchanged.
fn address_setup(address: &str, live: CombineLive) -> Option<Vec<Line>> {
    if address == "hl" {
        return Some(vec![]);
    }
    if live.registers & register_mask("hl") != 0 {
        return None;
    }
    let instructions = match address {
        "bc" => vec![("l", "c".into()), ("h", "b".into())],
        "de" => vec![("l", "e".into()), ("h", "d".into())],
        _ => vec![("hl", KnownWord::parse(address)?.text())],
    };
    Some(
        instructions
            .into_iter()
            .map(|(to, from)| Line::Op("ld".into(), vec![to.into(), from]))
            .collect(),
    )
}

fn fusion(
    lines: &[Line],
    at: usize,
    slots: &Slots<'_>,
    live: &[CombineLive],
    defer_private: bool,
) -> Option<(usize, Vec<Line>)> {
    let Line::Op(opcode, arguments) = &lines[at] else {
        return None;
    };
    if opcode != "ld" || arguments.len() != 2 || arguments[0] != "a" || indexed(&arguments[1]) {
        return None;
    }
    let address = memory(&arguments[1])?;
    // Materializing this private address would pin the counter to
    // memory before register allocation, also losing the proof that
    // unrelated writes cannot observe the other frame cells.
    if defer_private && slots.address(address, 1).is_some() {
        return None;
    }
    let arithmetic = next_operation(lines, at)?;
    let update = byte_update(&lines[arithmetic])?;
    let store = next_operation(lines, arithmetic)?;
    let stores_same_byte = matches!(&lines[store], Line::Op(op, args)
        if op == "ld" && args.len() == 2 && args[1] == "a"
        && memory(&args[0]).is_some_and(|destination| same_address(address, destination, slots)));
    if !stores_same_byte {
        return None;
    }
    let tested = next_operation(lines, store)
        .and_then(|test| zero_test_difference(&lines[test]).map(|different| (test, different)));
    // Prefer the test-inclusive candidate. If its flags are observable, the
    // shorter candidate is still considered independently.
    for (end, different) in tested.into_iter().chain([(store, update.different_flags)]) {
        // BC/DE-to-HL moves tie byte size and lose one cycle for an existing
        // INC/DEC A without a removable test.
        if matches!(address, "bc" | "de") && end == store && update.different_flags == 0 {
            continue;
        }
        if live[end].registers & register_mask("a") != 0 || live[end].flags & different != 0 {
            continue;
        }
        if let Some(mut replacement) = address_setup(address, live[end]) {
            replacement.push(Line::Op(update.opcode.into(), vec!["(hl)".into()]));
            return Some((end, replacement));
        }
    }
    None
}

pub(super) fn apply(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
    defer_private: bool,
) -> Vec<Line> {
    let live = combine_liveness(lines, slots, options);
    let mut output = Vec::with_capacity(lines.len());
    let mut at = 0;
    while at < lines.len() {
        if let Some((end, replacement)) = fusion(lines, at, slots, &live, defer_private) {
            // Preserve comments and blank lines, never labels or executable
            // operations from outside the recognized sequence.
            output.extend(
                lines[at..=end]
                    .iter()
                    .filter(|line| matches!(line, Line::Other(_)))
                    .cloned(),
            );
            output.extend(replacement);
            at = end + 1;
            continue;
        }
        // A live new value prevents memory fusion, but the native accumulator
        // opcode still saves one byte and three T-states when carry is dead.
        if let Some(update) = byte_update(&lines[at]) {
            if update.different_flags != 0 && live[at].flags & update.different_flags == 0 {
                output.push(Line::Op(update.opcode.into(), vec!["a".into()]));
                at += 1;
                continue;
            }
        }
        output.push(lines[at].clone());
        at += 1;
    }
    output
}

/// Exactly the accumulator operations that can run with HL repurposed.
/// In particular, reject H, L, (HL), carry consumers on words and labels.
fn accumulator_op(line: &Line) -> bool {
    let Line::Op(op, args) = line else {
        return false;
    };
    let input = |arg: &str| matches!(arg, "a" | "b" | "c" | "d" | "e") || number(arg).is_some();
    match (op.as_str(), args.as_slice()) {
        ("inc" | "dec" | "rl" | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl", [dst]) => dst == "a",
        ("add" | "adc" | "sbc", [dst, src]) => dst == "a" && input(src),
        ("and" | "or" | "xor" | "sub", [src]) => input(src),
        ("rla" | "rra" | "rlca" | "rrca" | "neg" | "daa" | "cpl", []) => true,
        _ => false,
    }
}

fn non_hl_guard_op(line: &Line) -> bool {
    if accumulator_op(line) {
        return true;
    }
    let Line::Op(op, args) = line else {
        return false;
    };
    let byte_reg = |arg: &str| matches!(arg, "a" | "b" | "c" | "d" | "e");
    match (op.as_str(), args.as_slice()) {
        ("cp", [src]) => byte_reg(src) || number(src).is_some(),
        ("bit", [bit, reg]) => number(bit).is_some() && byte_reg(reg),
        ("ld", [dst, src]) => {
            byte_reg(dst) && (byte_reg(src) || number(src).is_some_and(|n| n <= 255))
        }
        _ => false,
    }
}

/// Replace two absolute LDs (6 bytes, 26 T-states) by loading HL once
/// and accessing (HL) twice (5 bytes, 24 T-states), or hoist `LD HL,nn`
/// ahead of a conditional guard (`LD A,(nn) / test / JR cc,skip / LD HL,nn`
/// -> `LD HL,nn / LD A,(HL) / test / JR cc,skip`, saving 2 bytes). Run after
/// spill selection so taking a private address cannot inhibit promotion.
pub(super) fn reuse_addresses(
    lines: &[Line],
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    let mut slots_cache = None;
    let mut live = None;
    let mut out = Vec::new();
    let mut start = 0;
    for (at, line) in lines.iter().enumerate() {
        if at < start {
            continue;
        }
        let Line::Op(op, args) = line else { continue };
        if op != "ld" || args.len() != 2 || args[0] != "a" || !args[1].starts_with('(') {
            continue;
        }
        let Some(address) = memory(&args[1]) else {
            continue;
        };
        if pair(address).is_some() || indexed(&args[1]) || KnownWord::parse(address).is_none() {
            continue;
        }
        let end = at
            + 1
            + lines[at + 1..]
                .iter()
                .take_while(|l| accumulator_op(l))
                .count();
        if matches!(lines.get(end), Some(Line::Op(op, dst))
            if op == "ld" && dst.len() == 2 && dst[0] == args[1] && dst[1] == "a")
        {
            let slots = slots_cache
                .get_or_insert_with(|| Slots::with_options(values, pinned, lines, options));
            let live = live.get_or_insert_with(|| combine_liveness(lines, slots, options));
            if live[end].registers & register_mask("hl") == 0 {
                out.extend_from_slice(&lines[start..at]);
                out.push(Line::Op("ld".into(), vec!["hl".into(), address.into()]));
                out.push(Line::Op("ld".into(), vec!["a".into(), "(hl)".into()]));
                out.extend_from_slice(&lines[at + 1..end]);
                out.push(Line::Op("ld".into(), vec!["(hl)".into(), "a".into()]));
                start = end + 1;
                continue;
            }
        }
        // Conditional guard before `LD HL,address`:
        // `LD A,(address) / <non_hl_guard_op>+ / JR|JP cc,skip | RET cc / LD HL,address`
        let guard_end = at
            + 1
            + lines[at + 1..]
                .iter()
                .take_while(|l| non_hl_guard_op(l))
                .count();
        if guard_end > at + 1 {
            let is_cond_branch = matches!(
                lines.get(guard_end),
                Some(Line::Op(bop, bargs))
                    if (matches!(bop.as_str(), "jr" | "jp") && bargs.len() == 2)
                        || (bop == "ret" && bargs.len() == 1)
            );
            if is_cond_branch {
                let slots = slots_cache
                    .get_or_insert_with(|| Slots::with_options(values, pinned, lines, options));
                let reloads_hl = matches!(
                    lines.get(guard_end + 1),
                    Some(Line::Op(lop, largs))
                        if lop == "ld" && largs.len() == 2 && largs[0] == "hl"
                            && same_address(address, &largs[1], slots)
                );
                if reloads_hl {
                    let live = live.get_or_insert_with(|| combine_liveness(lines, slots, options));
                    if live[guard_end].registers & register_mask("hl") == 0 {
                        out.extend_from_slice(&lines[start..at]);
                        out.push(Line::Op("ld".into(), vec!["hl".into(), address.into()]));
                        out.push(Line::Op("ld".into(), vec!["a".into(), "(hl)".into()]));
                        out.extend_from_slice(&lines[at + 1..=guard_end]);
                        start = guard_end + 2;
                    }
                }
            }
        }
    }
    if start == 0 {
        return None;
    }
    out.extend_from_slice(&lines[start..]);
    let out = step_consecutive_hl(&out, values, pinned, options);
    relative_ranges_valid(&out).then_some(out)
}

/// After hoisting `LD HL,nn` across adjacent guards (e.g. consecutive timers),
/// step `HL` with 1-byte `INC/DEC HL` (`|delta| <= 2`) wherever all incoming
/// CFG edges agree on the previous symbolic `HL` address.
fn step_consecutive_hl(
    lines: &[Line],
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> Vec<Line> {
    if lines.is_empty() {
        return Vec::new();
    }
    let slots = Slots::with_options(values, pinned, lines, options);
    let edges = successors(lines);
    let labels: BTreeSet<_> = lines
        .iter()
        .filter_map(|l| match l {
            Line::Label(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    let mut preds = vec![Vec::new(); lines.len()];
    for (from, next) in edges.iter().enumerate() {
        for &to in next {
            preds[to].push(from);
        }
    }
    #[derive(Clone, PartialEq, Eq)]
    enum HlState {
        Unset,
        Known(KnownWord),
        Unknown,
    }
    let mut incoming = vec![HlState::Unset; lines.len()];
    let mut outgoing = vec![HlState::Unset; lines.len()];
    let hl_mask = register_mask("hl");
    for _ in 0..=lines.len().min(512) {
        let mut changed = false;
        for (at, line) in lines.iter().enumerate() {
            let mut cur = if at == 0 {
                HlState::Unknown
            } else {
                HlState::Unset
            };
            for &p in &preds[at] {
                cur = match (cur, &outgoing[p]) {
                    (HlState::Unset, s) => s.clone(),
                    (s, HlState::Unset) => s,
                    (HlState::Known(a), HlState::Known(b)) if a == *b => HlState::Known(a),
                    _ => HlState::Unknown,
                };
            }
            let nxt = match line {
                Line::Op(op, args) if op == "ld" && args.len() == 2 && args[0] == "hl" => {
                    if memory(&args[1]).is_none() {
                        KnownWord::parse(&args[1])
                            .map(HlState::Known)
                            .unwrap_or(HlState::Unknown)
                    } else {
                        HlState::Unknown
                    }
                }
                Line::Op(op, args) if matches!(op.as_str(), "inc" | "dec") && args == &["hl"] => {
                    if let HlState::Known(w) = &cur {
                        w.clone()
                            .add(KnownWord::Number(if op == "inc" { 1 } else { u16::MAX }))
                            .map(HlState::Known)
                            .unwrap_or(HlState::Unknown)
                    } else {
                        HlState::Unknown
                    }
                }
                Line::Op(op, _) if op == "call" => HlState::Unknown,
                _ => {
                    let (_, w, _) = register_effects(line, &slots, options, &labels);
                    if w & hl_mask != 0 {
                        HlState::Unknown
                    } else {
                        cur.clone()
                    }
                }
            };
            if cur != incoming[at] || nxt != outgoing[at] {
                incoming[at] = cur;
                outgoing[at] = nxt;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut result = Vec::with_capacity(lines.len());
    for (at, line) in lines.iter().enumerate() {
        if let (HlState::Known(KnownWord::Address(sa, oa)), Line::Op(op, args)) =
            (&incoming[at], line)
        {
            if op == "ld" && args.len() == 2 && args[0] == "hl" && memory(&args[1]).is_none() {
                if let Some(KnownWord::Address(sb, ob)) = KnownWord::parse(&args[1]) {
                    if *sa == sb {
                        let delta = ob.wrapping_sub(*oa) as i16;
                        if (-2..=2).contains(&delta) {
                            for _ in 0..delta.unsigned_abs() {
                                result.push(Line::Op(
                                    if delta > 0 { "inc" } else { "dec" }.into(),
                                    vec!["hl".into()],
                                ));
                            }
                            continue;
                        }
                    }
                }
            }
        }
        result.push(line.clone());
    }
    result
}
