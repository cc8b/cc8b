//! Prove a word result fits in a byte before choosing byte arithmetic.
//!
//! Unlike backward byte demand, this also helps word returns and full-width
//! consumers. The old SSA destination remains a word, defined by an explicit
//! zero extension of the new byte result. No parameter, local or memory object
//! changes representation, and facts never flow backward through a refinement.
use crate::cfg::{Block, Body, Inst, Terminator};
use crate::ir::{Array, BinOp, Function, InstKind, Instruction, Type};

/// Returns whether the body changed. Fresh values are appended to the type
/// table, but their definitions are inserted at the original operation point;
/// this also works when block listing order is not dominance order.
pub(super) fn narrow_body(body: &mut Body, arrays: &[Array]) -> bool {
    let facts = crate::contracts::value_facts(body, arrays);
    let mut changed = false;
    for block in &mut body.blocks {
        let mut output = Vec::new();
        for inst in std::mem::take(&mut block.instructions) {
            let Inst::Value(mut value) = inst else {
                output.push(inst);
                continue;
            };
            let result = &facts[value.dest];
            let narrow = matches!(value.ty, Type::I16 | Type::U16)
                && !result.intervals.is_empty()
                && result.max_bound() <= 255
                && match value.kind {
                    InstKind::Unary { .. } => true,
                    InstKind::Binary { op, lhs, rhs } => match op {
                        // Changing the operation width must not turn a defined
                        // word shift count (8..15) into an invalid byte count.
                        // A right shift also needs the original high bits unless
                        // its input, not just its result, is already byte-sized.
                        BinOp::Shl => facts[rhs].max_bound() < 8,
                        BinOp::Shr => facts[rhs].max_bound() < 8 && facts[lhs].max_bound() <= 255,
                        _ => true,
                    },
                    // Keep constants, conversions and ABI values available to
                    // their ordinary folding/selection passes.
                    _ => false,
                };
            if narrow {
                let mut byte_operand = |source| {
                    if body.value_types[source] == Type::U8 {
                        source
                    } else {
                        let dest = body.value_types.len();
                        body.value_types.push(Type::U8);
                        output.push(Inst::Value(Instruction {
                            dest,
                            ty: Type::U8,
                            kind: InstKind::Cast(source),
                            span: value.span,
                        }));
                        dest
                    }
                };
                let kind = match value.kind {
                    InstKind::Unary { op, value } => InstKind::Unary {
                        op,
                        value: byte_operand(value),
                    },
                    InstKind::Binary { op, lhs, rhs } => InstKind::Binary {
                        op,
                        lhs: byte_operand(lhs),
                        rhs: byte_operand(rhs),
                    },
                    _ => unreachable!(),
                };
                let dest = body.value_types.len();
                body.value_types.push(Type::U8);
                output.push(Inst::Value(Instruction {
                    dest,
                    ty: Type::U8,
                    kind,
                    span: value.span,
                }));
                value.kind = InstKind::Cast(dest);
                changed = true;
            }
            output.push(Inst::Value(value));
        }
        block.instructions = output;
    }
    changed | simplify_byte_conversions(body)
}

/// Byte consumers do not need a temporary word just to discard its high byte.
/// Array indices may already be U8 in the typed IR; retaining that form also
/// keeps a freshly narrowed offset out of a two-byte allocation. Other word
/// consumers, pointer conversions and refinement boundaries remain explicit.
fn simplify_byte_conversions(body: &mut Body) -> bool {
    let mut casts = vec![None; body.value_types.len()];
    for inst in body.blocks.iter().flat_map(|b| &b.instructions) {
        if let Inst::Value(Instruction {
            dest,
            ty,
            kind: InstKind::Cast(source),
            ..
        }) = inst
        {
            if *ty != Type::BytePtr && body.value_types[*source] != Type::BytePtr {
                casts[*dest] = Some(*source);
            }
        }
    }
    let mut changed = false;
    for inst in body.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
        match inst {
            Inst::Value(Instruction {
                ty: Type::U8,
                kind: InstKind::Cast(source),
                ..
            }) => {
                // All supported integer types retain at least eight low bits.
                // Thus truncating after any integer cast chain can truncate
                // its original input directly, without moving its evaluation.
                let old = *source;
                for _ in 0..casts.len() {
                    let Some(next) = casts[*source] else { break };
                    *source = next;
                }
                changed |= old != *source;
            }
            Inst::ArrayLoad { index, .. } | Inst::ArrayStore { index, .. } => {
                let mut source = *index;
                for _ in 0..casts.len() {
                    if body.value_types[source] == Type::U8 {
                        changed |= *index != source;
                        *index = source;
                        break;
                    }
                    let Some(next) = casts[source] else { break };
                    source = next;
                }
            }
            _ => {}
        }
    }
    changed
}

/// Pure functions may have flattened during preparation, before the optional
/// optimizer runs. Give them the same analysis without maintaining a second
/// transfer implementation or changing the public scalar IR representation.
pub(super) fn narrow_scalar(function: &mut Function) {
    let mut body = Body {
        locals: Vec::new(),
        value_types: function.instructions.iter().map(|i| i.ty).collect(),
        blocks: vec![Block {
            instructions: function
                .instructions
                .iter()
                .cloned()
                .map(Inst::Value)
                .collect(),
            terminator: Terminator::Return(function.return_value),
        }],
        entry: 0,
    };
    if narrow_body(&mut body, &[]) {
        function.cfg = Some(body);
        crate::pipeline::flatten(function);
        debug_assert!(function.cfg.is_none());
    }
}

#[cfg(test)]
mod tests;
