//! Bounded constant multiplication in Z/(2^16). Each chain consists solely of
//! doubling or adding/subtracting the original operand, so every candidate
//! preserves the source result on its defined inputs, including signed inputs.
//! The recurrence explores binary and signed-digit decompositions, not the
//! entire 65,536-state coefficient graph or arbitrary instruction sequences.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seed {
    Zero,
    Original,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Double,
    Add,
    Subtract,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Chain {
    seed: Seed,
    steps: Vec<Operation>,
}

struct Product {
    coefficient: u16,
    low: Operand,
    high: Operand,
    addend: Option<(Operand, Operand)>,
}

fn word(ty: Type) -> bool {
    matches!(ty, Type::U16 | Type::I16)
}

// A signed/unsigned 16-bit reinterpretation preserves the complete bit
// pattern; a byte truncation followed by promotion is a hard barrier.
fn peel(selector: &Selector<'_>, mut value: ValueId) -> Option<ValueId> {
    if !word(selector.function.value_type(value)) {
        return None;
    }
    while let InstKind::Cast(source) = selector.function.instructions[value].kind {
        if !word(selector.function.value_type(source)) {
            return None;
        }
        value = source;
    }
    Some(value)
}

fn product(selector: &Selector<'_>, value: ValueId) -> Option<Product> {
    let value = peel(selector, value)?;
    let InstKind::Binary {
        op: BinOp::Mul,
        lhs,
        rhs,
    } = selector.function.instructions[value].kind
    else {
        return None;
    };
    let (input, coefficient) = if let Some(coefficient) = selector.constant(rhs) {
        (lhs, coefficient)
    } else {
        (rhs, selector.constant(lhs)?)
    };
    Some(Product {
        coefficient,
        low: selector.direct(input, 0)?,
        high: selector.direct(input, 1)?,
        addend: None,
    })
}

fn operand_cycles(operand: &Operand) -> u32 {
    match operand {
        Operand::Immediate(_) => 2,
        Operand::ZeroPage(_) => 3,
        _ => unreachable!("direct scalar inputs are immediate or argument bytes"),
    }
}

fn chain_cost(chain: &Chain, input: &Product) -> (u32, u32) {
    let (mut bytes, mut cycles) = match chain.seed {
        Seed::Zero => (4, 5), // LDA #0; STA high, with low already in A.
        Seed::Original => (
            6,
            operand_cycles(&input.low) + operand_cycles(&input.high) + 3,
        ),
    };
    for step in &chain.steps {
        let cost = match step {
            Operation::Double => (3, 7),
            Operation::Add | Operation::Subtract => (
                11,
                12 + operand_cycles(&input.low) + operand_cycles(&input.high),
            ),
        };
        bytes += cost.0;
        cycles += cost.1;
    }
    (bytes, cycles)
}

fn retain_chains(mut chains: Vec<Chain>, input: &Product) -> Vec<Chain> {
    chains.sort_by_key(|chain| chain_cost(chain, input));
    let mut speed = chains.clone();
    speed.sort_by_key(|chain| {
        let (bytes, cycles) = chain_cost(chain, input);
        (cycles, bytes)
    });
    let mut kept = Vec::new();
    for chain in chains
        .iter()
        .take(2)
        .chain(speed.iter().take(2))
        .chain(chains.iter())
    {
        if !kept.contains(chain) {
            kept.push(chain.clone());
            if kept.len() == MAX_PLANS {
                break;
            }
        }
    }
    kept
}

fn chains(coefficient: i32, input: &Product, memo: &mut BTreeMap<i32, Vec<Chain>>) -> Vec<Chain> {
    if let Some(known) = memo.get(&coefficient) {
        return known.clone();
    }
    let mut result = match coefficient {
        0 => vec![Chain {
            seed: Seed::Zero,
            steps: Vec::new(),
        }],
        1 => vec![Chain {
            seed: Seed::Original,
            steps: Vec::new(),
        }],
        -1 => vec![Chain {
            seed: Seed::Zero,
            steps: vec![Operation::Subtract],
        }],
        even if even % 2 == 0 => chains(even / 2, input, memo)
            .into_iter()
            .map(|mut chain| {
                chain.steps.push(Operation::Double);
                chain
            })
            .collect(),
        odd => {
            let mut alternatives = Vec::new();
            // Both divisions are exact. Each recursive argument has smaller
            // magnitude after the three base cases, so depth is at most 17.
            for (half, adjustment) in [
                ((odd - 1) / 2, Operation::Add),
                ((odd + 1) / 2, Operation::Subtract),
            ] {
                for mut chain in chains(half, input, memo) {
                    chain.steps.push(Operation::Double);
                    chain.steps.push(adjustment);
                    alternatives.push(chain);
                }
            }
            alternatives
        }
    };
    result = retain_chains(result, input);
    memo.insert(coefficient, result.clone());
    result
}

