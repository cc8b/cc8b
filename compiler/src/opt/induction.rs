//! Modular strength reduction for unsigned word induction variables.
//!
//! If i advances by s modulo 65536, i*k advances by s*k in the same ring.
//! Keeping the recurrence word-sized preserves wrap even when the starting
//! value is near 65535. A byte counter has a different wrap modulus and is
//! deliberately excluded. Original counter updates and all effects stay put.
use crate::cfg::{Body, Inst, Local, Terminator};
use crate::ir::{BinOp, InstKind, Instruction, Type, ValueId};
use crate::Span;
use std::collections::BTreeMap;

#[derive(Clone)]
struct Definition {
    block: usize,
    position: usize,
    inst: Inst,
}

fn definitions(body: &Body) -> Vec<Option<Definition>> {
    let mut result = vec![None; body.value_types.len()];
    for (block, b) in body.blocks.iter().enumerate() {
        for (position, inst) in b.instructions.iter().enumerate() {
            if let Some(dest) = inst.dest() {
                result[dest] = Some(Definition {
                    block,
                    position,
                    inst: inst.clone(),
                });
            }
        }
    }
    result
}

fn constant(defs: &[Option<Definition>], mut value: ValueId) -> Option<u16> {
    let mut mask = u16::MAX;
    for _ in 0..defs.len() {
        match &defs[value].as_ref()?.inst {
            Inst::Value(Instruction {
                ty,
                kind: InstKind::Const(c),
                ..
            }) => return Some(*c & ty.mask() & mask),
            Inst::Value(Instruction {
                ty,
                kind: InstKind::Cast(v),
                ..
            }) => {
                mask &= ty.mask();
                value = *v;
            }
            _ => return None,
        }
    }
    None
}

/// Peel only representation-preserving word casts. A truncation or refinement
/// is a boundary; neither can be turned into an unconstrained recurrence.
fn word_source(body: &Body, defs: &[Option<Definition>], mut value: ValueId) -> ValueId {
    for _ in 0..defs.len() {
        let Some(Definition {
            inst:
                Inst::Value(Instruction {
                    ty,
                    kind: InstKind::Cast(v),
                    ..
                }),
            ..
        }) = &defs[value]
        else {
            break;
        };
        if !matches!(ty, Type::U16 | Type::I16)
            || !matches!(body.value_types[*v], Type::U16 | Type::I16)
        {
            break;
        }
        value = *v;
    }
    value
}

fn local_load(
    body: &Body,
    defs: &[Option<Definition>],
    value: ValueId,
) -> Option<(usize, usize, usize)> {
    let value = word_source(body, defs, value);
    let definition = defs[value].as_ref()?;
    if let Inst::Load { local, .. } = definition.inst {
        (body.locals[local].ty == Type::U16).then_some((
            local,
            definition.block,
            definition.position,
        ))
    } else {
        None
    }
}

fn value(body: &mut Body, output: &mut Vec<Inst>, kind: InstKind, span: Span) -> ValueId {
    let dest = body.new_value(Type::U16);
    output.push(Inst::Value(Instruction {
        dest,
        ty: Type::U16,
        kind,
        span,
    }));
    dest
}

