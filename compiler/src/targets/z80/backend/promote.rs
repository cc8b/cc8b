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

fn narrow_dead_word_halves(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Vec<Line> {
    let edges = successors(lines);
    let raw: Vec<_> = lines.iter().map(|line| slot_access(line, slots)).collect();
    let Some(slot_live) = slot_liveness(&raw, &edges, slots) else {
        return lines.to_vec();
    };
    let register_after = combine_liveness(lines, slots, options);
    let byte_live = |at: usize, byte: usize| {
        let bit = byte - slots.first;
        slot_live[at][bit / 64] & (1 << (bit % 64)) != 0
    };
    let mut output = Vec::with_capacity(lines.len());
    for (at, line) in lines.iter().enumerate() {
        if let Some(a) = raw[at].filter(|a| a.write && a.width == 2 && !slots.pinned(a.at, 2)) {
            if let Some([lo_reg, hi_reg]) = pair(a.register) {
                let lo = edges[at].iter().any(|&to| byte_live(to, a.at));
                let hi = edges[at].iter().any(|&to| byte_live(to, a.at + 1));
                if lo != hi && register_after[at].registers & register_mask("a") == 0 {
                    if let Line::Op(_, args) = line {
                        if let Some(expr) = memory(&args[0]).and_then(KnownWord::parse) {
                            let (offset, half) = if lo { (0u16, lo_reg) } else { (1u16, hi_reg) };
                            if let Some(addr) = expr.add(KnownWord::Number(offset)) {
                                let text = addr.text();
                                if slots.address(&text, 1) == Some(a.at + usize::from(offset)) {
                                    output.push(Line::Op(
                                        "ld".into(),
                                        vec!["a".into(), reg_name(half).into()],
                                    ));
                                    output.push(Line::Op(
                                        "ld".into(),
                                        vec![format!("({text})"), "a".into()],
                                    ));
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
        }
        output.push(line.clone());
    }
    output
}

fn web_candidates(
    lines: &[Line],
    slots: &Slots<'_>,
    edges: &[Vec<usize>],
) -> Option<(Vec<Option<Access>>, Vec<BTreeSet<usize>>)> {
    let raw: Vec<_> = lines.iter().map(|line| slot_access(line, slots)).collect();
    let slot_live = slot_liveness(&raw, edges, slots)?;
    let byte_live = |at: usize, byte: usize| {
        let bit = byte - slots.first;
        slot_live[at][bit / 64] & (1 << (bit % 64)) != 0
    };
    let mut byte_accesses = vec![None; lines.len()];
    let mut cells = BTreeSet::new();
    for (at, access) in raw.iter().enumerate() {
        let Some(a) = access else { continue };
        if a.width == 1 && !slots.pinned(a.at, 1) {
            if let Some(register) = reg8(a.register) {
                byte_accesses[at] = Some(Access {
                    cell: a.at,
                    write: a.write,
                    register,
                });
                cells.insert(a.at);
            }
        }
    }
    let mut groups = Vec::new();
    for cell in cells {
        let touches = |a: SlotAccess<'_>| a.at <= cell && cell < a.at + a.width;
        let defs: Vec<_> = raw
            .iter()
            .map(|a| {
                let a = (*a).filter(|&a| touches(a))?;
                Some((cell, a.write))
            })
            .collect();
        for group in webs::components(&defs, cell, edges) {
            if !group
                .iter()
                .all(|&i| byte_accesses[i].is_some_and(|a| a.cell == cell))
            {
                continue;
            }
            let mut live = vec![false; lines.len()];
            loop {
                let mut changed = false;
                for at in (0..lines.len()).rev() {
                    let after = edges[at].iter().any(|&to| live[to]);
                    let before = if group.contains(&at) {
                        !byte_accesses[at].unwrap().write
                    } else {
                        after
                    };
                    changed |= live[at] != before;
                    live[at] = before;
                }
                if !changed {
                    break;
                }
            }
            if live.first().copied().unwrap_or(false) {
                continue;
            }
            let isolated = (0..lines.len()).all(|at| {
                if live[at] && !group.contains(&at) && raw[at].is_some_and(touches) {
                    return false;
                }
                if live[at] || group.contains(&at) {
                    for &to in &edges[at] {
                        if !live[to] && byte_live(to, cell) {
                            return false;
                        }
                    }
                }
                true
            });
            if isolated {
                groups.push(group);
            }
        }
    }
    Some((byte_accesses, groups))
}

fn promote_one(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Option<Vec<Line>> {
    let edges = successors(lines);
    let (accesses, candidate_groups) = if options.spill_webs {
        web_candidates(lines, slots, &edges)?
    } else {
        let accesses = accesses(lines, slots);
        let cells: BTreeSet<_> = accesses.iter().flatten().map(|a| a.cell).collect();
        let groups = cells
            .into_iter()
            .map(|cell| {
                accesses
                    .iter()
                    .enumerate()
                    .filter_map(|(at, access)| access.is_some_and(|a| a.cell == cell).then_some(at))
                    .collect()
            })
            .collect();
        (accesses, groups)
    };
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
    for group in candidate_groups {
        let Some(&first_at) = group.first() else {
            continue;
        };
        let cell = accesses[first_at]?.cell;
        let mut live = vec![false; lines.len()];
        loop {
            let mut changed = false;
            for at in (0..lines.len()).rev() {
                let after = edges[at].iter().any(|&to| live[to]);
                let before = match accesses[at].filter(|access| access.cell == cell) {
                    Some(access) if group.contains(&at) => !access.write,
                    Some(access) if !options.spill_webs && access.write => false,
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
    let mut result = if options.spill_webs {
        narrow_dead_word_halves(lines, slots, options)
    } else {
        lines.to_vec()
    };
    // Each successful iteration removes at least one definition/use group.
    // Recompute hardware liveness after every allocation.
    for _ in 0..result.len() {
        let Some(next) = promote_one(&result, slots, options) else {
            break;
        };
        result = next;
    }
    result
}
