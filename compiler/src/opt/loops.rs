//! Natural-loop analysis and conservative loop-invariant code motion.
//!
//! Hoisting can execute an instruction on a zero-iteration path. Only total,
//! effect-free operations move; a local read additionally needs a dominating
//! initialization. In particular, a loop's guard or contract is never used to
//! justify speculative signed arithmetic, a memory access, or a refinement.
use crate::cfg::{BlockId, Body, Inst, Terminator};
use crate::ir::{BinOp, InstKind, Type, UnaryOp};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub(super) struct NaturalLoop {
    pub header: BlockId,
    pub blocks: BTreeSet<BlockId>,
    pub latches: BTreeSet<BlockId>,
    pub preheader: Option<BlockId>,
}

#[derive(Clone, Debug)]
pub(super) struct LoopAnalysis {
    /// Empty for unreachable blocks; otherwise includes the block itself.
    pub dominators: Vec<BTreeSet<BlockId>>,
    pub predecessors: Vec<BTreeSet<BlockId>>,
    /// Smaller inner loops precede outer loops; header ID breaks size ties.
    pub loops: Vec<NaturalLoop>,
}

/// Analyze a verified CFG. A natural loop comprises a dominance backedge's
/// header and all reverse predecessors of its latches, stopping at the header.
/// Multiple latches share one loop. Irreducible cycles without a dominating
/// header are deliberately left to a future CFG restructuring pass.
pub(super) fn analyze(body: &Body) -> LoopAnalysis {
    let count = body.blocks.len();
    let reachable = body.reachable();
    let live: BTreeSet<_> = reachable
        .iter()
        .enumerate()
        .filter_map(|(block, &yes)| yes.then_some(block))
        .collect();
    let mut predecessors = vec![BTreeSet::new(); count];
    for &block in &live {
        for successor in body.blocks[block].terminator.successors() {
            if successor < count && reachable[successor] {
                predecessors[successor].insert(block);
            }
        }
    }
    let mut dominators: Vec<_> = reachable
        .iter()
        .map(|&yes| if yes { live.clone() } else { BTreeSet::new() })
        .collect();
    if body.entry < count {
        dominators[body.entry] = BTreeSet::from([body.entry]);
    }
    loop {
        let mut changed = false;
        for &block in &live {
            if block == body.entry {
                continue;
            }
            let mut parents = predecessors[block].iter();
            let Some(&first) = parents.next() else {
                continue;
            };
            let mut next = dominators[first].clone();
            for &parent in parents {
                next = next.intersection(&dominators[parent]).copied().collect();
            }
            next.insert(block);
            if next != dominators[block] {
                dominators[block] = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut backedges: BTreeMap<BlockId, BTreeSet<BlockId>> = BTreeMap::new();
    for &latch in &live {
        for header in body.blocks[latch].terminator.successors() {
            if dominators[latch].contains(&header) {
                backedges.entry(header).or_default().insert(latch);
            }
        }
    }
    let mut loops = Vec::new();
    for (header, latches) in backedges {
        let mut blocks = BTreeSet::from([header]);
        let mut pending: Vec<_> = latches.iter().copied().collect();
        while let Some(block) = pending.pop() {
            if blocks.insert(block) {
                pending.extend(predecessors[block].iter().copied());
            }
        }
        if blocks
            .iter()
            .any(|&block| !dominators[block].contains(&header))
        {
            continue;
        }
        let entries: Vec<_> = predecessors[header].difference(&blocks).copied().collect();
        let preheader = match entries.as_slice() {
            [block] if matches!(body.blocks[*block].terminator, Terminator::Jump(to) if to == header) => {
                Some(*block)
            }
            _ => None,
        };
        loops.push(NaturalLoop {
            header,
            blocks,
            latches,
            preheader,
        });
    }
    loops.sort_by_key(|natural| (natural.blocks.len(), natural.header));
    LoopAnalysis {
        dominators,
        predecessors,
        loops,
    }
}

fn total(inst: &Inst, constants: &[Option<u16>], initialized: &[bool], stored: &[bool]) -> bool {
    match inst {
        Inst::Value(value) => match value.kind {
            InstKind::Param(_) | InstKind::Const(_) | InstKind::Cast(_) => true,
            InstKind::Unary { op, .. } => op == UnaryOp::Not || value.ty != Type::I16,
            InstKind::Binary { op, rhs, .. } => match op {
                BinOp::And | BinOp::Or | BinOp::Xor => true,
                BinOp::Add | BinOp::Sub | BinOp::Mul => value.ty != Type::I16,
                BinOp::Shl | BinOp::Shr => {
                    (op == BinOp::Shr || value.ty != Type::I16)
                        && constants[rhs].is_some_and(|count| count < u16::from(value.ty.bits()))
                }
            },
        },
        Inst::Compare { .. } => true,
        Inst::Load { local, .. } => initialized[*local] && !stored[*local],
        // Refine remains at its source point even though its runtime value is
        // unchanged. Moving it would make a later contract fact dominate code
        // which originally executed before the obligation was established.
        _ => false,
    }
}

/// Hoist total invariants into existing jump-only preheaders. Return the number
/// of instruction moves (a nested invariant may move once per containing loop).
/// No edge, local identity, SSA ID, type or source span changes.
pub(super) fn licm(body: &mut Body) -> usize {
    let analysis = analyze(body);
    let mut moved = 0;
    for natural in &analysis.loops {
        let Some(preheader) = natural.preheader else {
            continue;
        };
        debug_assert!(analysis.predecessors[natural.header].contains(&preheader));
        let mut definitions = vec![None; body.value_types.len()];
        let mut constants = vec![None; body.value_types.len()];
        let mut initialized = vec![false; body.locals.len()];
        let mut stored = vec![false; body.locals.len()];
        for (block_id, block) in body.blocks.iter().enumerate() {
            for inst in &block.instructions {
                if let Some(dest) = inst.dest() {
                    definitions[dest] = Some(block_id);
                }
                if let Inst::Value(value) = inst {
                    if let InstKind::Const(constant) = value.kind {
                        constants[value.dest] = Some(constant & value.ty.mask());
                    }
                }
                if let Inst::Store { local, .. } = inst {
                    if natural.blocks.contains(&block_id) {
                        stored[*local] = true;
                    } else if analysis.dominators[preheader].contains(&block_id) {
                        initialized[*local] = true;
                    }
                }
            }
        }
        let mut hoisted = vec![false; body.value_types.len()];
        let mut ordered = Vec::new();
        // Blocks and value IDs need not be in dominance order. Repeat until no
        // dependency becomes newly available, retaining a deterministic order.
        loop {
            let before = ordered.len();
            for &block in &natural.blocks {
                for inst in &body.blocks[block].instructions {
                    let Some(dest) = inst.dest() else { continue };
                    if hoisted[dest] || !total(inst, &constants, &initialized, &stored) {
                        continue;
                    }
                    let available = inst.operands().iter().all(|&source| {
                        hoisted[source]
                            || definitions[source].is_some_and(|definition| {
                                !natural.blocks.contains(&definition)
                                    && analysis.dominators[preheader].contains(&definition)
                            })
                    });
                    if available {
                        hoisted[dest] = true;
                        ordered.push(inst.clone());
                    }
                }
            }
            if ordered.len() == before {
                break;
            }
        }
        if !ordered.is_empty() {
            for &block in &natural.blocks {
                body.blocks[block]
                    .instructions
                    .retain(|inst| inst.dest().is_none_or(|dest| !hoisted[dest]));
            }
            moved += ordered.len();
            body.blocks[preheader].instructions.extend(ordered);
        }
    }
    moved
}

#[cfg(test)]
mod tests;
