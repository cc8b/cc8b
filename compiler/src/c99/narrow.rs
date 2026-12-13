//! Demanded low bytes of mutable temporaries. This changes arithmetic only;
//! memory transaction widths, ABI values, truth tests and comparisons retain
//! their original types. Every definition of a reused temporary must qualify.
use super::super::ir::*;
use super::super::verify::destination;

/// A reused value ID is constant only when every definition agrees. This is
/// deliberately independent of textual order and loop iteration count.
fn constants(function: &Function) -> Vec<Option<u32>> {
    let mut definitions = vec![None; function.values.len()];
    for inst in &function.instructions {
        if let Some(dst) = destination(inst) {
            let value = match inst {
                Inst::Const { value, .. } => Some(*value & super::mask(function.values[dst])),
                _ => None,
            };
            definitions[dst] = Some(match definitions[dst] {
                None => value,
                Some(previous) if previous == value => value,
                _ => None,
            });
        }
    }
    definitions.into_iter().map(Option::flatten).collect()
}

fn constant_left_shift(inst: &Inst, types: &[ValueType], constants: &[Option<u32>]) -> Option<u32> {
    let Inst::Binary {
        op: Binary::Shl,
        lhs,
        rhs,
        ..
    } = inst
    else {
        return None;
    };
    constants[*rhs].filter(|&count| count < u32::from(types[*lhs].size) * 8)
}

fn narrowable(inst: &Inst, types: &[ValueType], constants: &[Option<u32>]) -> bool {
    matches!(
        inst,
        Inst::Const { .. }
            | Inst::Copy { .. }
            | Inst::Cast { .. }
            | Inst::Unary {
                op: Unary::Neg | Unary::Not,
                ..
            }
            | Inst::Binary {
                op: Binary::Add
                    | Binary::Sub
                    | Binary::Mul
                    | Binary::And
                    | Binary::Or
                    | Binary::Xor,
                ..
            }
    ) || constant_left_shift(inst, types, constants).is_some()
}

fn raise(demand: &mut [u16], value: ValueId, bytes: u16) -> bool {
    if bytes > demand[value] {
        demand[value] = bytes;
        true
    } else {
        false
    }
}

