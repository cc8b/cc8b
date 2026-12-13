//! Local native idioms for explicit CFG operations. These do not infer loop
//! semantics: the same compare/update is valid inside or outside a loop.
use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub(super) struct Comparison {
    op: CompareOp,
    ty: Type,
    lhs: ValueId,
    rhs: ValueId,
}

#[derive(Clone, Copy)]
pub(super) struct Update {
    local: usize,
    delta: u16,
}

#[derive(Default)]
pub(super) struct Selections {
    pub omitted: BTreeSet<ValueId>,
    pub comparisons: BTreeMap<usize, Comparison>,
    pub updates: BTreeMap<(usize, usize), Update>,
}

type Definition<'a> = (usize, usize, &'a Inst);

fn constant(body: &Body, definitions: &[Option<Definition<'_>>], mut id: ValueId) -> Option<u16> {
    let mut mask = u16::MAX;
    for _ in 0..body.value_types.len() {
        mask &= body.value_types[id].mask();
        match definitions[id]?.2 {
            Inst::Value(Instruction {
                kind: InstKind::Const(value),
                ..
            }) => return Some(value & mask),
            Inst::Value(Instruction {
                kind: InstKind::Cast(value),
                ..
            }) => id = *value,
            _ => return None,
        }
    }
    None
}

fn casts(
    body: &Body,
    definitions: &[Option<Definition<'_>>],
    uses: &[usize],
    block: usize,
    bytes: usize,
    mut id: ValueId,
    removed: &mut BTreeSet<ValueId>,
) -> Option<ValueId> {
    for _ in 0..body.value_types.len() {
        let (defined_block, _, instruction) = definitions[id]?;
        if defined_block != block || uses[id] != 1 || width(body.value_types[id]) < bytes {
            return None;
        }
        if let Inst::Value(Instruction {
            kind: InstKind::Cast(source),
            ..
        }) = instruction
        {
            removed.insert(id);
            id = *source;
        } else {
            return Some(id);
        }
    }
    None
}

fn update(
    body: &Body,
    definitions: &[Option<Definition<'_>>],
    uses: &[usize],
    block: usize,
    position: usize,
    local: usize,
    value: ValueId,
) -> Option<(Update, BTreeSet<ValueId>)> {
    let bytes = width(body.locals[local].ty);
    let mut removed = BTreeSet::new();
    let result = casts(body, definitions, uses, block, bytes, value, &mut removed)?;
    let Inst::Value(Instruction {
        kind: InstKind::Binary { op, lhs, rhs },
        ..
    }) = definitions[result]?.2
    else {
        return None;
    };
    let (source, amount, subtract) = match op {
        BinOp::Add => {
            if let Some(amount) = constant(body, definitions, *rhs) {
                (*lhs, amount, false)
            } else {
                (*rhs, constant(body, definitions, *lhs)?, false)
            }
        }
        BinOp::Sub => (*lhs, constant(body, definitions, *rhs)?, true),
        _ => return None,
    };
    removed.insert(result);
    let source = casts(body, definitions, uses, block, bytes, source, &mut removed)?;
    if !matches!(definitions[source]?.2, Inst::Load { local: source_local, .. } if *source_local == local)
    {
        return None;
    }
    removed.insert(source);
    let start = removed.iter().map(|id| definitions[*id].unwrap().1).min()?;
    // No effect, local mutation, or unrelated computation is crossed. Every
    // eliminated snapshot has exactly one use, including uses in other blocks.
    for inst in &body.blocks[block].instructions[start..position] {
        if !inst.dest().is_some_and(|dest| removed.contains(&dest))
            && !matches!(
                inst,
                Inst::Value(Instruction {
                    kind: InstKind::Const(_) | InstKind::Param(_),
                    ..
                })
            )
        {
            return None;
        }
    }
    let delta = if subtract {
        amount.wrapping_neg()
    } else {
        amount
    } & body.locals[local].ty.mask();
    Some((Update { local, delta }, removed))
}

pub(super) fn select(body: &Body) -> Selections {
    let mut selections = Selections::default();
    let mut uses = vec![0; body.value_types.len()];
    let mut definitions = vec![None; body.value_types.len()];
    for (block_id, block) in body.blocks.iter().enumerate() {
        for (position, inst) in block.instructions.iter().enumerate() {
            if let Some(dest) = inst.dest() {
                definitions[dest] = Some((block_id, position, inst));
            }
            for value in inst.operands() {
                uses[value] += 1;
            }
        }
        for value in block.terminator.operands() {
            uses[value] += 1;
        }
    }
    for (block_id, block) in body.blocks.iter().enumerate() {
        if let (
            Some(Inst::Compare {
                dest,
                op,
                operand_type,
                lhs,
                rhs,
                ..
            }),
            Terminator::Branch { condition, .. },
        ) = (block.instructions.last(), &block.terminator)
        {
            if dest == condition && uses[*dest] == 1 {
                selections.omitted.insert(*dest);
                selections.comparisons.insert(
                    block_id,
                    Comparison {
                        op: *op,
                        ty: *operand_type,
                        lhs: *lhs,
                        rhs: *rhs,
                    },
                );
            }
        }
        for (position, inst) in block.instructions.iter().enumerate() {
            if let Inst::Store { local, value, .. } = inst {
                if let Some((update, removed)) = update(
                    body,
                    &definitions,
                    &uses,
                    block_id,
                    position,
                    *local,
                    *value,
                ) {
                    selections.updates.insert((block_id, position), update);
                    selections.omitted.extend(removed);
                }
            }
        }
    }
    selections
}

pub(super) fn emit_update(
    emitter: &mut ControlEmitter<'_>,
    update: Update,
    body: &Body,
    locals: &[u8],
) {
    let address = locals[update.local];
    let ty = body.locals[update.local].ty;
    let size = width(ty);
    if update.delta == 0 {
        return;
    }
    if update.delta == 1 {
        emitter.zp(Opcode::Inc, address);
        if size == 2 {
            let done = emitter.label("update_done");
            emitter.emit(Opcode::Bne, Operand::Label(done.clone()));
            emitter.zp(Opcode::Inc, address + 1);
            emitter.mark(&done);
        }
    } else if update.delta == ty.mask() {
        if size == 2 {
            let low = emitter.label("update_low");
            emitter.zp(Opcode::Lda, address);
            emitter.emit(Opcode::Bne, Operand::Label(low.clone()));
            emitter.zp(Opcode::Dec, address + 1);
            emitter.mark(&low);
        }
        emitter.zp(Opcode::Dec, address);
    } else {
        emitter.implied(Opcode::Clc);
        for byte in 0..size {
            emitter.zp(Opcode::Lda, address + byte as u8);
            emitter.immediate(Opcode::Adc, (update.delta >> (8 * byte)) as u8);
            emitter.zp(Opcode::Sta, address + byte as u8);
        }
    }
}

pub(super) fn emit_comparison(
    emitter: &mut ControlEmitter<'_>,
    comparison: Comparison,
    then_block: usize,
    else_block: usize,
    next_block: usize,
) -> Result<(), String> {
    let Comparison {
        mut op,
        ty,
        mut lhs,
        mut rhs,
    } = comparison;
    // Normalize order so the final flags alone express equality or unsigned
    // carry. Biasing signed high bytes gives the same total order for I16.
    if matches!(op, CompareOp::Gt | CompareOp::Le) {
        std::mem::swap(&mut lhs, &mut rhs);
        op = if op == CompareOp::Gt {
            CompareOp::Lt
        } else {
            CompareOp::Ge
        };
    }
    let equality = matches!(op, CompareOp::Eq | CompareOp::Ne);
    if width(ty) == 2 {
        let byte = usize::from(!equality);
        if ty.is_signed() && !equality {
            let biased = emitter.scalar.scratch.alloc(1)?;
            emitter.scalar.operand("lda", rhs, byte);
            emitter.immediate(Opcode::Eor, 0x80);
            emitter.zp(Opcode::Sta, biased);
            emitter.scalar.operand("lda", lhs, byte);
            emitter.immediate(Opcode::Eor, 0x80);
            emitter.zp(Opcode::Cmp, biased);
            emitter.scalar.scratch.free(biased, 1);
        } else {
            emitter.scalar.operand("lda", lhs, byte);
            emitter.scalar.operand("cmp", rhs, byte);
        }
        let decision = emitter.label("compare_decision");
        // This local branch skips only LDA/CMP (at most four bytes). CFG
        // destinations below still use the long-branch-safe transfer helper.
        emitter.emit(Opcode::Bne, Operand::Label(decision.clone()));
        emitter.scalar.operand("lda", lhs, 1 - byte);
        emitter.scalar.operand("cmp", rhs, 1 - byte);
        emitter.mark(&decision);
    } else {
        emitter.scalar.operand("lda", lhs, 0);
        emitter.scalar.operand("cmp", rhs, 0);
    }
    let (yes, no) = match op {
        CompareOp::Eq => (Opcode::Beq, Opcode::Bne),
        CompareOp::Ne => (Opcode::Bne, Opcode::Beq),
        CompareOp::Lt => (Opcode::Bcc, Opcode::Bcs),
        CompareOp::Ge => (Opcode::Bcs, Opcode::Bcc),
        _ => unreachable!(),
    };
    if then_block == next_block {
        emitter.conditional(no, &format!("@block_{else_block}"));
    } else {
        emitter.conditional(yes, &format!("@block_{then_block}"));
        if else_block != next_block {
            emitter.jump(&format!("@block_{else_block}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::{Block, Local};
    use crate::ir::Param;

    fn value(dest: usize, ty: Type, kind: InstKind) -> Inst {
        Inst::Value(Instruction {
            dest,
            ty,
            kind,
            span: Span::default(),
        })
    }
    fn function(body: Body, ty: Type) -> Function {
        Function {
            name: "loop_idiom".into(),
            params: vec![],
            return_type: ty,
            instructions: vec![],
            return_value: 0,
            span: Span::default(),
            cfg: Some(body),
        }
    }
    fn update_body(ty: Type, amount: u16, subtract: bool) -> Body {
        let span = Span::default();
        Body {
            locals: vec![Local {
                name: "counter".into(),
                ty,
            }],
            value_types: vec![ty; 5],
            entry: 0,
            blocks: vec![Block {
                instructions: vec![
                    value(0, ty, InstKind::Const(0)),
                    Inst::Store {
                        local: 0,
                        value: 0,
                        span,
                    },
                    Inst::Load {
                        dest: 1,
                        local: 0,
                        span,
                    },
                    value(2, ty, InstKind::Const(amount)),
                    value(
                        3,
                        ty,
                        InstKind::Binary {
                            op: if subtract { BinOp::Sub } else { BinOp::Add },
                            lhs: 1,
                            rhs: 2,
                        },
                    ),
                    Inst::Store {
                        local: 0,
                        value: 3,
                        span,
                    },
                    Inst::Load {
                        dest: 4,
                        local: 0,
                        span,
                    },
                ],
                terminator: Terminator::Return(4),
            }],
        }
    }

    #[test]
    fn local_constant_updates_use_exact_native_width_and_omit_snapshots() {
        for ty in [Type::U8, Type::U16, Type::I16] {
            for (amount, subtract, mnemonic) in [
                (1, false, "inc $40"),
                (1, true, "dec $40"),
                (6, false, "adc #$06"),
            ] {
                let body = update_body(ty, amount, subtract);
                let selected = select(&body);
                assert_eq!(selected.omitted, BTreeSet::from([1, 3]));
                assert_eq!(selected.updates.len(), 1);
                let function = function(body, ty);
                crate::cfg::verify(&function).unwrap();
                let body = function.cfg.as_ref().unwrap();
                let arrays = arrays::ArrayMap::new();
                let (optimized, stats) =
                    super::super::emit_function(&function, body, true, &arrays).unwrap();
                let (generic, baseline) =
                    super::super::emit_function(&function, body, false, &arrays).unwrap();
                assert!(optimized.contains(mnemonic), "{optimized}");
                assert!(!generic.contains("inc $40") && !generic.contains("dec $40"));
                assert!(stats.code_bytes < baseline.code_bytes);
                assert!(stats.scratch_bytes < baseline.scratch_bytes);
                if width(ty) == 2 && amount == 1 {
                    assert!(optimized.contains(if subtract { "dec $41" } else { "inc $41" }));
                }
            }
        }
    }

    #[test]
    fn update_selection_rejects_reused_snapshots_and_intervening_effects() {
        let mut body = update_body(Type::U16, 1, false);
        body.blocks[0].terminator = Terminator::Return(1);
        assert!(select(&body).updates.is_empty());
        let mut body = update_body(Type::U16, 1, false);
        body.blocks[0].instructions.insert(
            5,
            Inst::PutChar {
                value: 2,
                span: Span::default(),
            },
        );
        assert!(select(&body).updates.is_empty());
        let mut body = update_body(Type::U16, 1, false);
        body.blocks[0].terminator = Terminator::Return(3);
        assert!(select(&body).updates.is_empty());
    }

    #[test]
    fn byte_promotions_are_allowed_but_word_truncation_is_a_barrier() {
        for (local_type, narrowed, expected) in
            [(Type::U8, Type::U8, true), (Type::U16, Type::U8, false)]
        {
            let span = Span::default();
            let body = Body {
                locals: vec![Local {
                    name: "counter".into(),
                    ty: local_type,
                }],
                value_types: vec![
                    local_type,
                    narrowed,
                    Type::U16,
                    Type::U16,
                    Type::U16,
                    local_type,
                    local_type,
                ],
                entry: 0,
                blocks: vec![Block {
                    instructions: vec![
                        Inst::Load {
                            dest: 0,
                            local: 0,
                            span,
                        },
                        value(1, narrowed, InstKind::Cast(0)),
                        value(2, Type::U16, InstKind::Cast(1)),
                        value(3, Type::U16, InstKind::Const(1)),
                        value(
                            4,
                            Type::U16,
                            InstKind::Binary {
                                op: BinOp::Add,
                                lhs: 2,
                                rhs: 3,
                            },
                        ),
                        value(5, local_type, InstKind::Cast(4)),
                        Inst::Store {
                            local: 0,
                            value: 5,
                            span,
                        },
                        Inst::Load {
                            dest: 6,
                            local: 0,
                            span,
                        },
                    ],
                    terminator: Terminator::Return(6),
                }],
            };
            assert_eq!(!select(&body).updates.is_empty(), expected);
        }
    }

    #[test]
    fn all_comparison_kinds_fuse_only_a_sole_terminal_branch_use() {
        for ty in [Type::U8, Type::U16, Type::I16] {
            for op in [
                CompareOp::Eq,
                CompareOp::Ne,
                CompareOp::Lt,
                CompareOp::Le,
                CompareOp::Gt,
                CompareOp::Ge,
            ] {
                let span = Span::default();
                let body = Body {
                    locals: vec![],
                    value_types: vec![ty, ty, Type::I16, Type::U16, Type::U16],
                    entry: 0,
                    blocks: vec![
                        Block {
                            instructions: vec![
                                value(0, ty, InstKind::Param(0)),
                                value(1, ty, InstKind::Param(1)),
                                Inst::Compare {
                                    dest: 2,
                                    op,
                                    operand_type: ty,
                                    lhs: 0,
                                    rhs: 1,
                                    span,
                                },
                            ],
                            terminator: Terminator::Branch {
                                condition: 2,
                                then_block: 1,
                                else_block: 2,
                            },
                        },
                        Block {
                            instructions: vec![value(3, Type::U16, InstKind::Const(1))],
                            terminator: Terminator::Return(3),
                        },
                        Block {
                            instructions: vec![value(4, Type::U16, InstKind::Const(0))],
                            terminator: Terminator::Return(4),
                        },
                    ],
                };
                assert_eq!(select(&body).omitted, BTreeSet::from([2]));
                let mut function = function(body, Type::U16);
                function.params = ["a", "b"]
                    .map(|name| Param {
                        name: name.into(),
                        ty,
                        span,
                    })
                    .to_vec();
                crate::cfg::verify(&function).unwrap();
                let body = function.cfg.as_ref().unwrap();
                let arrays = arrays::ArrayMap::new();
                let (text, stats) =
                    super::super::emit_function(&function, body, true, &arrays).unwrap();
                let (generic, old) =
                    super::super::emit_function(&function, body, false, &arrays).unwrap();
                assert!(!text.contains("compare_true"));
                assert!(generic.contains("compare_true"));
                assert!(stats.code_bytes < old.code_bytes);
                assert!(stats.scratch_bytes < old.scratch_bytes);
                let body = function.cfg.as_mut().unwrap();
                body.blocks[1]
                    .instructions
                    .push(Inst::PutChar { value: 2, span });
                assert!(select(body).comparisons.is_empty());
            }
        }
    }
}
