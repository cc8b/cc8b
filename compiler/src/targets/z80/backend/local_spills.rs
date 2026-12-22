//! Cache short private spill lifetimes even inside a non-isolated frame.
//!
//! Keep the defining stores until the normal CFG dead-store pass proves them
//! unnecessary. A known load can draw its bytes from different definitions,
//! for example a word assembled by two byte stores. Registers need only be
//! free between a store and that reload, never across an aliasing operation.
use super::*;

#[derive(Clone, Copy)]
struct Definition {
    at: usize,
    source: usize,
    source_mask: u8,
}

fn copy(dst: usize, src: usize) -> Line {
    Line::Op(
        "ld".into(),
        vec![reg_name(dst).into(), reg_name(src).into()],
    )
}

fn registers(name: &str) -> Option<Vec<usize>> {
    reg8(name)
        .map(|id| vec![id])
        .or_else(|| pair(name).map(Vec::from))
}

/// No branches, opaque effects, or indirect memory accesses may separate
/// a captured store and a reload. A direct load from user memory stays in
/// place. Only tracked private stores and accesses proven to stay within
/// a separate global object can cross the window.
pub(super) fn transparent(line: &Line) -> bool {
    let Line::Op(op, args) = line else {
        return matches!(line, Line::Other(_));
    };
    if bytes(line).is_none() {
        return false;
    }
    if op == "ld" {
        return memory(&args[0]).is_none()
            && !indexed(&args[1])
            && memory(&args[1]).is_none_or(|address| pair(address).is_none());
    }
    !args.iter().any(|arg| memory(arg).is_some())
        && matches!(
            op.as_str(),
            "inc"
                | "dec"
                | "add"
                | "adc"
                | "sub"
                | "sbc"
                | "and"
                | "or"
                | "xor"
                | "cp"
                | "neg"
                | "rl"
                | "rr"
                | "rlc"
                | "rrc"
                | "sla"
                | "sra"
                | "srl"
                | "rla"
                | "rra"
                | "rlca"
                | "rrca"
                | "daa"
                | "cpl"
                | "scf"
                | "ccf"
                | "bit"
                | "set"
                | "res"
                | "nop"
        )
}

/// An isolated spill can survive a field read and an outgoing argument
/// store. The read stays in place and its register effects still count.
/// Slots pins each byte of a numeric access overlapping the frame. No
/// pinned byte can enter the definition map, even if a word straddles the
/// boundary. Unrelated pinned cells need not prevent forwarding.
fn preserves_unpinned_spills(line: &Line, full_webs: bool) -> bool {
    let Line::Op(op, args) = line else {
        return false;
    };
    if !full_webs {
        let [dst, src] = args.as_slice() else {
            return false;
        };
        if op != "ld" {
            return false;
        }
        if reg8(dst).is_some() {
            return matches!(src.as_str(), "(hl)" | "(bc)" | "(de)")
                || indexed_address(src).is_some();
        }
        return memory(dst).and_then(number).is_some() && (src == "a" || pair(src).is_some());
    }
    if bytes(line).is_none() || args.iter().any(|s| matches!(s.as_str(), "sp" | "(sp)")) {
        return false;
    }
    match (op.as_str(), args.as_slice()) {
        ("push" | "pop", [_]) => true,
        ("ld", [dst, src]) => {
            if reg8(dst).is_some() || pair(dst).is_some() {
                return matches!(src.as_str(), "(hl)" | "(bc)" | "(de)")
                    || indexed_address(src).is_some()
                    || memory(src).and_then(number).is_some();
            }
            if let Some(addr) = memory(dst) {
                return (matches!(addr, "hl" | "bc" | "de")
                    || indexed_address(dst).is_some()
                    || number(addr).is_some())
                    && (reg8(src).is_some()
                        || pair(src).is_some()
                        || number(src).is_some_and(|n| n <= 255));
            }
            false
        }
        (
            "inc" | "dec" | "add" | "adc" | "sub" | "sbc" | "and" | "or" | "xor" | "cp" | "rl"
            | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl" | "bit" | "set" | "res" | "ex",
            _,
        ) => args.iter().all(|arg| {
            memory(arg).is_none_or(|addr| addr == "hl" || indexed_address(arg).is_some())
        }),
        _ => false,
    }
}

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    let isolated = options.address_retention && options.isolated_frame;
    let stack_only = |line: &Line| {
        options.spill_webs
            && matches!(line, Line::Op(op, args)
                if matches!(op.as_str(), "push" | "pop") && args.len() == 1 && bytes(line).is_some())
    };
    let mut known = BTreeMap::<usize, Definition>::new();
    let mut reserved = vec![0u8; lines.len()];
    let mut changes = BTreeMap::<usize, Vec<Line>>::new();
    let mut live = None;
    let mut writes = vec![0u8; lines.len()];
    let labels = BTreeSet::new();
    for (at, line) in lines.iter().enumerate() {
        writes[at] = register_effects(line, slots, options, &labels).1;
        let Some(access) =
            slot_access(line, slots).filter(|a| a.register != "ix" && !slots.pinned(a.at, a.width))
        else {
            if !(transparent(line)
                || stack_only(line)
                || slots.global_access(line)
                || isolated && preserves_unpinned_spills(line, options.spill_webs))
            {
                known.clear();
            }
            continue;
        };
        let cell = access.at;
        let register = access.register;
        let regs = registers(register).unwrap();
        if access.write {
            for (i, source) in regs.into_iter().enumerate() {
                known.insert(
                    cell + i,
                    Definition {
                        at,
                        source,
                        source_mask: register_mask(register),
                    },
                );
            }
            continue;
        }
        let mut chosen = Vec::new();
        let mut used = 0;
        for (i, &dst) in regs.iter().enumerate() {
            let Some(&def) = known.get(&(cell + i)) else {
                break;
            };
            let live = live.get_or_insert_with(|| combine_liveness(lines, slots, options));
            // Keep scratch distinct from the other half of a simultaneous
            // load or store. This removes the need for parallel-copy swaps.
            let mut blocked = used | (register_mask(register) & !(1 << dst)) | reserved[def.at];
            for j in def.at + 1..at {
                blocked |= writes[j] | reserved[j];
            }
            let scratch = if blocked & (1 << def.source) == 0 {
                def.source
            } else {
                blocked |= live[def.at].registers | def.source_mask;
                let Some(reg) = [dst, 2, 1, 4, 3, 6, 5, 0]
                    .into_iter()
                    .find(|r| blocked & (1 << r) == 0)
                else {
                    break;
                };
                reg
            };
            used |= 1 << scratch;
            chosen.push((def, scratch, dst));
        }
        if chosen.len() != regs.len() {
            continue;
        }
        let mut replacement = vec![];
        for (def, scratch, dst) in chosen {
            for mask in &mut reserved[def.at..at] {
                *mask |= 1 << scratch;
            }
            if scratch != def.source {
                changes
                    .entry(def.at)
                    .or_insert_with(|| vec![lines[def.at].clone()])
                    .push(copy(scratch, def.source));
            }
            if scratch != dst {
                replacement.push(copy(dst, scratch));
            }
        }
        changes.insert(at, replacement);
    }
    if changes.is_empty() {
        return lines.to_vec();
    }
    let mut output = Vec::with_capacity(lines.len());
    for (at, line) in lines.iter().enumerate() {
        if let Some(replacement) = changes.remove(&at) {
            output.extend(replacement);
        } else {
            output.push(line.clone());
        }
    }
    output
}

