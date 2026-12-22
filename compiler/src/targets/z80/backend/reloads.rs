//! Available loads across branches in functions without volatile accesses.
//!
//! A fact holds only while both the destination register and the effective
//! address are unchanged. Any possible write kills all memory facts. In
//! particular, indirect operands are never considered disjoint by spelling.
//! Calls and unmodelled instructions kill the entire state.
use super::*;
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Available<'a> {
    register: &'a str,
    source: &'a str,
    dependencies: u8,
}

fn fact<'a>(line: &'a Line, slots: &Slots<'_>) -> Option<Available<'a>> {
    let Line::Op(op, args) = line else {
        return None;
    };
    if op != "ld" || args.len() != 2 {
        return None;
    }
    let (register, source) = if memory(&args[0]).is_some() {
        (&args[1], &args[0])
    } else {
        (&args[0], &args[1])
    };
    let address = memory(source)?;
    let pointer = match address {
        "hl" | "bc" | "de" => register_mask(address),
        _ if indexed_address(source).is_some() => register_mask("ix"),
        _ if slots.global_access(line) || slot_access(line, slots).is_some() => 0,
        _ => return None,
    };
    let data = register_mask(register);
    if data == 0 || data & pointer != 0 {
        return None;
    }
    Some(Available {
        register,
        source,
        dependencies: data | pointer,
    })
}

fn transfer<'a>(
    state: &mut Vec<Available<'a>>,
    line: &'a Line,
    slots: &Slots<'_>,
    options: &MachineOptions,
) {
    let Line::Op(op, args) = line else {
        if matches!(line,Line::Other(s) if !s.trim().is_empty()) {
            state.clear();
        }
        return;
    };
    match op.as_str() {
        "ld" if args.len() == 2 && !args.iter().any(|s| matches!(s.as_str(), "i" | "r")) => {
            if let Some(dst_mem) = memory(&args[0]) {
                if slots.retain_private {
                    if let Some(written_slot) = slot_access(line, slots) {
                        if !slots.pinned(written_slot.at, written_slot.width) {
                            state.retain(|f| {
                                let Some(src_addr) = memory(f.source) else {
                                    return false;
                                };
                                if src_addr.starts_with("__eb_obj_") {
                                    return f.dependencies & register_mask("hl") == 0
                                        && f.dependencies & register_mask("de") == 0
                                        && f.dependencies & register_mask("bc") == 0
                                        && f.dependencies & register_mask("ix") == 0;
                                }
                                let width = if reg8(f.register).is_some() { 1 } else { 2 };
                                slots.address(src_addr, width).is_some_and(|at| {
                                    !slots.pinned(at, width)
                                        && (at + width <= written_slot.at
                                            || written_slot.at + written_slot.width <= at)
                                })
                            });
                        } else {
                            state.clear();
                        }
                    } else if slots.global_access(line) {
                        let written_obj = KnownWord::parse(dst_mem);
                        state.retain(|f| {
                            let Some(src_addr) = memory(f.source) else {
                                return false;
                            };
                            let width = if reg8(f.register).is_some() { 1 } else { 2 };
                            if let Some(at) = slots.address(src_addr, width) {
                                return !slots.pinned(at, width);
                            }
                            if let (
                                Some(KnownWord::Address(w_name, w_off)),
                                Some(KnownWord::Address(r_name, r_off)),
                            ) = (&written_obj, KnownWord::parse(src_addr))
                            {
                                let w_width = if reg8(&args[1]).is_some() { 1u16 } else { 2u16 };
                                let r_width = width as u16;
                                return w_name != &r_name
                                    || r_off.saturating_add(r_width) <= *w_off
                                    || w_off.saturating_add(w_width) <= r_off;
                            }
                            false
                        });
                    } else {
                        state.clear();
                    }
                } else {
                    state.clear();
                }
            }
        }
        "jp" | "jr" | "djnz" | "ret" | "cp" | "bit" | "nop" | "push" | "pop" => {}
        "ex" if args == &["de", "hl"] => {}
        "inc" | "dec" | "rl" | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl" | "res" | "set"
            if args.iter().all(|a| memory(a).is_none()) => {}
        "add" | "adc" | "sbc" | "sub" | "or" | "xor" | "and" | "neg" | "rlca" | "rrca" | "rla"
        | "rra" | "daa" | "cpl" | "scf" | "ccf" => {}
        _ => {
            state.clear();
            return;
        }
    }
    let (_, written, _) = register_effects(line, slots, options, &BTreeSet::new());
    state.retain(|f| f.dependencies & written == 0);
    if let Some(loaded) = fact(line, slots) {
        state.push(loaded);
    }
}

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    if lines.is_empty() {
        return vec![];
    }
    let edges = successors(lines);
    let mut before = vec![None; lines.len()];
    before[0] = Some(Vec::new());
    let mut queue = VecDeque::from([0]);
    while let Some(i) = queue.pop_front() {
        let mut state = before[i].clone().unwrap();
        transfer(&mut state, &lines[i], slots, options);
        for &next in &edges[i] {
            if let Some(old) = &mut before[next] {
                let n = old.len();
                old.retain(|v| state.contains(v));
                if old.len() == n {
                    continue;
                }
            } else {
                before[next] = Some(state.clone());
            }
            queue.push_back(next);
        }
    }
    let mut result = Vec::with_capacity(lines.len());
    for (line, input) in lines.iter().zip(before) {
        if let (Some(input), Some(loaded)) = (input, fact(line, slots)) {
            if matches!(line,Line::Op(_,args) if args[0]==loaded.register) {
                if input.contains(&loaded) {
                    continue;
                }
                if reg8(loaded.register).is_some() && bytes(line).is_some_and(|n| n > 1) {
                    if let Some(prev) = input
                        .iter()
                        .find(|f| f.source == loaded.source && reg8(f.register).is_some())
                    {
                        result.push(Line::Op(
                            "ld".into(),
                            vec![loaded.register.into(), prev.register.into()],
                        ));
                        continue;
                    }
                }
            }
        }
        result.push(line.clone());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reads(body: &str) -> usize {
        let lines: Vec<_> = body.lines().map(Line::parse).collect();
        let values = BTreeMap::new();
        let slots = Slots::new(&values, &BTreeSet::new(), &lines);
        apply(&lines, &slots, &MachineOptions::default())
            .iter()
            .filter(|l| matches!(l,Line::Op(op,args) if op=="ld" && args==&["a","(hl)"]))
            .count()
    }

    #[test]
    fn reuse_requires_every_path_to_preserve_address_and_contents() {
        for (between, count) in [
            ("inc b", 1),
            ("ld h,c", 2),
            ("ld (de),a", 2),
            ("call other", 2),
            ("ld a,7", 2),
            ("inc (hl)", 2),
        ] {
            assert_eq!(
                reads(&format!(
                    "ld a,(hl)\nor a\njr z,next\n{between}\nnext:\nld a,(hl)\nret"
                )),
                count,
                "{between}"
            );
        }
    }
}
