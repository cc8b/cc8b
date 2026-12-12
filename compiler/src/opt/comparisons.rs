//! Compare byte-valued operands without materializing their zero high bytes.
//!
//! Signed and unsigned word ordering agree on 0..=255. Bounds describe the
//! operands' original SSA snapshots, so this never borrows a later guard's fact
//! or moves a source evaluation across an effect. The result remains C int.
use crate::cfg::{Body, Inst};
use crate::ir::{Array, InstKind, Instruction, Type};

/// Return the number of comparisons narrowed. All existing SSA IDs and types
/// remain unchanged; fresh byte conversions are inserted at each comparison.
pub(super) fn narrow_body(body: &mut Body, arrays: &[Array]) -> usize {
    let facts = crate::contracts::value_facts(body, arrays);
    let byte_value = |value: usize| {
        let fact = &facts[value];
        !fact.intervals.is_empty()
            && fact.min_bound() <= fact.max_bound()
            && fact.max_bound() <= u16::from(u8::MAX)
    };
    let mut narrowed = 0;
    for block in &mut body.blocks {
        let mut output = Vec::with_capacity(block.instructions.len());
        for mut inst in std::mem::take(&mut block.instructions) {
            if let Inst::Compare {
                operand_type,
                lhs,
                rhs,
                span,
                ..
            } = &mut inst
            {
                if matches!(operand_type, Type::U16 | Type::I16)
                    && byte_value(*lhs)
                    && byte_value(*rhs)
                {
                    let mut byte_cast = |source| {
                        let dest = body.value_types.len();
                        body.value_types.push(Type::U8);
                        output.push(Inst::Value(Instruction {
                            dest,
                            ty: Type::U8,
                            kind: InstKind::Cast(source),
                            span: *span,
                        }));
                        dest
                    };
                    let same_operand = lhs == rhs;
                    *lhs = byte_cast(*lhs);
                    *rhs = if same_operand { *lhs } else { byte_cast(*rhs) };
                    *operand_type = Type::U8;
                    narrowed += 1;
                }
            }
            output.push(inst);
        }
        block.instructions = output;
    }
    narrowed
}

#[cfg(test)]
mod tests;