fn add_original(plan: &mut Plan, input: &Product, subtract: bool, terminal: bool) {
    plan.implied(if subtract { Opcode::Sec } else { Opcode::Clc });
    let opcode = if subtract { Opcode::Sbc } else { Opcode::Adc };
    plan.emit(opcode, input.low.clone());
    plan.implied(Opcode::Tay);
    plan.emit(Opcode::Lda, Operand::ZeroPage(TEMP_BASE));
    plan.emit(opcode, input.high.clone());
    if terminal {
        plan.implied(Opcode::Tax);
    } else {
        plan.emit(Opcode::Sta, Operand::ZeroPage(TEMP_BASE));
    }
    plan.implied(Opcode::Tya);
}

fn emit_chain(chain: &Chain, input: &Product) -> Plan {
    let mut plan = Plan::new(if input.addend.is_some() {
        "word-multiply-add"
    } else {
        "word-coefficient-search"
    });
    plan.scratch = 1;
    plan.emit(
        Opcode::Lda,
        if chain.seed == Seed::Zero {
            Operand::Immediate(0)
        } else {
            input.high.clone()
        },
    );
    plan.emit(Opcode::Sta, Operand::ZeroPage(TEMP_BASE));
    if chain.seed == Seed::Original {
        plan.emit(Opcode::Lda, input.low.clone());
    }
    let mut high_in_x = false;
    for (index, step) in chain.steps.iter().enumerate() {
        match step {
            Operation::Double => {
                plan.emit(Opcode::Asl, Operand::Accumulator);
                plan.emit(Opcode::Rol, Operand::ZeroPage(TEMP_BASE));
            }
            Operation::Add | Operation::Subtract => {
                high_in_x = index + 1 == chain.steps.len() && input.addend.is_none();
                add_original(&mut plan, input, *step == Operation::Subtract, high_in_x);
            }
        }
    }
    if let Some((low, high)) = &input.addend {
        let addend = Product {
            coefficient: 1,
            low: low.clone(),
            high: high.clone(),
            addend: None,
        };
        add_original(&mut plan, &addend, false, true);
    } else if !high_in_x {
        plan.emit(Opcode::Ldx, Operand::ZeroPage(TEMP_BASE));
    }
    plan
}

fn register_plans(input: &Product) -> Vec<Plan> {
    let mut result = Vec::new();
    if input.coefficient <= 1 {
        let (low, high) = if input.coefficient == 0 {
            (Operand::Immediate(0), Operand::Immediate(0))
        } else {
            (input.low.clone(), input.high.clone())
        };
        let mut plan = Plan::new("word-coefficient-registers");
        if let Some((add_low, add_high)) = &input.addend {
            if input.coefficient == 0 {
                plan.emit(Opcode::Lda, add_low.clone());
                plan.emit(Opcode::Ldx, add_high.clone());
            } else {
                plan.emit(Opcode::Lda, low);
                plan.implied(Opcode::Clc);
                plan.emit(Opcode::Adc, add_low.clone());
                plan.implied(Opcode::Tay);
                plan.emit(Opcode::Lda, high);
                plan.emit(Opcode::Adc, add_high.clone());
                plan.implied(Opcode::Tax);
                plan.implied(Opcode::Tya);
            }
        } else {
            plan.emit(Opcode::Lda, low);
            plan.emit(Opcode::Ldx, high);
        }
        result.push(plan);
    }
    if input.coefficient != 0 && input.coefficient & 255 == 0 && input.addend.is_none() {
        // Multiplication by 256*k discards the input high byte. Compute the
        // surviving byte using the existing bounded byte-coefficient search.
        for speed in [false, true] {
            let mut plan = Plan::new("word-high-coefficient");
            plan.emit(Opcode::Lda, input.low.clone());
            for step in coefficient_path((input.coefficient >> 8) as u8, &input.low, speed) {
                match step {
                    Step::Double => plan.emit(Opcode::Asl, Operand::Accumulator),
                    Step::Add => arithmetic(&mut plan, BinOp::Add, input.low.clone()),
                    Step::Subtract => arithmetic(&mut plan, BinOp::Sub, input.low.clone()),
                }
            }
            plan.implied(Opcode::Tax);
            plan.emit(Opcode::Lda, Operand::Immediate(0));
            result.push(plan);
        }
    }
    result
}