pub(super) fn narrow(function: &mut Function) -> bool {
    let original = function.values.clone();
    let constants = constants(function);
    let mut demand = vec![0; original.len()];
    let mut eligible = vec![true; original.len()];
    let mut defined = vec![false; original.len()];
    for inst in &function.instructions {
        if let Some(dst) = destination(inst) {
            defined[dst] = true;
            eligible[dst] &= narrowable(inst, &original, &constants);
        }
        if let Inst::Address {
            address: Address::Value(value),
            ..
        } = inst
        {
            eligible[*value] = false;
            demand[*value] = original[*value].size;
        }
    }
    loop {
        let mut changed = false;
        for inst in function.instructions.iter().rev() {
            let needed = destination(inst).map_or(0, |dst| demand[dst]);
            let mut use_bytes = |value, bytes| {
                changed |= raise(&mut demand, value, bytes);
            };
            match inst {
                Inst::Copy { src, .. }
                | Inst::Cast {
                    src,
                    boolean: false,
                    ..
                }
                | Inst::Unary {
                    src,
                    op: Unary::Neg | Unary::Not,
                    ..
                } => use_bytes(*src, needed.min(original[*src].size)),
                Inst::Binary {
                    op:
                        Binary::Add | Binary::Sub | Binary::Mul | Binary::And | Binary::Or | Binary::Xor,
                    lhs,
                    rhs,
                    ..
                } => {
                    use_bytes(*lhs, needed.min(original[*lhs].size));
                    use_bytes(*rhs, needed.min(original[*rhs].size));
                }
                Inst::Cast {
                    src, boolean: true, ..
                }
                | Inst::Unary {
                    src,
                    op: Unary::LogicalNot,
                    ..
                }
                | Inst::Rotate { src, .. } => use_bytes(*src, original[*src].size),
                Inst::Binary {
                    op: Binary::Shl,
                    lhs,
                    rhs,
                    ..
                } if constant_left_shift(inst, &original, &constants).is_some() => {
                    // A left shift cannot bring discarded high input bits into
                    // the low result. The count itself remains fully observed.
                    use_bytes(*lhs, needed.min(original[*lhs].size));
                    use_bytes(*rhs, original[*rhs].size);
                }
                Inst::Binary { lhs, rhs, .. }
                | Inst::WideningMul { lhs, rhs, .. }
                | Inst::BcdAdd { lhs, rhs, .. } => {
                    use_bytes(*lhs, original[*lhs].size);
                    use_bytes(*rhs, original[*rhs].size);
                }
                Inst::Fill {
                    address,
                    value,
                    count,
                } => {
                    use_bytes(*address, 2);
                    use_bytes(*value, 1);
                    use_bytes(*count, 2);
                }
                Inst::Load { address, .. } => use_bytes(*address, 2),
                Inst::FarLoad { bank, offset, .. } | Inst::FarStore { bank, offset, .. } => {
                    use_bytes(*bank, 1);
                    use_bytes(*offset, 2);
                    if let Inst::FarStore { src, .. } = inst {
                        use_bytes(*src, 1);
                    }
                }
                Inst::Store { address, src, .. } => {
                    use_bytes(*address, 2);
                    use_bytes(*src, original[*src].size);
                }
                Inst::Branch { condition, .. }
                | Inst::Contract { condition, .. }
                | Inst::Guard { condition, .. } => use_bytes(*condition, original[*condition].size),
                Inst::Vram { args, .. } => {
                    for arg in args {
                        use_bytes(*arg, original[*arg].size);
                    }
                }
                Inst::Call { args, .. } => {
                    for arg in args {
                        use_bytes(*arg, original[*arg].size);
                    }
                }
                Inst::Return(Some(value)) => use_bytes(*value, original[*value].size),
                _ => {}
            }
        }
        if !changed {
            break;
        }
    }
    let mut changed = false;
    for (value, ty) in function.values.iter_mut().enumerate() {
        if !defined[value] || !eligible[value] || !matches!(ty.size, 2 | 4) || demand[value] == 0 {
            continue;
        }
        let size = if demand[value] <= 1 { 1 } else { 2 };
        if demand[value] <= 2 && size < ty.size {
            *ty = ValueType {
                size,
                signed: false,
            };
            changed = true;
        }
    }
    if !changed {
        return false;
    }
    let mut instructions = Vec::with_capacity(function.instructions.len());
    for mut inst in std::mem::take(&mut function.instructions) {
        if let Some(count) = constant_left_shift(&inst, &original, &constants) {
            let Inst::Binary { dst, lhs, rhs, .. } = inst else {
                unreachable!()
            };
            let ty = function.values[dst];
            if count >= u32::from(ty.size) * 8 {
                // The original count was legal, but all shifted bits fall
                // outside the demanded result. Operand effects remain separate
                // IR instructions, including volatile loads and calls.
                instructions.push(Inst::Const { dst, value: 0 });
                continue;
            }
            let lhs = cast_operand(&mut function.values, &mut instructions, lhs, ty);
            let rhs = cast_operand(&mut function.values, &mut instructions, rhs, ty);
            inst = Inst::Binary {
                dst,
                op: Binary::Shl,
                lhs,
                rhs,
            };
        }
        match &mut inst {
            Inst::Const { dst, value } if function.values[*dst].size < original[*dst].size => {
                *value &= if function.values[*dst].size == 1 {
                    0xff
                } else {
                    0xffff
                };
            }
            Inst::Copy { dst, src } if function.values[*dst].size != function.values[*src].size => {
                inst = Inst::Cast {
                    dst: *dst,
                    src: *src,
                    boolean: false,
                };
            }
            Inst::Unary {
                dst,
                src,
                op: Unary::Neg | Unary::Not,
            } => {
                let ty = function.values[*dst];
                *src = cast_operand(&mut function.values, &mut instructions, *src, ty);
            }
            Inst::Binary {
                dst,
                lhs,
                rhs,
                op: Binary::Add | Binary::Sub | Binary::Mul | Binary::And | Binary::Or | Binary::Xor,
            } => {
                let ty = function.values[*dst];
                *lhs = cast_operand(&mut function.values, &mut instructions, *lhs, ty);
                *rhs = cast_operand(&mut function.values, &mut instructions, *rhs, ty);
            }
            _ => {}
        }
        instructions.push(inst);
    }
    function.instructions = instructions;
    true
}

fn cast_operand(
    types: &mut Vec<ValueType>,
    instructions: &mut Vec<Inst>,
    src: ValueId,
    ty: ValueType,
) -> ValueId {
    if types[src] == ty {
        return src;
    }
    let dst = types.len();
    types.push(ty);
    instructions.push(Inst::Cast {
        dst,
        src,
        boolean: false,
    });
    dst
}