/// Cheaper reloads often leave copies in the accumulator and scratch
/// registers. Feed the oldest still-valid copy to a register move or ALU
/// operation and let standard dead-definition elimination delete the rest.
pub(super) fn fold_copies(lines: &mut [Line], slots: &Slots<'_>, options: &MachineOptions) {
    let labels = BTreeSet::new();
    let mut value = [0usize; 7];
    let mut age = [0usize; 7];
    for (at, line) in lines.iter_mut().enumerate() {
        if !transparent(line) {
            value = [0; 7];
            continue;
        }
        let (_, writes, _) = register_effects(line, slots, options, &labels);
        let Line::Op(op, args) = line else { continue };
        let byte_ld = op == "ld" && reg8(&args[0]).is_some();
        if byte_ld
            || (matches!(
                op.as_str(),
                "add" | "adc" | "sub" | "sbc" | "and" | "or" | "xor" | "cp"
            ) && args[0] != "hl")
        {
            let src = args.last_mut().unwrap();
            if let Some(r) = reg8(src) {
                if value[r] == 0 {
                    value[r] = at + 1;
                    age[r] = at * 2 + 1;
                }
                let source = (0..7)
                    .filter(|&other| value[other] == value[r])
                    .min_by_key(|&other| age[other])
                    .unwrap();
                *src = reg_name(source).into();
                if byte_ld {
                    let dst = reg8(&args[0]).unwrap();
                    value[dst] = value[r];
                    age[dst] = at * 2 + 2;
                    continue;
                }
            }
        }
        for (r, id) in value.iter_mut().enumerate() {
            if writes & (1 << r) != 0 {
                *id = 0;
            }
        }
    }
}

/// LD rr,(nn) reads exactly the same low and high bytes as LD HL,(nn).
/// Redirect the load itself when no later operation needs the old target.
pub(super) fn direct_pairs(lines: &[Line], live: &[CombineLive]) -> Option<Vec<Line>> {
    let mut changes = vec![];
    let mut from = 0;
    for (at, parts) in lines.windows(3).enumerate() {
        if at < from {
            continue;
        }
        let [Line::Op(load, source), Line::Op(lo, first), Line::Op(hi, second)] = parts else {
            continue;
        };
        if load != "ld"
            || lo != "ld"
            || hi != "ld"
            || source.len() != 2
            || first.len() != 2
            || second.len() != 2
        {
            continue;
        }
        let Some([l, h]) = pair(&source[0]) else {
            continue;
        };
        if first[1] != reg_name(l)
            || second[1] != reg_name(h)
            || live[at + 2].registers & register_mask(&source[0]) != 0
        {
            continue;
        }
        let dst = match (first[0].as_str(), second[0].as_str()) {
            ("c", "b") => "bc",
            ("e", "d") => "de",
            ("l", "h") => "hl",
            _ => continue,
        };
        if indexed(&source[1]) || memory(&source[1]).is_some_and(|s| pair(s).is_some()) {
            continue;
        }
        changes.extend_from_slice(&lines[from..at]);
        changes.push(Line::Op("ld".into(), vec![dst.into(), source[1].clone()]));
        from = at + 3;
    }
    if from == 0 {
        return None;
    }
    changes.extend_from_slice(&lines[from..]);
    Some(changes)
}
