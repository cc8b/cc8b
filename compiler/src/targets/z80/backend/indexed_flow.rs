//! Share IX captures only after all block-local selections are complete.
//!
//! The fact is equality with the *current* contents of a private word. Two
//! paths may have put different pointers there and still agree on equality.
//! Removing a capture does not move a read, change flags, or create a new
//! live range in any of the ordinary register pairs.

use super::*;
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Capture {
    Unknown,
    Word(usize),
}

fn capture(line: &Line, slots: &Slots<'_>) -> Option<usize> {
    let access = slot_access(line, slots)?;
    (!access.write && access.register == "ix" && !slots.pinned(access.at, 2)).then_some(access.at)
}

fn transfer(input: Capture, line: &Line, slots: &Slots<'_>, options: &MachineOptions) -> Capture {
    use Capture::*;
    if let Some(access) = slot_access(line, slots) {
        if !access.write && access.register == "ix" && !slots.pinned(access.at, 2) {
            return Word(access.at);
        }
        if let Word(base) = input {
            if access.write && access.at < base + 2 && base < access.at + access.width {
                return Unknown;
            }
        }
        return input;
    }
    let Line::Op(op, args) = line else {
        return match line {
            Line::Other(text) if !text.trim().is_empty() => Unknown,
            _ => input,
        };
    };
    // Only compiler-selected indexed field writes have the frame isolation
    // proof in raw-assembly trials. Treat indirect and numeric writes through
    // ordinary pairs as barriers, while preserving IX across reads and proven
    // IX-preserving calls.
    if args.iter().any(|arg| indexed(arg)) {
        return if indexed_bytes(op, args).is_some() && args[0] != "ix" {
            input
        } else {
            Unknown
        };
    }
    match (op.as_str(), args.as_slice()) {
        ("call", _) => {
            if args
                .last()
                .and_then(|target| options.call_preserved.get(target.as_str()))
                .is_some_and(|preserved| preserved.contains("ix"))
            {
                input
            } else {
                Unknown
            }
        }
        ("ld", [dst, _]) if memory(dst).is_some() => {
            let address = memory(dst).unwrap();
            if pair_id(address).is_none()
                && address.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            {
                input
            } else {
                Unknown
            }
        }
        ("jp" | "jr" | "ret" | "djnz" | "push" | "pop", _) => input,
        ("add" | "adc" | "sub" | "sbc" | "and" | "or" | "xor" | "cp" | "bit", _)
            if tracked(line) =>
        {
            input
        }
        _ if tracked(line) && args.iter().all(|arg| memory(arg).is_none()) => input,
        ("ld", [dst, _]) if reg8(dst).is_some() || pair_id(dst).is_some() => input,
        _ => Unknown,
    }
}

pub(super) fn share(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    if !slots.retain_private || !complete_dispatches(lines) {
        return None;
    }
    let mut seen = BTreeSet::new();
    if !lines
        .iter()
        .filter_map(|line| capture(line, slots))
        .any(|at| !seen.insert(at))
    {
        return None;
    }
    let edges = successors(lines);
    // None means unreachable. Each node can progress from unreachable to
    // one exact word to unknown, so even a loop needs at most two visits.
    let mut before = vec![None; lines.len()];
    before[0] = Some(Capture::Unknown);
    let mut queue = VecDeque::from([0]);
    while let Some(at) = queue.pop_front() {
        let output = transfer(before[at].unwrap(), &lines[at], slots, options);
        for &to in &edges[at] {
            let merged = match before[to] {
                None => output,
                Some(old) if old == output || old == Capture::Unknown => continue,
                _ => Capture::Unknown,
            };
            before[to] = Some(merged);
            queue.push_back(to);
        }
    }
    let mut result = Vec::with_capacity(lines.len());
    for (input, line) in before.into_iter().zip(lines) {
        if let Some(Capture::Word(at)) = input {
            if capture(line, slots) == Some(at) {
                continue;
            }
        }
        result.push(line.clone());
    }
    (result.len() < lines.len()).then_some(result)
}
