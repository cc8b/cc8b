//! Target-independent local optimization for pure straight-line SSA.
//! Constant folding follows the evaluator's C16 rules; undefined signed
//! overflow/invalid shifts stay unfurled rather than acquiring invented values.
//! CSE shares identical typed expressions; DCE removes values not used by return.
use crate::ir::*;
use std::collections::HashMap;

mod comparisons;
mod induction;
mod loops;
mod ranges;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub before: usize,
    pub after: usize,
}

pub fn optimize(program: &mut Program) -> Stats {
    let mut total = Stats::default();
    for function in &mut program.functions {
        let stats = optimize_function_with_arrays(function, &program.arrays);
        total.before += stats.before;
        total.after += stats.after;
    }
    crate::pipeline::shake_arrays(program);
    total
}

pub fn optimize_function(function: &mut Function) -> Stats {
    optimize_function_with_arrays(function, &[])
}

fn optimize_function_with_arrays(function: &mut Function, arrays: &[Array]) -> Stats {
    let cfg_before = function.cfg.as_ref().map(|body| {
        body.blocks
            .iter()
            .map(|b| b.instructions.len())
            .sum::<usize>()
    });
    if let Some(body) = &mut function.cfg {
        crate::pipeline::optimize_body_with_arrays(body, arrays);
        let reduced = induction::reduce(body);
        let moved = loops::licm(body);
        if reduced != 0 || moved != 0 {
            crate::pipeline::optimize_body_with_arrays(body, arrays);
        }
        // Consume contract snapshots before flattening erases their identity.
        // The narrowed operations retain explicit conversions to the original
        // SSA result types, so callers, guards and other uses stay full width.
        let comparisons_narrowed = comparisons::narrow_body(body, arrays);
        if ranges::narrow_body(body, arrays) || comparisons_narrowed != 0 {
            crate::pipeline::optimize_body_with_arrays(body, arrays);
        }
        crate::pipeline::flatten(function);
        if let Some(body) = &function.cfg {
            return Stats {
                before: cfg_before.unwrap(),
                after: body.blocks.iter().map(|b| b.instructions.len()).sum(),
            };
        }
    }
    let before = function.instructions.len();
    fold_and_dce(function);
    ranges::narrow_scalar(function);
    narrow_low_byte_islands(function);
    fold_and_dce(function);
    Stats {
        before: cfg_before.unwrap_or(before),
        after: function.instructions.len(),
    }
}

fn fold_and_dce(function: &mut Function) {
    let before = function.instructions.len();
    let mut aliases = vec![0; before];
    let mut nodes: Vec<Instruction> = Vec::new();
    let mut constants: Vec<Option<u16>> = Vec::new();
    let mut expressions: HashMap<(Type, InstKind), ValueId> = HashMap::new();
    for inst in &function.instructions {
        let mut kind = inst.kind.remap(&aliases);
        if let InstKind::Cast(value) = kind {
            if nodes[value].ty == inst.ty {
                aliases[inst.dest] = value;
                continue;
            }
        }
        let folded = match kind {
            InstKind::Const(v) => Some(v & inst.ty.mask()),
            InstKind::Cast(value) => constants[value].map(|v| v & inst.ty.mask()),
            InstKind::Unary { op, value } => {
                constants[value].and_then(|v| eval_unary(op, inst.ty, v).ok())
            }
            InstKind::Binary { op, lhs, rhs } => constants[lhs]
                .zip(constants[rhs])
                .and_then(|(a, b)| eval_binary(op, inst.ty, a, b).ok()),
            InstKind::Param(_) => None,
        };
        if let Some(value) = folded {
            kind = InstKind::Const(value);
        }
        if let InstKind::Binary { op, lhs, rhs } = kind {
            if matches!(
                op,
                BinOp::Add | BinOp::Mul | BinOp::And | BinOp::Or | BinOp::Xor
            ) && lhs > rhs
            {
                kind = InstKind::Binary {
                    op,
                    lhs: rhs,
                    rhs: lhs,
                };
            }
        }
        let key = (inst.ty, kind.clone());
        if let Some(&existing) = expressions.get(&key) {
            aliases[inst.dest] = existing;
            continue;
        }
        let dest = nodes.len();
        nodes.push(Instruction {
            dest,
            ty: inst.ty,
            kind,
            span: inst.span,
        });
        constants.push(folded);
        expressions.insert(key, dest);
        aliases[inst.dest] = dest;
    }
    let result = aliases[function.return_value];
    let mut live = vec![false; nodes.len()];
    let mut work = vec![result];
    while let Some(id) = work.pop() {
        if live[id] {
            continue;
        }
        live[id] = true;
        work.extend(nodes[id].kind.operands());
    }
    let mut map = vec![0; nodes.len()];
    let mut output = Vec::new();
    for node in nodes {
        if !live[node.dest] {
            continue;
        }
        let dest = output.len();
        map[node.dest] = dest;
        output.push(Instruction {
            dest,
            ty: node.ty,
            kind: node.kind.remap(&map),
            span: node.span,
        });
    }
    function.return_value = map[result];
    function.instructions = output;
}