pub(super) fn reduce(body: &mut Body) -> usize {
    let analysis = super::loops::analyze(body);
    let mut reduced = 0;
    for natural in &analysis.loops {
        let Some(preheader) = natural.preheader else {
            continue;
        };
        if natural.latches.len() != 1 {
            continue;
        }
        let latch = *natural.latches.iter().next().unwrap();
        if body.blocks[latch].terminator != Terminator::Jump(natural.header) {
            continue;
        }
        let defs = definitions(body);
        let mut stores: BTreeMap<usize, Vec<(usize, usize, ValueId, Span)>> = BTreeMap::new();
        for &block in &natural.blocks {
            for (position, inst) in body.blocks[block].instructions.iter().enumerate() {
                if let Inst::Store { local, value, span } = inst {
                    stores
                        .entry(*local)
                        .or_default()
                        .push((block, position, *value, *span));
                }
            }
        }
        let mut updates = BTreeMap::new();
        for (&local, sites) in &stores {
            if body.locals[local].ty != Type::U16 || sites.len() != 1 {
                continue;
            }
            let (block, position, stored, span) = sites[0];
            if block != latch {
                continue;
            }
            // A preheader load must be initialized even when the loop body
            // never executes. No local address can escape in this C subset.
            let initialized = body.blocks.iter().enumerate().any(|(b, block)| {
                !natural.blocks.contains(&b)
                    && analysis.dominators[preheader].contains(&b)
                    && block
                        .instructions
                        .iter()
                        .any(|i| matches!(i, Inst::Store { local: l, .. } if *l == local))
            });
            if !initialized {
                continue;
            }
            let stored = word_source(body, &defs, stored);
            let Some(Definition {
                block: operation_block,
                inst:
                    Inst::Value(Instruction {
                        ty: Type::U16,
                        kind: InstKind::Binary { op, lhs, rhs },
                        ..
                    }),
                ..
            }) = &defs[stored]
            else {
                continue;
            };
            if *operation_block != block {
                continue;
            }
            let pair = match op {
                BinOp::Add => constant(&defs, *rhs)
                    .map(|c| (*lhs, c))
                    .or_else(|| constant(&defs, *lhs).map(|c| (*rhs, c))),
                BinOp::Sub => constant(&defs, *rhs).map(|c| (*lhs, c.wrapping_neg())),
                _ => None,
            };
            let Some((source, step)) = pair else { continue };
            if step == 0 {
                continue;
            }
            if let Some((loaded, b, p)) = local_load(body, &defs, source) {
                if loaded == local && b == block && p < position {
                    updates.insert(local, (block, position, step, span));
                }
            }
        }
        let mut groups: BTreeMap<(usize, u16), Vec<(usize, usize)>> = BTreeMap::new();
        for &block in &natural.blocks {
            for (position, inst) in body.blocks[block].instructions.iter().enumerate() {
                let Inst::Value(Instruction {
                    ty: Type::U16,
                    kind: InstKind::Binary { op, lhs, rhs },
                    ..
                }) = inst
                else {
                    continue;
                };
                let pair = match op {
                    BinOp::Mul => constant(&defs, *rhs)
                        .map(|c| (*lhs, c))
                        .or_else(|| constant(&defs, *lhs).map(|c| (*rhs, c))),
                    BinOp::Shl => constant(&defs, *rhs)
                        .filter(|c| *c < 16)
                        .map(|c| (*lhs, 1u16 << c)),
                    _ => None,
                };
                let Some((source, coefficient)) = pair else {
                    continue;
                };
                if coefficient <= 1 {
                    continue;
                }
                let Some((local, b, p)) = local_load(body, &defs, source) else {
                    continue;
                };
                if b != block || p >= position || !updates.contains_key(&local) {
                    continue;
                }
                // A saved value of i from before its update is not the current
                // recurrence. Restrict this first pass to a load and expression
                // in the same block, with no intervening assignment to i.
                if body.blocks[block].instructions[p + 1..position]
                    .iter()
                    .any(|i| matches!(i, Inst::Store { local: l, .. } if *l == local))
                {
                    continue;
                }
                groups
                    .entry((local, coefficient))
                    .or_default()
                    .push((block, position));
            }
        }
        // Bound new storage and code growth. Profitability for more complicated
        // recurrences and byte-counter wrap is left to later cost-guided work.
        let mut inserted: BTreeMap<(usize, usize), Vec<Inst>> = BTreeMap::new();
        for ((local, coefficient), sites) in groups.into_iter().take(4) {
            let (update_block, update_position, step, span) = updates[&local];
            let recurrence = body.locals.len();
            body.locals.push(Local {
                name: format!("__offset_{recurrence}"),
                ty: Type::U16,
            });
            let mut init = Vec::new();
            let input = body.new_value(Type::U16);
            init.push(Inst::Load {
                dest: input,
                local,
                span,
            });
            let factor = value(body, &mut init, InstKind::Const(coefficient), span);
            let product = value(
                body,
                &mut init,
                InstKind::Binary {
                    op: BinOp::Mul,
                    lhs: input,
                    rhs: factor,
                },
                span,
            );
            init.push(Inst::Store {
                local: recurrence,
                value: product,
                span,
            });
            body.blocks[preheader].instructions.extend(init);
            for (block, position) in sites {
                let old = &body.blocks[block].instructions[position];
                body.blocks[block].instructions[position] = Inst::Load {
                    dest: old.dest().unwrap(),
                    local: recurrence,
                    span: old.span(),
                };
                reduced += 1;
            }
            let output = inserted.entry((update_block, update_position)).or_default();
            let current = body.new_value(Type::U16);
            output.push(Inst::Load {
                dest: current,
                local: recurrence,
                span,
            });
            let delta = value(
                body,
                output,
                InstKind::Const(step.wrapping_mul(coefficient)),
                span,
            );
            let next = value(
                body,
                output,
                InstKind::Binary {
                    op: BinOp::Add,
                    lhs: current,
                    rhs: delta,
                },
                span,
            );
            output.push(Inst::Store {
                local: recurrence,
                value: next,
                span,
            });
        }
        // Insert after all replacements so saved source positions stay valid.
        for &block in &natural.blocks {
            let mut output = Vec::new();
            for (position, inst) in std::mem::take(&mut body.blocks[block].instructions)
                .into_iter()
                .enumerate()
            {
                output.push(inst);
                if let Some(extra) = inserted.remove(&(block, position)) {
                    output.extend(extra);
                }
            }
            body.blocks[block].instructions = output;
        }
    }
    reduced
}

#[cfg(test)]
mod tests;
