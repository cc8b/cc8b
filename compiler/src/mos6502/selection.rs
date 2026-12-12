//! Bounded instruction selection for pure scalar expression trees.
//!
//! Every plan is correct by construction, rather than admitted by random tests.
//! Low-byte arithmetic uses the homomorphism Z/(2^16) -> Z/(2^8). A right
//! shift crosses that boundary only when its operand is proven in 0..=255.
//! The search retains a small beam of alternative evaluation orders and searches
//! all 256 coefficients for byte multiplication. It is not a superoptimizer.
use super::{width, ARG_BASE, TEMP_BASE};
use crate::ir::{BinOp, Function, InstKind, Type, UnaryOp, ValueId};
use crate::machine::{self, Instruction, Node, Opcode, Operand};
use std::collections::BTreeMap;

mod word_multiply;
mod word_product;
mod word_shift;

const MAX_VALUES: usize = 96;
const MAX_DEPTH: u8 = 16;
const MAX_PLANS: usize = 4;
const MAX_INSTRUCTIONS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Plan {
    pub nodes: Vec<Node>,
    pub scratch: u16,
    pub name: &'static str,
}

impl Plan {
    fn new(name: &'static str) -> Self {
        Self {
            nodes: Vec::new(),
            scratch: 0,
            name,
        }
    }
    fn emit(&mut self, opcode: Opcode, operand: Operand) {
        self.nodes
            .push(Node::Instruction(Instruction { opcode, operand }));
    }
    fn implied(&mut self, opcode: Opcode) {
        self.emit(opcode, Operand::Implied);
    }
    fn append(&mut self, other: &Self) {
        // Memoized expression plans can appear more than once in a larger
        // tree. Give each appended fragment fresh local branch labels rather
        // than treating an SSA value as a unique runtime code occurrence.
        let labels: BTreeMap<_, _> = other
            .nodes
            .iter()
            .filter_map(|node| match node {
                Node::Label(label) => Some(label),
                _ => None,
            })
            .enumerate()
            .map(|(index, label)| {
                (
                    label.clone(),
                    format!("@byte_fragment_{}_{}", self.nodes.len(), index),
                )
            })
            .collect();
        self.nodes
            .extend(other.nodes.iter().cloned().map(|mut node| {
                match &mut node {
                    Node::Label(label) => *label = labels[label].clone(),
                    Node::Instruction(Instruction {
                        operand: Operand::Label(label),
                        ..
                    }) => {
                        if let Some(replacement) = labels.get(label) {
                            *label = replacement.clone();
                        }
                    }
                    _ => {}
                }
                node
            }));
        self.scratch = self.scratch.max(other.scratch);
    }
    fn spill(&mut self, depth: u8) {
        self.emit(Opcode::Sta, Operand::ZeroPage(TEMP_BASE + depth));
        self.scratch = self.scratch.max(u16::from(depth) + 1);
    }
}

fn rank(plan: &Plan) -> (u32, u32, u16) {
    let cost = machine::cost(&plan.nodes).expect("selector emits valid instruction modes");
    (cost.bytes, cost.cycles.unwrap_or(u32::MAX), plan.scratch)
}

fn prune(mut plans: Vec<Plan>) -> Vec<Plan> {
    plans.retain(|plan| plan.nodes.len() <= MAX_INSTRUCTIONS);
    plans.sort_by_key(rank); // Stable ties preserve deterministic construction order.
    let mut kept: Vec<Plan> = Vec::new();
    // Preserve candidates for both objectives. This is a bounded beam, not an
    // exhaustive proof of optimality: at most two winners per cost ordering,
    // then remaining byte-ranked plans fill slots shared by both orderings.
    let mut speed = plans.clone();
    speed.sort_by_key(|plan| {
        let (bytes, cycles, scratch) = rank(plan);
        (cycles, bytes, scratch)
    });
    let candidates = plans
        .iter()
        .take(2)
        .chain(speed.iter().take(2))
        .chain(plans.iter());
    for plan in candidates {
        if !kept.iter().any(|prior| prior.nodes == plan.nodes) {
            kept.push(plan.clone());
            if kept.len() == MAX_PLANS {
                break;
            }
        }
    }
    kept.sort_by_key(rank);
    kept
}

