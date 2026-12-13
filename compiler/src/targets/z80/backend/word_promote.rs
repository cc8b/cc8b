//! Keep complete, private word snapshots in a spare BC/DE/HL pair.
//!
//! A physical two-byte cell is atomic here: byte accesses, shifted overlapping
//! words, IX accesses and escaped addresses exclude it. No arithmetic, flag or
//! user-memory operation changes. Each replacement is either two flag-neutral
//! byte copies between disjoint pairs or an omitted copy of a pair to itself.
//! Existing register/ABI liveness protects both halves throughout the memory
//! value's complete CFG lifetime, including joins, backedges and calls.
use super::*;

#[derive(Clone, Copy)]
struct Access {
    cell: usize,
    write: bool,
    register: &'static str,
}

fn accesses(lines: &[Line], slots: &Slots<'_>) -> Vec<Option<Access>> {
    let mut blocked = slots.pinned.clone();
    let mut result = vec![None; lines.len()];
    for (at, line) in lines.iter().enumerate() {
        let Line::Op(op, args) = line else { continue };
        if op != "ld" || args.len() != 2 {
            continue;
        }
        for (memory_index, register_index) in [(0, 1), (1, 0)] {
            let Some(address) = memory(&args[memory_index]) else {
                continue;
            };
            let register = args[register_index].as_str();
            let width = if reg8(register).is_some() {
                1
            } else if pair(register).is_some() || register == "ix" {
                2
            } else {
                continue;
            };
            let Some(cell) = slots.address(address, width) else {
                continue;
            };
            let register = match register {
                "bc" => "bc",
                "de" => "de",
                "hl" => "hl",
                _ => {
                    blocked.extend(cell..cell + width);
                    continue;
                }
            };
            result[at] = Some(Access {
                cell,
                write: memory_index == 0,
                register,
            });
        }
    }
    let cells: BTreeSet<_> = result.iter().flatten().map(|a| a.cell).collect();
    for &cell in &cells {
        if cells.contains(&(cell + 1)) {
            blocked.extend(cell..cell + 3);
        }
    }
    for access in &mut result {
        if access.is_some_and(|a| blocked.contains(&a.cell) || blocked.contains(&(a.cell + 1))) {
            *access = None;
        }
    }
    result
}

fn promote_one(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
    split: bool,
) -> Option<Vec<Line>> {
    let accesses = accesses(lines, slots);
    let cells: BTreeSet<_> = accesses.iter().flatten().map(|a| a.cell).collect();
    let definitions: Vec<_> = accesses
        .iter()
        .map(|a| a.map(|a| (a.cell, a.write)))
        .collect();
    let edges = successors(lines);
    let labels = lines
        .iter()
        .filter_map(|line| match line {
            Line::Label(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let effects: Vec<_> = lines
        .iter()
        .map(|line| register_effects(line, slots, options, &labels))
        .collect();
    let register_after = combine_liveness(lines, slots, options);
    let barriers: Vec<_> = lines.iter().map(|line| slots.web_barrier(line)).collect();
    let mut best: Option<(usize, BTreeSet<usize>, &'static str)> = None;
    for cell in cells {
        let groups = if split {
            webs::components(&definitions, cell, &edges)
        } else {
            vec![accesses
                .iter()
                .enumerate()
                .filter_map(|(at, access)| access.is_some_and(|a| a.cell == cell).then_some(at))
                .collect()]
        };
        for group in groups {
            let mut live = vec![false; lines.len()];
            loop {
                let mut changed = false;
                for at in (0..lines.len()).rev() {
                    let after = edges[at].iter().any(|&to| live[to]);
                    let before = match accesses[at].filter(|a| a.cell == cell) {
                        Some(access) if access.write => false,
                        Some(_) if group.contains(&at) => true,
                        _ => after,
                    };
                    changed |= live[at] != before;
                    live[at] = before;
                }
                if !changed {
                    break;
                }
            }
            if live.first().copied().unwrap_or(false)
                || live
                    .iter()
                    .zip(&barriers)
                    .any(|(used, blocked)| *used && *blocked)
            {
                continue;
            }
            let mut available = NORMAL_REGISTERS & !register_mask("a");
            for at in 0..lines.len() {
                let after = edges[at].iter().any(|&to| live[to]);
                let (read, write, _) = effects[at];
                let register_before = read | (register_after[at].registers & !write);
                if live[at] {
                    // A final reload into the chosen pair disappears. Its
                    // destination cannot conflict with itself, but earlier
                    // hardware uses and all other clobbers still interfere.
                    let reload = group.contains(&at) && accesses[at].is_some_and(|a| !a.write);
                    available &= !register_before;
                    if !reload {
                        available &= !write;
                    }
                }
                if after {
                    available &= !(register_after[at].registers | write);
                }
                if group.contains(&at) && accesses[at].is_some_and(|a| a.write) {
                    available &= !register_after[at].registers;
                }
            }
            for register in ["bc", "de", "hl"] {
                let mask = register_mask(register);
                if available & mask != mask {
                    continue;
                }
                let mut saving = 0;
                let mut reads = 0;
                for &at in &group {
                    let access = accesses[at].unwrap();
                    let old = if access.register == "hl" { 3 } else { 4 };
                    let new = if access.register == register { 0 } else { 2 };
                    saving += old - new;
                    reads += usize::from(!access.write);
                }
                if reads != 0 && best.as_ref().is_none_or(|(old, _, _)| saving > *old) {
                    best = Some((saving, group.clone(), register));
                }
            }
        }
    }
    let (_, group, register) = best?;
    let mut result = Vec::with_capacity(lines.len());
    for (at, (line, access)) in lines.iter().zip(accesses).enumerate() {
        let Some(access) = access.filter(|_| group.contains(&at)) else {
            result.push(line.clone());
            continue;
        };
        if access.register == register {
            continue;
        }
        let (dst, src) = if access.write {
            (register, access.register)
        } else {
            (access.register, register)
        };
        for (dst, src) in pair(dst).unwrap().into_iter().zip(pair(src).unwrap()) {
            result.push(Line::Op(
                "ld".into(),
                vec![reg_name(dst).into(), reg_name(src).into()],
            ));
        }
    }
    Some(result)
}

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    if !slots.retain_private && !(options.private_frame && options.address_retention) {
        return lines.to_vec();
    }
    let mut result = lines.to_vec();
    for split in [false, true] {
        if split && !options.spill_webs {
            break;
        }
        for _ in 0..lines.len() {
            let Some(next) = promote_one(&result, slots, options, split) else {
                break;
            };
            result = next;
        }
    }
    result
}