pub(super) fn alternatives(selector: &Selector<'_>) -> Vec<Plan> {
    let Some(root) = peel(selector, selector.function.return_value) else {
        return Vec::new();
    };
    let mut products = Vec::new();
    if let Some(input) = product(selector, root) {
        products.push(input);
    } else if let InstKind::Binary {
        op: BinOp::Add,
        lhs,
        rhs,
    } = selector.function.instructions[root].kind
    {
        for (mul, add) in [(lhs, rhs), (rhs, lhs)] {
            if let (Some(mut input), Some(low), Some(high)) = (
                product(selector, mul),
                selector.direct(add, 0),
                selector.direct(add, 1),
            ) {
                input.addend = Some((low, high));
                products.push(input);
            }
        }
    }
    let mut plans = Vec::new();
    for input in products {
        plans.extend(register_plans(&input));
        let mut memo = BTreeMap::new();
        for representative in [
            i32::from(input.coefficient),
            i32::from(input.coefficient as i16),
        ] {
            for chain in chains(representative, &input, &mut memo) {
                plans.push(emit_chain(&chain, &input));
            }
        }
    }
    prune(plans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(coefficient: u16) -> Product {
        Product {
            coefficient,
            low: Operand::ZeroPage(ARG_BASE),
            high: Operand::ZeroPage(ARG_BASE + 1),
            addend: None,
        }
    }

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
    fn bounded_chains_preserve_modular_coefficients_and_full_word_values() {
        let mut coefficients: Vec<_> = (0..=255u16).collect();
        coefficients.extend([256, 257, 511, 512, 1023, 32767, 32768, 32769, 65534, 65535]);
        let mut random = 0x81e5u16;
        for _ in 0..2048 {
            random = random.wrapping_mul(25173).wrapping_add(13849);
            coefficients.push(random);
        }
        let mut memo = BTreeMap::new();
        for coefficient in coefficients {
            let input = input(coefficient);
            for representative in [i32::from(coefficient), i32::from(coefficient as i16)] {
                for chain in chains(representative, &input, &mut memo) {
                    assert!(chain.steps.len() <= 32);
                    for original in [0u16, 1, 255, 256, 32767, 32768, 32769, 65535] {
                        let mut value = if chain.seed == Seed::Zero {
                            0
                        } else {
                            original
                        };
                        for step in &chain.steps {
                            value = match step {
                                Operation::Double => value.wrapping_mul(2),
                                Operation::Add => value.wrapping_add(original),
                                Operation::Subtract => value.wrapping_sub(original),
                            };
                        }
                        assert_eq!(value, original.wrapping_mul(coefficient));
                    }
                }
            }
        }
    }

    #[test]
    fn tile_multiply_add_reaches_handwritten_cost_without_a_special_coefficient() {
        let plans =
            select("uint16_t tile(uint8_t row, uint8_t col) { return (uint16_t)row * 28u + col; }");
        assert!(plans.iter().any(|plan| {
            let cost = machine::cost(&plan.nodes).unwrap();
            cost.bytes == 42 && cost.cycles == Some(76) && plan.scratch == 1
        })); // Caller adds RTS: 43 bytes, 82 cycles.
    }

    #[test]
    fn byte_truncations_block_word_product_fusion() {
        for source in [
            "uint16_t f(uint16_t x) { return (uint16_t)(uint8_t)(x * 257u); }",
            "uint16_t f(uint16_t x, uint8_t y) { return (uint16_t)(uint8_t)(x * 28u) + y; }",
        ] {
            assert!(select(source).is_empty());
        }
        // Truncation of the original input is represented exactly by direct().
        assert!(
            !select("uint16_t f(uint16_t x) { return (uint16_t)(uint8_t)x * 28u; }").is_empty()
        );
    }

    #[test]
    fn coefficients_confined_to_high_byte_have_register_only_candidates() {
        for coefficient in [256, 768, 65280] {
            let plans = select(&format!(
                "uint16_t f(uint16_t x) {{ return x * {coefficient}u; }}"
            ));
            assert!(plans.iter().any(|plan| plan.scratch == 0));
        }
    }
}