struct Selector<'a> {
    function: &'a Function,
    arguments: Vec<u8>,
    byte_values: Vec<bool>,
    memo: BTreeMap<(ValueId, u8), Vec<Plan>>,
    coefficients: BTreeMap<(u8, bool, bool), Vec<Step>>,
}

impl Selector<'_> {
    fn constant(&self, value: ValueId) -> Option<u16> {
        let inst = &self.function.instructions[value];
        match inst.kind {
            InstKind::Const(value) => Some(value & inst.ty.mask()),
            InstKind::Cast(source) => Some(self.constant(source)? & inst.ty.mask()),
            _ => None,
        }
    }

    // Exact byte of a parameter/constant, including zero-extending byte casts.
    fn direct(&self, value: ValueId, byte: usize) -> Option<Operand> {
        let inst = &self.function.instructions[value];
        if byte >= width(inst.ty) {
            return Some(Operand::Immediate(0));
        }
        match inst.kind {
            InstKind::Param(index) => {
                Some(Operand::ZeroPage(*self.arguments.get(index)? + byte as u8))
            }
            InstKind::Const(value) => Some(Operand::Immediate((value >> (8 * byte)) as u8)),
            InstKind::Cast(source) => self.direct(source, byte),
            _ => None,
        }
    }

    fn known_byte(&self, value: ValueId) -> bool {
        self.byte_values[value]
    }

    fn byte(&mut self, value: ValueId, depth: u8) -> Vec<Plan> {
        if depth >= MAX_DEPTH {
            return Vec::new();
        }
        if let Some(plans) = self.memo.get(&(value, depth)) {
            return plans.clone();
        }
        let mut plans = Vec::new();
        if let Some(operand) = self.direct(value, 0) {
            let mut plan = Plan::new("byte-accumulator");
            plan.emit(Opcode::Lda, operand);
            plans.push(plan);
        } else {
            match self.function.instructions[value].kind {
                InstKind::Cast(source) => plans = self.byte(source, depth),
                InstKind::Unary { op, value } => {
                    for mut plan in self.byte(value, depth) {
                        plan.emit(Opcode::Eor, Operand::Immediate(255));
                        if op == UnaryOp::Neg {
                            plan.implied(Opcode::Clc);
                            plan.emit(Opcode::Adc, Operand::Immediate(1));
                        }
                        plans.push(plan);
                    }
                }
                InstKind::Binary { op, lhs, rhs } => match op {
                    BinOp::Add | BinOp::Sub | BinOp::And | BinOp::Or | BinOp::Xor => {
                        plans.extend(self.binary(op, lhs, rhs, depth));
                        if op != BinOp::Sub {
                            plans.extend(self.binary(op, rhs, lhs, depth));
                        }
                    }
                    BinOp::Shl | BinOp::Shr => {
                        if let Some(count) = self.constant(rhs).filter(|count| *count < 16) {
                            if op == BinOp::Shl || self.known_byte(lhs) {
                                if count >= 8 {
                                    let mut plan = Plan::new("byte-constant-shift");
                                    plan.emit(Opcode::Lda, Operand::Immediate(0));
                                    plans.push(plan);
                                } else {
                                    for mut plan in self.byte(lhs, depth) {
                                        for _ in 0..count {
                                            plan.emit(
                                                if op == BinOp::Shl {
                                                    Opcode::Asl
                                                } else {
                                                    Opcode::Lsr
                                                },
                                                Operand::Accumulator,
                                            );
                                        }
                                        plan.name = "byte-constant-shift";
                                        plans.push(plan);
                                    }
                                }
                            }
                        } else if self.constant(rhs).is_none()
                            && self.function.instructions[value].ty == Type::U8
                            && (op == BinOp::Shl || self.known_byte(lhs))
                        {
                            // This is a genuine U8 IR operation, whose defined
                            // counts are 0..7. A word operation is not silently
                            // narrowed here: range analysis must first retain
                            // its source semantics through explicit casts.
                            if let Some(count) = self.direct(rhs, 0) {
                                for mut plan in self.byte(lhs, depth) {
                                    let top = format!("@byte_shift_{value}_{depth}");
                                    let done = format!("@byte_shift_done_{value}_{depth}");
                                    plan.emit(Opcode::Ldx, count.clone());
                                    plan.emit(Opcode::Beq, Operand::Label(done.clone()));
                                    plan.nodes.push(Node::Label(top.clone()));
                                    plan.emit(
                                        if op == BinOp::Shl {
                                            Opcode::Asl
                                        } else {
                                            Opcode::Lsr
                                        },
                                        Operand::Accumulator,
                                    );
                                    plan.implied(Opcode::Dex);
                                    plan.emit(Opcode::Bne, Operand::Label(top));
                                    plan.nodes.push(Node::Label(done));
                                    plan.name = "byte-variable-shift";
                                    plans.push(plan);
                                }
                            }
                        }
                    }
                    BinOp::Mul => {
                        if let Some(constant) = self.constant(rhs) {
                            plans.extend(self.multiply(lhs, constant as u8, depth));
                        }
                        if let Some(constant) = self.constant(lhs) {
                            plans.extend(self.multiply(rhs, constant as u8, depth));
                        }
                    }
                },
                _ => {}
            }
        }
        let plans = prune(plans);
        self.memo.insert((value, depth), plans.clone());
        plans
    }

    fn binary(&mut self, op: BinOp, lhs: ValueId, rhs: ValueId, depth: u8) -> Vec<Plan> {
        let mut plans = Vec::new();
        if let Some(operand) = self.direct(rhs, 0) {
            for mut plan in self.byte(lhs, depth) {
                arithmetic(&mut plan, op, operand.clone());
                plans.push(plan);
            }
        }
        // The right value is protected while the left tree uses deeper slots.
        // Both orders are considered for commutative operations by the caller.
        for right in self.byte(rhs, depth) {
            for left in self.byte(lhs, depth + 1) {
                let mut plan = right.clone();
                plan.spill(depth);
                plan.append(&left);
                arithmetic(&mut plan, op, Operand::ZeroPage(TEMP_BASE + depth));
                plans.push(plan);
            }
        }
        prune(plans)
    }

    fn multiply(&mut self, value: ValueId, coefficient: u8, depth: u8) -> Vec<Plan> {
        if coefficient == 0 {
            let mut plan = Plan::new("byte-coefficient-search");
            plan.emit(Opcode::Lda, Operand::Immediate(0));
            return vec![plan];
        }
        let mut plans = Vec::new();
        for mut base in self.byte(value, depth) {
            let original = if let Some(operand) = self.direct(value, 0) {
                operand
            } else {
                base.spill(depth);
                Operand::ZeroPage(TEMP_BASE + depth)
            };
            // Search both byte-first and cycle-first paths. Different memory
            // modes can change their ordering; identical plans are deduplicated.
            for speed_first in [false, true] {
                let mut plan = base.clone();
                let key = (
                    coefficient,
                    matches!(original, Operand::Immediate(_)),
                    speed_first,
                );
                let path = self
                    .coefficients
                    .entry(key)
                    .or_insert_with(|| coefficient_path(coefficient, &original, speed_first));
                for step in path.iter() {
                    match step {
                        Step::Double => plan.emit(Opcode::Asl, Operand::Accumulator),
                        Step::Add => arithmetic(&mut plan, BinOp::Add, original.clone()),
                        Step::Subtract => arithmetic(&mut plan, BinOp::Sub, original.clone()),
                    }
                }
                plan.name = "byte-coefficient-search";
                plans.push(plan);
            }
        }
        prune(plans)
    }

    fn word_arithmetic(&self) -> Option<Plan> {
        let mut value = self.function.return_value;
        while let InstKind::Cast(source) = self.function.instructions[value].kind {
            if width(self.function.value_type(source)) != 2 {
                return None;
            }
            value = source;
        }
        let InstKind::Binary { op, lhs, rhs } = self.function.instructions[value].kind else {
            return None;
        };
        if width(self.function.value_type(value)) != 2
            || !matches!(
                op,
                BinOp::Add | BinOp::Sub | BinOp::And | BinOp::Or | BinOp::Xor
            )
        {
            return None;
        }
        let mut plan = Plan::new("word-registers");
        plan.emit(Opcode::Lda, self.direct(lhs, 0)?);
        arithmetic(&mut plan, op, self.direct(rhs, 0)?);
        plan.implied(Opcode::Tay);
        plan.emit(Opcode::Lda, self.direct(lhs, 1)?);
        // Carry/borrow from the low byte must survive the high-byte operation.
        plan.emit(binary_opcode(op), self.direct(rhs, 1)?);
        plan.implied(Opcode::Tax);
        plan.implied(Opcode::Tya);
        Some(plan)
    }
}

