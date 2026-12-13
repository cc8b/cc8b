//! Competing full-word multiplication loop. At the start of iteration i,
//! A/result_high = a * (b mod 2^i), multiplicand = a * 2^i (mod 65536),
//! and multiplier = b >> i. Consuming the next bit and conditionally adding
//! the multiplicand preserves the invariant. After 16 iterations A/X holds
//! a*b modulo 65536, including every source-defined signed multiplication.
use super::*;

fn product(selector: &Selector<'_>) -> Option<(ValueId, ValueId)> {
    let function = selector.function;
    let mut value = function.return_value;
    if !matches!(function.value_type(value), Type::U16 | Type::I16) {
        return None;
    }
    while let InstKind::Cast(source) = function.instructions[value].kind {
        if !matches!(function.value_type(source), Type::U16 | Type::I16) {
            return None;
        }
        value = source;
    }
    match function.instructions[value].kind {
        InstKind::Binary {
            op: BinOp::Mul,
            lhs,
            rhs,
        } => Some((lhs, rhs)),
        _ => None,
    }
}

fn candidate(selector: &Selector<'_>, lhs: ValueId, rhs: ValueId) -> Option<Plan> {
    let mut plan = Plan::new("word-accumulator-product");
    plan.scratch = 5;
    let multiplicand = TEMP_BASE;
    let multiplier = TEMP_BASE + 2;
    let result_high = TEMP_BASE + 4;
    // Both inputs are copied before the loop, including a*a. direct() retains
    // the zero high byte of promoted/narrowed byte inputs and leaves the
    // immutable argument ABI untouched. No user/volatile reads are selected.
    for (value, destination) in [(lhs, multiplicand), (rhs, multiplier)] {
        for byte in 0..2 {
            plan.emit(Opcode::Lda, selector.direct(value, byte)?);
            plan.emit(Opcode::Sta, Operand::ZeroPage(destination + byte as u8));
        }
    }
    plan.emit(Opcode::Lda, Operand::Immediate(0));
    plan.emit(Opcode::Sta, Operand::ZeroPage(result_high));
    plan.emit(Opcode::Ldx, Operand::Immediate(16));
    plan.nodes.push(Node::Label("@word_product_loop".into()));
    plan.emit(Opcode::Lsr, Operand::ZeroPage(multiplier + 1));
    plan.emit(Opcode::Ror, Operand::ZeroPage(multiplier));
    plan.emit(Opcode::Bcc, Operand::Label("@word_product_skip_add".into()));
    // C contains the consumed multiplier bit, so explicitly clear it before
    // adding. TAY/LDA preserve low-byte carry for the high-byte ADC.
    plan.implied(Opcode::Clc);
    plan.emit(Opcode::Adc, Operand::ZeroPage(multiplicand));
    plan.implied(Opcode::Tay);
    plan.emit(Opcode::Lda, Operand::ZeroPage(result_high));
    plan.emit(Opcode::Adc, Operand::ZeroPage(multiplicand + 1));
    plan.emit(Opcode::Sta, Operand::ZeroPage(result_high));
    plan.implied(Opcode::Tya);
    plan.nodes
        .push(Node::Label("@word_product_skip_add".into()));
    plan.emit(Opcode::Asl, Operand::ZeroPage(multiplicand));
    plan.emit(Opcode::Rol, Operand::ZeroPage(multiplicand + 1));
    plan.implied(Opcode::Dex);
    plan.emit(Opcode::Bne, Operand::Label("@word_product_loop".into()));
    plan.emit(Opcode::Ldx, Operand::ZeroPage(result_high));
    Some(plan)
}

pub(super) fn alternatives(selector: &Selector<'_>) -> Vec<Plan> {
    let Some((lhs, rhs)) = product(selector) else {
        return Vec::new();
    };
    // Multiplication is commutative modulo 65536. Each ordering has a different
    // runtime popcount cost, so expose both for bounded selection. With full
    // word parameters the wrapped function is 50 bytes and, when branches do
    // not cross a page, 489 + 17*popcount(multiplier) cycles. Static cost remains
    // unknown; never rank a loop as faster than a known unrolled constant plan.
    prune(
        [(lhs, rhs), (rhs, lhs)]
            .into_iter()
            .filter_map(|(left, right)| candidate(selector, left, right))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn select(source: &str) -> Vec<Plan> {
        let program = crate::compile(source, true).unwrap();
        let function = &program.functions[0];
        let mut next = ARG_BASE;
        let arguments = function
            .params
            .iter()
            .map(|param| {
                let address = next;
                next += width(param.ty) as u8;
                address
            })
            .collect();
        alternatives(&Selector {
            function,
            arguments,
            byte_values: vec![false; function.instructions.len()],
            memo: BTreeMap::new(),
            coefficients: BTreeMap::new(),
        })
    }

    #[test]
    fn full_word_product_matches_handwritten_loop_shape_and_size() {
        let plans = select("uint16_t f(uint16_t a, uint16_t b) { return a*b; }");
        assert_eq!(plans.len(), 2);
        for plan in plans {
            assert_eq!(plan.scratch, 5);
            let cost = machine::cost(&plan.nodes).unwrap();
            assert_eq!(cost.bytes, 48); // The caller adds one RTS byte.
            assert_eq!(cost.cycles, None);
            let text = machine::serialize(&plan.nodes);
            assert!(text.contains("lsr $43\n    ror $42\n    bcc @word_product_skip_add\n    clc"));
            assert!(
                text.contains("adc $40\n    tay\n    lda $44\n    adc $41\n    sta $44\n    tya")
            );
            assert!(text.contains(
                "asl $40\n    rol $41\n    dex\n    bne @word_product_loop\n    ldx $44"
            ));
        }
    }

    #[test]
    fn same_operand_and_byte_conversions_preserve_direct_input_bits() {
        assert_eq!(select("uint16_t f(uint16_t a) { return a*a; }").len(), 1);
        let plans = select("uint16_t f(uint8_t a, uint8_t b) { return (uint16_t)a*b; }");
        for plan in plans {
            let text = machine::serialize(&plan.nodes);
            assert!(text.contains("lda #$00\n    sta $41"));
            assert!(text.contains("lda #$00\n    sta $43"));
        }
        assert!(!select("int16_t f(int16_t a,int16_t b) { return a*b; }").is_empty());
        assert!(!select("uint16_t f(uint16_t a) { return a*21845u; }").is_empty());
    }

    #[test]
    fn truncation_and_expression_barriers_keep_the_generic_fallback() {
        for source in [
            "uint16_t f(uint16_t a,uint16_t b) { return (uint8_t)(a*b); }",
            "uint16_t f(uint16_t a,uint16_t b) { return (a*b)>>1; }",
            "uint16_t f(uint16_t a,uint16_t b) { return (a+1u)*b; }",
            "uint16_t f(uint16_t a,uint16_t b) { return a*b+a; }",
        ] {
            assert!(select(source).is_empty(), "{source}");
        }
        // Narrowing an input is representable; narrowing the result is not.
        assert!(
            !select("uint16_t f(uint16_t a,uint16_t b) { return (uint16_t)(uint8_t)a*b; }")
                .is_empty()
        );
    }
}
