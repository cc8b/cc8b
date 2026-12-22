//! Original Z80 T-states without wait states. Size alone cannot predict
//! execution time. Stop at control flow, calls and variable block repeats.
//! Unsupported instructions must not silently contribute zero T-states.
use super::{bytes, indexed, memory, pair, reg8, Line};
use std::collections::HashMap;

/// Estimate how many round trips a new call adds. Both C functions and
/// extracted helpers can be shared by many sites without a local backedge.
/// Count direct transfers once, without recursively expanding the call
/// graph. A local backedge estimates one extra iteration.
pub(in super::super) fn call_weights(lines: &[&str]) -> Vec<usize> {
    let mut labels = HashMap::new();
    let mut incoming = HashMap::new();
    let mut ends = vec![0; lines.len()];
    for (at, line) in lines.iter().enumerate() {
        if let Some(label) = line.strip_suffix(':') {
            if label.starts_with("__eb_fn_") || label.starts_with("__eb_z80_") {
                labels.clear();
            } else if label.starts_with("__eb_label_") {
                labels.insert(label, at);
            }
        } else if let Some((op @ ("call" | "jr" | "jp" | "djnz"), args)) =
            line.trim().split_once(' ')
        {
            let target = args.rsplit(',').next().unwrap().trim();
            if target.starts_with("__eb_fn_") || target.starts_with("__eb_z80_outline_") {
                *incoming.entry(target).or_insert(0) += 1;
            } else if let Some(&start) = labels.get(target).filter(|_| op != "call") {
                ends[start] = at;
            }
        }
    }
    // A single prefix maximum covers overlapping and nested intervals.
    let mut end = 0;
    let mut weight = 1;
    ends.into_iter()
        .enumerate()
        .map(|(at, last)| {
            if let Some(label) = lines[at].strip_suffix(':') {
                if label.starts_with("__eb_fn_") || label.starts_with("__eb_z80_") {
                    weight = incoming.get(label).copied().unwrap_or(1);
                }
            }
            end = end.max(last);
            weight * (1 + usize::from(at < end))
        })
        .collect()
}

pub(super) fn fixed(line: &Line) -> Option<u32> {
    let Line::Op(op, args) = line else {
        return None;
    };
    let a = args.first().map(String::as_str).unwrap_or("");
    let b = args.get(1).map(String::as_str).unwrap_or("");
    if args.iter().any(|s| indexed(s)) {
        return Some(match op.as_str() {
            "pop" if a == "ix" => 14,
            "ld" if a == "ix" => {
                if memory(b).is_some() {
                    20
                } else {
                    14
                }
            }
            "inc" | "dec" => 23,
            "ld" | "add" | "adc" | "sub" | "sbc" | "cp" | "and" | "or" | "xor" => 19,
            _ => return None,
        });
    }
    Some(match op.as_str() {
        "ld" if a == "sp" && b == "hl" => 6,
        "ld" if a == "(hl)" => {
            if reg8(b).is_some() {
                7
            } else {
                10
            }
        }
        "ld" if matches!(a, "(de)" | "(bc)") || matches!(b, "(hl)" | "(de)" | "(bc)") => 7,
        "ld" if memory(a).is_some() || memory(b).is_some() => {
            match if memory(a).is_some() { b } else { a } {
                "a" => 13,
                "hl" => 16,
                "bc" | "de" | "sp" => 20,
                _ => return None,
            }
        }
        "ld" if pair(a).is_some() || a == "sp" => 10,
        "ld" if reg8(a).is_some() => {
            if reg8(b).is_some() {
                4
            } else {
                7
            }
        }
        "inc" | "dec" if a == "(hl)" => 11,
        "inc" | "dec" if pair(a).is_some() || a == "sp" => 6,
        "inc" | "dec" => 4,
        "add" if a == "hl" => 11,
        "adc" | "sbc" if a == "hl" => 15,
        "add" | "adc" | "sbc" | "sub" | "and" | "or" | "xor" | "cp" => {
            if reg8(args.last()?).is_some() {
                4
            } else {
                7
            }
        }
        "bit" if b == "(hl)" => 12,
        "rl" | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl" | "bit" | "set" | "res" => {
            if args.last()? == "(hl)" {
                15
            } else {
                8
            }
        }
        "neg" => 8,
        "ldi" | "ldd" => 16,
        "push" => 11,
        "pop" => 10,
        "ex" if a == "(sp)" => 19,
        "ex" | "nop" | "di" | "ei" | "daa" | "cpl" | "scf" | "ccf" | "rlca" | "rrca" | "rla"
        | "rra" => 4,
        "ret" if args.is_empty() => 10,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FunctionCost {
    pub bytes: usize,
    /// Static instructions in the listing. Table words are data.
    pub instructions: usize,
    /// Exact timing including RET only for a single straight-line path.
    pub t_states: Option<u32>,
}

pub(crate) fn cost<'a>(lines: impl IntoIterator<Item = &'a Line>) -> Option<FunctionCost> {
    let mut total = FunctionCost {
        bytes: 0,
        instructions: 0,
        t_states: Some(0),
    };
    let mut returned = false;
    for line in lines {
        total.bytes += bytes(line)?;
        if matches!(line, Line::Other(_) | Line::Label(_)) {
            continue;
        }
        if matches!(line, Line::Op(op, _) if op == "dw" || op == "db") {
            if !returned {
                total.t_states = None;
            }
            continue;
        }
        total.instructions += 1;
        total.t_states = total
            .t_states
            .filter(|_| !returned)
            .and_then(|t| t.checked_add(fixed(line)?));
        returned = matches!(line, Line::Op(op, args) if op == "ret" && args.is_empty());
    }
    if !returned {
        total.t_states = None;
    }
    Some(total)
}