fn binary_opcode(op: BinOp) -> Opcode {
    match op {
        BinOp::Add => Opcode::Adc,
        BinOp::Sub => Opcode::Sbc,
        BinOp::And => Opcode::And,
        BinOp::Or => Opcode::Ora,
        BinOp::Xor => Opcode::Eor,
        _ => unreachable!(),
    }
}
fn arithmetic(plan: &mut Plan, op: BinOp, operand: Operand) {
    if op == BinOp::Add {
        plan.implied(Opcode::Clc);
    }
    if op == BinOp::Sub {
        plan.implied(Opcode::Sec);
    }
    plan.emit(binary_opcode(op), operand);
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Double,
    Add,
    Subtract,
}

// Dijkstra over the finite coefficient ring. A state c means A == c*x (mod
// 256). The only transitions are doubling and adding/subtracting original x;
// each emitted transition preserves that invariant for every possible byte.
fn coefficient_path(target: u8, original: &Operand, speed_first: bool) -> Vec<Step> {
    let mut distance = [(u32::MAX, u32::MAX); 256];
    let mut prior: [Option<(u8, Step)>; 256] = [None; 256];
    let mut visited = [false; 256];
    distance[1] = (0, 0);
    let memory_cycle = if matches!(original, Operand::Immediate(_)) {
        2
    } else {
        3
    };
    for _ in 0..256 {
        let Some(current) = (0..256)
            .filter(|i| !visited[*i])
            .min_by_key(|i| distance[*i])
        else {
            break;
        };
        if distance[current].0 == u32::MAX || current == usize::from(target) {
            break;
        }
        visited[current] = true;
        for (next, step, bytes, cycles) in [
            (((current * 2) & 255), Step::Double, 1, 2),
            (((current + 1) & 255), Step::Add, 3, 2 + memory_cycle),
            (((current + 255) & 255), Step::Subtract, 3, 2 + memory_cycle),
        ] {
            let edge = if speed_first {
                (cycles, bytes)
            } else {
                (bytes, cycles)
            };
            let candidate = (distance[current].0 + edge.0, distance[current].1 + edge.1);
            if candidate < distance[next] {
                distance[next] = candidate;
                prior[next] = Some((current as u8, step));
            }
        }
    }
    let mut result = Vec::new();
    let mut current = target;
    while current != 1 {
        let (previous, step) = prior[usize::from(current)].expect("all coefficients are reachable");
        result.push(step);
        current = previous;
    }
    result.reverse();
    result
}

