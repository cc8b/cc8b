//! Conservative bounds on unsigned value bit patterns for address selection.
//! A signed negative is a large bit pattern, never a small positive index.
//! These facts only choose addressing modes; they do not rewrite shared values,
//! remove observable loads, or assume an initializer survives a loop/store.
use crate::cfg::{Body, Inst};
use crate::ir::{BinOp, InstKind, Type};
use std::collections::VecDeque;

pub(super) fn maxima(body: &Body) -> Vec<u16> {
    let mut upper: Vec<_> = body.value_types.iter().map(|ty| ty.mask()).collect();
    let mut definitions = vec![None; upper.len()];
    let mut users = vec![Vec::new(); upper.len()];
    let mut constants = vec![None; upper.len()];
    for inst in body.blocks.iter().flat_map(|b| &b.instructions) {
        if let Some(dest) = inst.dest() {
            definitions[dest] = Some(inst);
            for operand in inst.operands() {
                users[operand].push(dest);
            }
            if let Inst::Value(value) = inst {
                if let InstKind::Const(value) = value.kind {
                    constants[dest] = Some(value & body.value_types[dest].mask());
                }
            }
        }
    }
    // A dependency worklist handles non-topological block/value numbering.
    // Facts begin at the type maximum and only tighten. Local loads deliberately
    // stay at their type maximum: mutable storage is not an SSA dependency.
    let mut work: VecDeque<_> = (0..upper.len()).collect();
    let mut queued = vec![true; upper.len()];
    while let Some(dest) = work.pop_front() {
        queued[dest] = false;
        let Some(inst) = definitions[dest] else {
            continue;
        };
        let mask = body.value_types[dest].mask();
        let bound = match inst {
            Inst::Compare { .. } => 1,
            Inst::Refine {
                value, constraint, ..
            } => upper[*value].min(constraint.max_bound()).min(mask),
            Inst::Value(value) => match value.kind {
                InstKind::Const(value) => value & mask,
                // Casts preserve the low bits, including signed/unsigned casts.
                // Truncation cannot make the unsigned pattern exceed its input.
                InstKind::Cast(source) => upper[source].min(mask),
                InstKind::Binary { op, lhs, rhs } => {
                    let a = u32::from(upper[lhs]);
                    let b = u32::from(upper[rhs]);
                    match op {
                        BinOp::And => upper[lhs].min(upper[rhs]),
                        BinOp::Add if a + b <= u32::from(mask) => (a + b) as u16,
                        BinOp::Mul if a * b <= u32::from(mask) => (a * b) as u16,
                        BinOp::Shl => constants[rhs]
                            .filter(|count| *count < value.ty.bits() as u16)
                            .and_then(|count| a.checked_shl(count.into()))
                            .filter(|bound| *bound <= u32::from(mask))
                            .map_or(mask, |bound| bound as u16),
                        BinOp::Shr if value.ty != Type::I16 || upper[lhs] < 0x8000 => {
                            // For arithmetic right shift this rule needs a
                            // nonnegative source. Unknown valid counts may be 0.
                            constants[rhs]
                                .filter(|count| *count < value.ty.bits() as u16)
                                .map_or(upper[lhs], |count| upper[lhs] >> count)
                        }
                        _ => mask,
                    }
                }
                _ => mask,
            },
            _ => mask,
        };
        if bound < upper[dest] {
            upper[dest] = bound;
            for &user in &users[dest] {
                if !queued[user] {
                    queued[user] = true;
                    work.push_back(user);
                }
            }
        }
    }
    upper
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cfg, compile, ir};

    #[test]
    fn refinements_tighten_only_the_new_value_and_preserve_source_bounds() {
        let span = crate::Span::default();
        let constraint = |intervals, known_zero| cfg::ValueConstraint {
            intervals,
            known_zero,
            known_one: 0,
        };
        let value = |dest, kind| {
            Inst::Value(ir::Instruction {
                dest,
                ty: Type::U16,
                kind,
                span,
            })
        };
        let body = Body {
            locals: vec![],
            value_types: vec![Type::U16; 7],
            entry: 0,
            blocks: vec![cfg::Block {
                instructions: vec![
                    value(0, InstKind::Param(0)),
                    Inst::Refine {
                        dest: 1,
                        value: 0,
                        constraint: constraint(vec![(0, 511)], 0xff00),
                        span,
                    },
                    Inst::Refine {
                        dest: 2,
                        value: 1,
                        constraint: constraint(vec![(0, 127)], 0),
                        span,
                    },
                    Inst::Refine {
                        dest: 3,
                        value: 0,
                        constraint: constraint(vec![(0, 127), (0xff00, 0xffff)], 0),
                        span,
                    },
                    value(4, InstKind::Const(31)),
                    value(
                        5,
                        InstKind::Binary {
                            op: BinOp::And,
                            lhs: 0,
                            rhs: 4,
                        },
                    ),
                    Inst::Refine {
                        dest: 6,
                        value: 5,
                        constraint: constraint(vec![(0, 1023)], 0),
                        span,
                    },
                ],
                terminator: cfg::Terminator::Return(6),
            }],
        };
        assert_eq!(maxima(&body), vec![65535, 255, 127, 65535, 31, 31, 31]);
    }

    fn result_bound(source: &str) -> (ir::Program, u16) {
        let program = compile(source, true).unwrap();
        let function = &program.functions[0];
        let body = Body::from_function(function);
        let cfg::Terminator::Return(result) = body.blocks[0].terminator else {
            panic!()
        };
        let bound = maxima(&body)[result];
        (program, bound)
    }

    #[test]
    fn unsigned_pattern_bounds_cover_exhaustive_byte_pairs() {
        for (expression, expected_bound) in [
            ("(uint16_t)a", 255),
            ("a & 31u", 31),
            ("(a & 7u) + (b & 15u)", 22),
            ("(a & 7u) * (b & 15u)", 105),
            ("(a & 31u) << 2", 124),
            ("(uint16_t)a >> 1", 127),
            ("a < b", 1),
        ] {
            let source = format!(
                "#include <stdint.h>\nuint16_t f(uint8_t a,uint8_t b){{return {expression};}}"
            );
            let (program, bound) = result_bound(&source);
            assert_eq!(bound, expected_bound, "{expression}");
            for a in 0..=255 {
                for b in 0..=255 {
                    let result = ir::evaluate_program(&program, "f", &[a, b]).unwrap();
                    assert!(
                        result <= bound,
                        "{expression}: {a},{b} => {result}, bound {bound}"
                    );
                }
            }
        }
    }

    #[test]
    fn signed_negatives_wrap_and_unknown_operations_never_get_small_bounds() {
        for expression in ["i", "i >> 8", "-i", "i | 127", "i ^ 255"] {
            let (program, bound) = result_bound(&format!(
                "#include <stdint.h>\nuint16_t f(int16_t i){{return (uint16_t)({expression});}}"
            ));
            assert_eq!(bound, 65535, "{expression}");
            for value in [0, 1, 127, 255, 256, 32767, 32768, 32769, 65535] {
                if let Ok(result) = ir::evaluate_program(&program, "f", &[value]) {
                    assert!(result <= bound);
                }
            }
        }
        for expression in ["i+1u", "i*2u", "i<<1", "i-1u"] {
            let (_, bound) = result_bound(&format!(
                "#include <stdint.h>\nuint16_t f(uint16_t i){{return {expression};}}"
            ));
            assert_eq!(bound, 65535, "{expression}");
        }
    }

    #[test]
    fn narrowing_and_unsigned_shifts_have_exact_safe_word_limits() {
        for (expression, bound) in [("(uint8_t)i", 255), ("i&127u", 127), ("i>>9", 127)] {
            let (program, actual) = result_bound(&format!(
                "#include <stdint.h>\nuint16_t f(uint16_t i){{return {expression};}}"
            ));
            assert_eq!(actual, bound);
            for value in 0..=65535 {
                assert!(ir::evaluate_program(&program, "f", &[value]).unwrap() <= bound);
            }
        }
    }

    #[test]
    fn mutable_local_loads_do_not_inherit_initial_or_previous_iteration_bounds() {
        let program=compile("#include <stdint.h>\nuint16_t a[300];uint16_t f(uint16_t n){uint16_t i=0;while(i<n){a[i]=i;i++;}return a[n];}",true).unwrap();
        let body = program.functions[0].cfg.as_ref().unwrap();
        let bounds = maxima(body);
        for inst in body.blocks.iter().flat_map(|b| &b.instructions) {
            if let Inst::ArrayLoad { index, .. } | Inst::ArrayStore { index, .. } = inst {
                assert_eq!(bounds[*index], 65535);
            }
        }
    }

    #[test]
    fn bounds_follow_dependencies_instead_of_value_or_block_order() {
        let span = crate::Span::default();
        let value = |dest, kind| {
            Inst::Value(ir::Instruction {
                dest,
                ty: Type::U16,
                kind,
                span,
            })
        };
        let body = Body {
            locals: vec![],
            value_types: vec![Type::U16; 4],
            entry: 1,
            blocks: vec![
                cfg::Block {
                    instructions: vec![value(0, InstKind::Cast(1))],
                    terminator: cfg::Terminator::Return(0),
                },
                cfg::Block {
                    instructions: vec![
                        value(3, InstKind::Param(0)),
                        value(2, InstKind::Const(127)),
                        value(
                            1,
                            InstKind::Binary {
                                op: BinOp::And,
                                lhs: 3,
                                rhs: 2,
                            },
                        ),
                    ],
                    terminator: cfg::Terminator::Jump(0),
                },
            ],
        };
        assert_eq!(maxima(&body), vec![127, 127, 127, 65535]);
    }
}