/// Only narrow pure operations when every live consumer discards the upper
/// byte. C source promotions still happen during lowering; this is a proven
/// demand-based optimization of their result, not a different integer model.
/// Parameters retain their declared ABI width. Both shifts are conservative:
/// right shifts can expose high bits, and counts keep their promoted width.
fn narrow_low_byte_islands(function: &mut Function) {
    let mut demand = vec![0u8; function.instructions.len()];
    demand[function.return_value] = function.return_type.bits();
    for node in function.instructions.iter().rev() {
        let bits = demand[node.dest];
        if bits == 0 {
            continue;
        }
        match node.kind {
            InstKind::Cast(v) => {
                let source_ty = function.value_type(v);
                // Pointer conversions require a complete address word, even if
                // a later integer consumer observes only the low byte. Keeping
                // just the pointer node wide would let its U16 input narrow to
                // U8, breaking both the type contract and address identity.
                let source_bits = if node.ty == Type::BytePtr || source_ty == Type::BytePtr {
                    source_ty.bits()
                } else {
                    bits.min(source_ty.bits())
                };
                demand[v] = demand[v].max(source_bits);
            }
            InstKind::Unary { value, .. } => demand[value] = demand[value].max(bits),
            InstKind::Binary { op, lhs, rhs } => {
                let (left, right) = if matches!(op, BinOp::Shl | BinOp::Shr) {
                    (
                        function.value_type(lhs).bits(),
                        function.value_type(rhs).bits(),
                    )
                } else {
                    (bits, bits)
                };
                demand[lhs] = demand[lhs].max(left);
                demand[rhs] = demand[rhs].max(right);
            }
            _ => {}
        }
    }
    // Preserve pointer type boundaries until target lowering erases the
    // representation-only addrof/toptr conversions. They are never byte ints.
    let old_pointer_types: Vec<_> = function
        .instructions
        .iter()
        .map(|node| node.ty == Type::BytePtr)
        .collect();
    let old = std::mem::take(&mut function.instructions);
    let mut map = vec![0; old.len()];
    for node in old {
        let narrow = node.ty.bits() == 16
            && node.ty != Type::BytePtr
            && !matches!(node.kind, InstKind::Cast(source) if old_pointer_types[source])
            && demand[node.dest] <= 8
            && !matches!(
                node.kind,
                InstKind::Param(_)
                    | InstKind::Binary {
                        op: BinOp::Shl | BinOp::Shr,
                        ..
                    }
            );
        let ty = if narrow { Type::U8 } else { node.ty };
        let mut kind = node.kind.remap(&map);
        if narrow {
            let mut byte_cast = |value: ValueId| {
                if function.instructions[value].ty == Type::U8 {
                    value
                } else {
                    let dest = function.instructions.len();
                    function.instructions.push(Instruction {
                        dest,
                        ty: Type::U8,
                        kind: InstKind::Cast(value),
                        span: node.span,
                    });
                    dest
                }
            };
            kind = match kind {
                InstKind::Const(value) => InstKind::Const(value & 255),
                InstKind::Unary { op, value } => InstKind::Unary {
                    op,
                    value: byte_cast(value),
                },
                InstKind::Binary { op, lhs, rhs } => InstKind::Binary {
                    op,
                    lhs: byte_cast(lhs),
                    rhs: byte_cast(rhs),
                },
                other => other,
            };
        }
        let dest = function.instructions.len();
        map[node.dest] = dest;
        function.instructions.push(Instruction {
            dest,
            ty,
            kind,
            span: node.span,
        });
    }
    function.return_value = map[function.return_value];
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;
    #[test]
    fn folds_constants_removes_dead_stores_and_renumbers() {
        let mut p = parser::parse(
            "uint8_t f(uint8_t unused){uint16_t dead=1234u; uint8_t x=4; x=9; return (x+3)*2;}",
        )
        .unwrap();
        let stats = optimize(&mut p);
        assert!(stats.after < stats.before);
        let f = &p.functions[0];
        assert_eq!(f.instructions.len(), 1);
        assert_eq!(evaluate(f, &[17]).unwrap(), 24);
        assert_eq!(f.instructions[0].dest, 0);
        assert_eq!(f.return_value, 0);
    }
    #[test]
    fn shares_commutative_expressions_without_changing_promotions() {
        let mut p = parser::parse(
            "uint16_t f(uint8_t a,uint8_t b){uint16_t x=a+b;uint16_t y=b+a;return x^y;}",
        )
        .unwrap();
        optimize(&mut p);
        assert_eq!(
            p.functions[0]
                .instructions
                .iter()
                .filter(|i| matches!(i.kind, InstKind::Binary { op: BinOp::Add, .. }))
                .count(),
            1
        );
        assert_eq!(evaluate(&p.functions[0], &[250, 250]).unwrap(), 0);
    }
    #[test]
    fn optimized_and_original_agree_for_all_byte_pairs() {
        let original = parser::parse(
            "uint8_t f(uint8_t a,uint8_t b){uint16_t dead=65535u;uint16_t n=a+b;return (n>>1) ^ (a&b);}",
        )
        .unwrap();
        let mut optimized = original.clone();
        optimize(&mut optimized);
        for a in 0..=255 {
            for b in 0..=255 {
                assert_eq!(
                    evaluate(&original.functions[0], &[a, b]),
                    evaluate(&optimized.functions[0], &[a, b])
                );
            }
        }
    }
    #[test]
    fn unsigned_boundaries_and_signed_defined_domain_are_preserved() {
        let original=parser::parse("uint16_t f(uint16_t a,uint16_t b){uint16_t x=a*3u+b;return (x>>4)^(a<<1);} int g(int x){return (x+10)>>2;}").unwrap();
        let mut optimized = original.clone();
        optimize(&mut optimized);
        for a in [0, 1, 255, 256, 32767, 32768, 65534, 65535] {
            for b in [0, 1, 32767, 65535] {
                assert_eq!(
                    evaluate(&original.functions[0], &[a, b]),
                    evaluate(&optimized.functions[0], &[a, b])
                );
            }
            assert_eq!(
                evaluate(&original.functions[1], &[a]),
                evaluate(&optimized.functions[1], &[a])
            );
        }
    }
    #[test]
    fn byte_demand_narrows_arithmetic_but_not_right_shift_inputs() {
        let original=parser::parse("uint8_t add(uint8_t a,uint8_t b){return a+b;} uint8_t mean(uint8_t a,uint8_t b){return (a+b)>>1;} uint8_t low(uint16_t a,uint16_t b){return a*b;}").unwrap();
        let mut p = original.clone();
        optimize(&mut p);
        assert!(
            p.functions[0]
                .instructions
                .iter()
                .any(|i| i.ty == Type::U8
                    && matches!(i.kind, InstKind::Binary { op: BinOp::Add, .. }))
        );
        assert!(p.functions[1].instructions.iter().any(
            |i| i.ty == Type::I16 && matches!(i.kind, InstKind::Binary { op: BinOp::Add, .. })
        ));
        assert_eq!(p.functions[2].params[0].ty, Type::U16);
        for a in 0..=255 {
            for b in 0..=255 {
                assert_eq!(
                    evaluate(&original.functions[0], &[a, b]),
                    evaluate(&p.functions[0], &[a, b])
                );
                assert_eq!(
                    evaluate(&original.functions[1], &[a, b]),
                    evaluate(&p.functions[1], &[a, b])
                );
            }
        }
        for a in [0, 255, 256, 32767, 65535] {
            for b in [0, 255, 256, 32767, 65535] {
                assert_eq!(
                    evaluate(&original.functions[2], &[a, b]),
                    evaluate(&p.functions[2], &[a, b])
                );
            }
        }
    }
    #[test]
    fn narrowing_does_not_change_other_users_of_high_bits() {
        let original = parser::parse(
            "uint16_t f(uint8_t a,uint8_t b){uint16_t x=a+b;uint8_t low=x;return (x>>1)+low;}",
        )
        .unwrap();
        let mut p = original.clone();
        optimize(&mut p);
        for a in 0..=255 {
            for b in 0..=255 {
                assert_eq!(
                    evaluate(&original.functions[0], &[a, b]),
                    evaluate(&p.functions[0], &[a, b])
                );
            }
        }
    }
}
