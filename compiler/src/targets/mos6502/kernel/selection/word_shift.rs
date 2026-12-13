//! Word shifts keep one half in A and the other in one private byte. Unlike
//! generic memory-to-memory lowering, each step only touches one memory byte.
//! This is a competing plan: unsupported expression shapes keep the baseline.
use super::*;

pub(super) fn alternatives(selector: &Selector<'_>) -> Vec<Plan> {
    candidate(selector).into_iter().collect()
}

fn candidate(selector: &Selector<'_>) -> Option<Plan> {
    let function = selector.function;
    let mut result = function.return_value;
    while let InstKind::Cast(source) = function.instructions[result].kind {
        // A byte truncation followed by widening is not a word identity.
        if width(function.value_type(source)) != 2 {
            return None;
        }
        result = source;
    }
    let instruction = &function.instructions[result];
    let InstKind::Binary { op, lhs, rhs } = instruction.kind else {
        return None;
    };
    if !matches!(op, BinOp::Shl | BinOp::Shr) || !matches!(instruction.ty, Type::U16 | Type::I16) {
        return None;
    }
    let low = selector.direct(lhs, 0)?;
    let high = selector.direct(lhs, 1)?;
    let count = selector.constant(rhs);
    if count.is_some_and(|value| value >= 16) {
        return None; // The frontend diagnoses this; never invent a defined shift.
    }
    let mut plan = Plan::new("word-register-shift");
    if count == Some(0) {
        plan.emit(Opcode::Lda, low);
        plan.emit(Opcode::Ldx, high);
        return Some(plan);
    }
    if let Some(count) = count.filter(|count| *count >= 8) {
        if op == BinOp::Shl {
            plan.emit(Opcode::Lda, low);
            for _ in 8..count {
                plan.emit(Opcode::Asl, Operand::Accumulator);
            }
            plan.implied(Opcode::Tax);
            plan.emit(Opcode::Lda, Operand::Immediate(0));
            return Some(plan);
        }
        if !instruction.ty.is_signed() {
            plan.emit(Opcode::Lda, high);
            for _ in 8..count {
                plan.emit(Opcode::Lsr, Operand::Accumulator);
            }
            plan.emit(Opcode::Ldx, Operand::Immediate(0));
            return Some(plan);
        }
    }

    let left = op == BinOp::Shl;
    plan.scratch = 1;
    let (saved, accumulator) = if left { (high, low) } else { (low, high) };
    plan.emit(Opcode::Lda, saved);
    plan.emit(Opcode::Sta, Operand::ZeroPage(TEMP_BASE));
    plan.emit(Opcode::Lda, accumulator);
    let step = |plan: &mut Plan| {
        if left {
            plan.emit(Opcode::Asl, Operand::Accumulator);
            plan.emit(Opcode::Rol, Operand::ZeroPage(TEMP_BASE));
        } else {
            if instruction.ty.is_signed() {
                plan.emit(Opcode::Cmp, Operand::Immediate(0x80));
                plan.emit(Opcode::Ror, Operand::Accumulator);
            } else {
                plan.emit(Opcode::Lsr, Operand::Accumulator);
            }
            plan.emit(Opcode::Ror, Operand::ZeroPage(TEMP_BASE));
        }
    };
    if let Some(count) = count {
        for _ in 0..count {
            step(&mut plan);
        }
    } else {
        // Every defined C16 shift count is 0..15, so its high byte is zero.
        // Invalid counts are undefined, not an obligation to retain the generic
        // lowering's saturation. direct() still honors explicit source casts.
        plan.emit(Opcode::Ldx, selector.direct(rhs, 0)?);
        plan.emit(Opcode::Beq, Operand::Label("@word_shift_done".into()));
        plan.nodes.push(Node::Label("@word_shift_loop".into()));
        step(&mut plan);
        plan.implied(Opcode::Dex);
        plan.emit(Opcode::Bne, Operand::Label("@word_shift_loop".into()));
        plan.nodes.push(Node::Label("@word_shift_done".into()));
    }
    if left {
        plan.emit(Opcode::Ldx, Operand::ZeroPage(TEMP_BASE));
    } else {
        plan.implied(Opcode::Tax);
        plan.emit(Opcode::Lda, Operand::ZeroPage(TEMP_BASE));
    }
    Some(plan)
}

#[cfg(test)]
mod tests {
    use crate::{compile, mos6502};

    #[test]
    fn variable_words_keep_half_in_a_and_one_scratch_byte() {
        for (source, bytes) in [
            (
                "uint16_t f(uint16_t a,uint8_t n){return (uint16_t)((unsigned int)a<<n);}",
                19,
            ),
            ("uint16_t f(uint16_t a,uint8_t n){return a>>n;}", 20),
            ("int16_t f(int16_t a,uint8_t n){return a>>n;}", 22),
        ] {
            let program = compile(source, true).unwrap();
            let output = mos6502::emit_program(&program).unwrap();
            let stats = &output.functions[0];
            assert_eq!(stats.selection_name, "word-register-shift");
            assert_eq!(stats.code_bytes, bytes);
            assert_eq!(stats.scratch_bytes, 1);
            assert_eq!(stats.cycles, None);
            assert!(output.assembly.contains("beq @word_shift_done"));
        }
    }

    #[test]
    fn constant_byte_transfers_avoid_scratch_without_erasing_signed_shift() {
        for expression in [
            "(uint16_t)((unsigned int)a<<8)",
            "a>>8",
            "a>>15",
            "(uint16_t)((unsigned int)a<<15)",
            "a<<0",
        ] {
            let program = compile(
                &format!("uint16_t f(uint16_t a){{return {expression};}}"),
                true,
            )
            .unwrap();
            let output = mos6502::emit_program(&program).unwrap();
            assert_eq!(output.functions[0].scratch_bytes, 0);
            assert!(output.functions[0].cycles.is_some());
        }
        let program = compile("int16_t f(int16_t a){return a>>8;}", true).unwrap();
        let output = mos6502::emit_program(&program).unwrap();
        assert!(output.assembly.contains("cmp #$80"));
    }

    #[test]
    fn widened_truncation_and_non_direct_sources_keep_generic_fallback() {
        for source in [
            "uint16_t f(uint16_t a,uint8_t n){return (uint8_t)(a>>n);}",
            "uint16_t f(uint16_t a,uint8_t n){return (uint16_t)(a+1u)>>n;}",
        ] {
            let program = compile(source, true).unwrap();
            let output = mos6502::emit_program(&program).unwrap();
            assert_ne!(output.functions[0].selection_name, "word-register-shift");
        }
    }
}