pub(super) fn alternatives(function: &Function) -> Vec<Plan> {
    if function.instructions.len() > MAX_VALUES {
        return Vec::new();
    }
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
    // Compute the proof once per SSA value; recursive inspection would expand
    // exponentially on a small DAG with repeated shared AND/OR/XOR operands.
    let mut byte_values = Vec::with_capacity(function.instructions.len());
    for inst in &function.instructions {
        let known = inst.ty == Type::U8
            || match inst.kind {
                InstKind::Const(value) => value <= 255,
                InstKind::Cast(source) => byte_values[source],
                InstKind::Binary {
                    op: BinOp::Shr,
                    lhs,
                    ..
                } => byte_values[lhs],
                InstKind::Binary {
                    op: BinOp::And,
                    lhs,
                    rhs,
                } => byte_values[lhs] || byte_values[rhs],
                InstKind::Binary {
                    op: BinOp::Or | BinOp::Xor,
                    lhs,
                    rhs,
                } => byte_values[lhs] && byte_values[rhs],
                _ => false,
            };
        byte_values.push(known);
    }
    let mut selector = Selector {
        function,
        arguments,
        byte_values,
        memo: BTreeMap::new(),
        coefficients: BTreeMap::new(),
    };
    if function.return_type == Type::U8 {
        selector.byte(function.return_value, 0)
    } else {
        let mut plans: Vec<_> = selector.word_arithmetic().into_iter().collect();
        plans.extend(word_shift::alternatives(&selector));
        plans.extend(word_multiply::alternatives(&selector));
        plans.extend(word_product::alternatives(&selector));
        if matches!(function.return_type, Type::U16 | Type::I16)
            && selector.known_byte(function.return_value)
        {
            // A proven byte-valued result has the same low byte as this
            // accumulator computation and an identically zero high byte. In
            // particular, a range-narrowed U8 operation widened back to its
            // original word type can use the byte plans without changing the
            // parameter ABI or trusting facts erased during CFG flattening.
            // byte() still refuses high-bit-sensitive shifts across a cast.
            for mut plan in selector.byte(function.return_value, 0) {
                plan.emit(Opcode::Ldx, Operand::Immediate(0));
                plan.name = "byte-zero-extend";
                plans.push(plan);
            }
        }
        plans
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_variable_byte_shifts_return_a_word_without_scratch() {
        for (operator, limit, count_type) in [
            (">>", 256, "uint8_t"),
            (">>", 256, "uint16_t"),
            ("<<", 2, "uint8_t"),
        ] {
            let source = format!(
                "uint16_t f(uint16_t x,{count_type} n){{
                    /*@ assume(x < {limit}u); @*/
                    /*@ assume(n < 8u); @*/ return x {operator} n;
                }}"
            );
            let program = crate::compile(&source, true).unwrap();
            let output = super::super::emit_program(&program).unwrap();
            let stats = &output.functions[0];
            assert_eq!(stats.selection_name, "byte-zero-extend", "{source}");
            assert_eq!(stats.code_bytes, 13);
            assert_eq!(stats.scratch_bytes, 0);
            assert_eq!(stats.cycles, None);
            assert_eq!(
                stats.argument_bytes,
                if count_type == "uint8_t" { 3 } else { 4 }
            );
            assert!(output.assembly.contains("ldx $22"));
            assert!(output.assembly.contains("beq @byte_shift_done_"));
            for x in 0..limit {
                for n in 0..8 {
                    let expected = if operator == ">>" { x >> n } else { x << n };
                    assert_eq!(
                        crate::ir::evaluate(&program.functions[0], &[x, n]).unwrap(),
                        expected
                    );
                }
            }
        }
        // A promoted word operation still permits counts 8..15. Without a
        // range rewrite, this selector must not assume the byte-operation rule.
        let program = crate::compile(
            "uint16_t f(uint16_t x,uint8_t n){
                /*@ assume(x < 256u); @*/ return x >> n;
            }",
            true,
        )
        .unwrap();
        assert!(alternatives(&program.functions[0])
            .iter()
            .all(|p| p.name != "byte-zero-extend"));
    }

    #[test]
    fn appended_memoized_branch_fragments_receive_distinct_labels() {
        let mut fragment = Plan::new("test-loop");
        fragment.emit(Opcode::Lda, Operand::ZeroPage(ARG_BASE));
        fragment.nodes.push(Node::Label("@loop".into()));
        fragment.implied(Opcode::Dex);
        fragment.emit(Opcode::Bne, Operand::Label("@loop".into()));
        let mut pair = fragment.clone();
        pair.append(&fragment);
        let mut repeated = pair.clone();
        repeated.append(&pair);
        let labels: Vec<_> = repeated
            .nodes
            .iter()
            .filter_map(|node| match node {
                Node::Label(label) => Some(label),
                _ => None,
            })
            .collect();
        assert_eq!(labels.len(), 4);
        let unique: std::collections::BTreeSet<_> = labels.iter().copied().collect();
        assert_eq!(unique.len(), labels.len());
        for node in &repeated.nodes {
            if let Node::Instruction(Instruction {
                operand: Operand::Label(label),
                ..
            }) = node
            {
                assert!(unique.contains(label));
            }
        }
    }

    #[test]
    fn byte_expression_word_returns_zero_extend_without_changing_arguments() {
        for return_type in ["uint16_t", "int16_t"] {
            let program = crate::compile(
                &format!("{return_type} f(uint16_t x){{return (uint8_t)(x*3u);}}"),
                true,
            )
            .unwrap();
            let output = super::super::emit_program(&program).unwrap();
            let stats = &output.functions[0];
            assert_eq!(stats.selection_name, "byte-zero-extend");
            assert_eq!(stats.argument_bytes, 2);
            assert_eq!(stats.scratch_bytes, 0);
            assert_eq!(stats.code_bytes, 9);
            assert_eq!(stats.cycles, Some(18));
            assert!(output.assembly.contains("lda $20"));
            assert!(output.assembly.contains("ldx #$00"));
            assert!(!output.assembly.contains("$21"));
            assert!(!output.assembly.contains("sta "));
        }
    }

    #[test]
    fn word_return_byte_selection_retains_width_and_shift_barriers() {
        for source in [
            "uint16_t f(uint16_t x){return x*3u;}",
            "uint16_t f(uint8_t x,uint8_t y){return (uint16_t)x+y;}",
            "uint16_t f(uint8_t x){return (uint16_t)x-1u;}",
            "int16_t f(uint8_t x){return ~x;}",
            "uint16_t f(uint16_t x){return (uint8_t)(x>>1);}",
        ] {
            let program = crate::compile(source, true).unwrap();
            assert!(
                alternatives(&program.functions[0])
                    .iter()
                    .all(|plan| plan.name != "byte-zero-extend"),
                "{source}"
            );
        }
        for source in [
            "uint16_t f(uint16_t x){return (uint8_t)x>>1;}",
            "uint16_t f(uint16_t x){return x&255u;}",
            "uint16_t f(uint16_t x){return (uint8_t)(x-1u);}",
        ] {
            let program = crate::compile(source, true).unwrap();
            assert!(
                alternatives(&program.functions[0])
                    .iter()
                    .any(|plan| plan.name == "byte-zero-extend"),
                "{source}"
            );
        }
    }

    #[test]
    fn coefficient_search_preserves_every_byte_for_every_coefficient() {
        for speed in [false, true] {
            for coefficient in 1..=255u8 {
                let path = coefficient_path(coefficient, &Operand::ZeroPage(ARG_BASE), speed);
                for input in 0..=255u8 {
                    let mut value = input;
                    for step in &path {
                        value = match step {
                            Step::Double => value.wrapping_mul(2),
                            Step::Add => value.wrapping_add(input),
                            Step::Subtract => value.wrapping_sub(input),
                        };
                    }
                    assert_eq!(value, input.wrapping_mul(coefficient));
                }
            }
        }
    }
}
