//! Allocate otherwise spilled private bytes to unused hardware registers.
//!
//! Physical byte cells, rather than symbolic temporary names, are the allocation
//! units. A candidate must have only direct byte accesses, no address escape,
//! and a definition on every path to its first read. Its complete CFG live range
//! must not overlap an existing use or clobber of the chosen register. This
//! permits branch joins and loops without assuming a value survives a call.
//! All replacements are flag-neutral LD instructions; observable memory is
//! never a candidate. More complex word/partial-register allocation stays with
//! the established emitter until it has an independent interference proof.
use super::*;

#[derive(Clone, Copy)]
struct Access {
    cell: usize,
    write: bool,
    register: usize,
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
            let register = &args[register_index];
            let width = if reg8(register).is_some() {
                1
            } else if pair(register).is_some() || register == "ix" {
                2
            } else {
                continue;
            };
            if let Some(cell) = slots.address(address, width) {
                if width == 1 {
                    result[at] = Some(Access {
                        cell,
                        write: memory_index == 0,
                        register: reg8(register).unwrap(),
                    });
                } else {
                    blocked.extend(cell..cell + width);
                }
            }
        }
    }
    for access in &mut result {
        if access.is_some_and(|a| blocked.contains(&a.cell)) {
            *access = None;
        }
    }
    result
}

fn promote_one(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Option<Vec<Line>> {
    let accesses = accesses(lines, slots);
    let definitions: Vec<_> = accesses
        .iter()
        .map(|access| access.map(|a| (a.cell, a.write)))
        .collect();
    let cells: BTreeSet<_> = accesses.iter().flatten().map(|a| a.cell).collect();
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
    let mut best: Option<(usize, usize, BTreeSet<usize>)> = None;
    for cell in cells {
        let groups = if options.spill_webs {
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
                    let before = match accesses[at].filter(|access| access.cell == cell) {
                        Some(access) if access.write => false,
                        Some(_) if group.contains(&at) => true,
                        None => after,
                        _ => after,
                    };
                    changed |= live[at] != before;
                    live[at] = before;
                }
                if !changed {
                    break;
                }
            }
            // A value supplied through external RAM has no defining register move.
            if live.first().copied().unwrap_or(false)
                || live
                    .iter()
                    .zip(&barriers)
                    .any(|(used, blocked)| *used && *blocked)
            {
                continue;
            }
            let mut available = REGISTERS & !register_mask("a");
            let mut count = 0;
            for at in 0..lines.len() {
                let after = edges[at].iter().any(|&to| live[to]);
                let (read, write, _) = effects[at];
                let register_before = read | (register_after[at].registers & !write);
                if live[at] {
                    available &= !(register_before | write);
                }
                if after {
                    available &= !(register_after[at].registers | write);
                }
                if group.contains(&at) && accesses[at].is_some_and(|access| access.write) {
                    // Even a dead memory store would become a register write.
                    // It must not clobber an unrelated live hardware value.
                    available &= !register_after[at].registers;
                }
                count += usize::from(group.contains(&at));
            }
            for register in 1..7 {
                if available & (1 << register) == 0 {
                    continue;
                }
                let self_moves = accesses
                    .iter()
                    .enumerate()
                    .filter(|(at, a)| {
                        group.contains(at) && a.is_some_and(|a| a.register == register)
                    })
                    .count();
                let saving = count * 2 + self_moves;
                if best.as_ref().is_none_or(|(old, _, _)| saving > *old) {
                    best = Some((saving, register, group.clone()));
                }
            }
        }
    }
    let (_, register, group) = best?;
    Some(
        lines
            .iter()
            .zip(accesses)
            .enumerate()
            .filter_map(|(at, (line, access))| {
                let Some(access) = access.filter(|_| group.contains(&at)) else {
                    return Some(line.clone());
                };
                if access.register == register {
                    return None;
                }
                let (dst, src) = if access.write {
                    (register, access.register)
                } else {
                    (access.register, register)
                };
                Some(Line::Op(
                    "ld".into(),
                    vec![reg_name(dst).into(), reg_name(src).into()],
                ))
            })
            .collect(),
    )
}

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    // A nonescaping private frame can also qualify one lifetime at a time.
    // Any unproven memory access inside it blocks that allocation.
    if !slots.retain_private && !(options.private_frame && options.address_retention) {
        return lines.to_vec();
    }
    let mut result = lines.to_vec();
    // Each successful iteration removes at least one definition/use group.
    // Recompute hardware liveness after every allocation.
    for _ in 0..lines.len() {
        let Some(next) = promote_one(&result, slots, options) else {
            break;
        };
        result = next;
    }
    result
}
