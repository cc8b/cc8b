//! Native byte updates selected from exact load/update/store sequences.
//!
//! An INC/DEC (HL) performs the same one read and one write as the source
//! sequence. No memory read is invented or removed, including for volatile
//! memory. The accumulator and any introduced address register must be dead;
//! all changed flag bits, including undocumented X/Y, are checked explicitly.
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
) -> Option<(usize, Vec<Line>)> {
    let Line::Op(opcode, arguments) = &lines[at] else {
        return None;
    };
    if opcode != "ld" || arguments.len() != 2 || arguments[0] != "a" || indexed(&arguments[1]) {
        return None;
    }
    let address = memory(&arguments[1])?;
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

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    let live = combine_liveness(lines, slots, options);
    let mut output = Vec::with_capacity(lines.len());
    let mut at = 0;
    while at < lines.len() {
        if let Some((end, replacement)) = fusion(lines, at, slots, &live) {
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
