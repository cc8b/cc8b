//! Recognize constant unsigned rotates only after C promotions are explicit.
//! Mutable IR IDs are not SSA: a saved shift names a particular still-current
//! source snapshot, and any definition or effect that could invalidate it kills
//! the fact. No memory loads or source-language evaluations are combined here.
use super::super::ir::*;
use super::super::verify::{destination, escaped_values};

#[derive(Clone, Copy)]
struct Shift {
    source: ValueId,
    op: Binary,
    count: u8,
}

pub(super) fn recognize(function: &mut Function) {
    let escaped = escaped_values(function);
    let types = &function.values;
    let mut constants = vec![None; types.len()];
    let mut shifts: Vec<Option<Shift>> = vec![None; types.len()];
    for inst in &mut function.instructions {
        if matches!(
            inst,
            Inst::Label(_)
                | Inst::Jump(_)
                | Inst::Branch { .. }
                | Inst::Call { .. }
                | Inst::Store { .. }
                | Inst::FarLoad { .. }
                | Inst::FarStore { .. }
                | Inst::Vram { .. }
                | Inst::Fill { .. }
                | Inst::Load { volatile: true, .. }
                | Inst::Contract { .. }
                | Inst::Guard { .. }
                | Inst::Trap { .. }
                | Inst::Return(_)
        ) {
            constants.fill(None);
            shifts.fill(None);
        }
        let mut saved_shift = None;
        let mut saved_constant = None;
        match *inst {
            Inst::Const { dst, value } => {
                saved_constant = Some(value & super::mask(types[dst]));
            }
            Inst::Binary {
                dst,
                op: op @ (Binary::Shl | Binary::Shr),
                lhs,
                rhs,
            } if types[lhs] == types[dst]
                && !types[lhs].signed
                && matches!(types[lhs].size, 1 | 2 | 4)
                && dst != lhs
                && !escaped.contains(&lhs) =>
            {
                if let Some(count) = constants[rhs] {
                    if count > 0 && count < u32::from(types[lhs].size) * 8 {
                        saved_shift = Some(Shift {
                            source: lhs,
                            op,
                            count: count as u8,
                        });
                    }
                }
            }
            Inst::Binary {
                dst,
                op: Binary::Or,
                lhs,
                rhs,
            } => {
                if let (Some(a), Some(b)) = (shifts[lhs], shifts[rhs]) {
                    if a.source == b.source
                        && a.op != b.op
                        && types[lhs] == types[dst]
                        && types[rhs] == types[dst]
                        && types[a.source] == types[dst]
                        && u16::from(a.count) + u16::from(b.count) == types[dst].size * 8
                        && !escaped.contains(&dst)
                    {
                        *inst = Inst::Rotate {
                            dst,
                            src: a.source,
                            left: if a.op == Binary::Shl {
                                a.count
                            } else {
                                b.count
                            },
                        };
                    }
                }
            }
            _ => {}
        }
        if let Some(dst) = destination(inst) {
            // Kill both overwritten results and expressions of the previous
            // source value, before recording this instruction's new result.
            for (value, shift) in shifts.iter_mut().enumerate() {
                if value == dst || shift.is_some_and(|shift| shift.source == dst) {
                    *shift = None;
                }
            }
            if escaped.contains(&dst) {
                constants[dst] = None;
            } else {
                constants[dst] = saved_constant;
                shifts[dst] = saved_shift;
            }
        }
    }
}
