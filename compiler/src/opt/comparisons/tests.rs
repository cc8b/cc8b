use super::*;
use crate::cfg::{self, Block, CompareOp, Terminator};
use crate::ir::{Function, Param, Program};
use crate::Span;

const OPERATORS: [CompareOp; 6] = [
    CompareOp::Eq,
    CompareOp::Ne,
    CompareOp::Lt,
    CompareOp::Le,
    CompareOp::Gt,
    CompareOp::Ge,
];

fn value(dest: usize, ty: Type, kind: InstKind) -> Inst {
    Inst::Value(Instruction {
        dest,
        ty,
        kind,
        span: Span::default(),
    })
}

fn promoted_bytes(ty: Type, op: CompareOp) -> Program {
    let span = Span::default();
    Program {
        arrays: Vec::new(),
        functions: vec![Function {
            name: "f".into(),
            params: ["x", "y"]
                .map(|name| Param {
                    name: name.into(),
                    ty: Type::U8,
                    span,
                })
                .to_vec(),
            return_type: Type::I16,
            instructions: Vec::new(),
            return_value: 0,
            span,
            cfg: Some(Body {
                locals: Vec::new(),
                value_types: vec![Type::U8, Type::U8, ty, ty, Type::I16],
                entry: 0,
                blocks: vec![Block {
                    instructions: vec![
                        value(0, Type::U8, InstKind::Param(0)),
                        value(1, Type::U8, InstKind::Param(1)),
                        value(2, ty, InstKind::Cast(0)),
                        value(3, ty, InstKind::Cast(1)),
                        Inst::Compare {
                            dest: 4,
                            op,
                            operand_type: ty,
                            lhs: 2,
                            rhs: 3,
                            span,
                        },
                    ],
                    terminator: Terminator::Return(4),
                }],
            }),
        }],
    }
}

fn compare_types(program: &Program) -> Vec<Type> {
    program.functions[0]
        .cfg
        .as_ref()
        .unwrap()
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter_map(|inst| match inst {
            Inst::Compare { operand_type, .. } => Some(*operand_type),
            _ => None,
        })
        .collect()
}

fn transformed(source: &str) -> (Program, Program, usize) {
    let original = crate::parser::parse(source).unwrap();
    let mut transformed = original.clone();
    let count = narrow_body(
        transformed.functions[0].cfg.as_mut().unwrap(),
        &transformed.arrays,
    );
    cfg::verify_program(&transformed).unwrap();
    (original, transformed, count)
}

fn same(programs: &(Program, Program, usize), arguments: &[u16]) {
    assert_eq!(
        cfg::execute_program(&programs.0, "f", arguments).map(|r| r.return_value),
        cfg::execute_program(&programs.1, "f", arguments).map(|r| r.return_value),
        "arguments {arguments:?}",
    );
}

#[test]
fn all_byte_pairs_preserve_every_signed_and_unsigned_comparison() {
    for ty in [Type::I16, Type::U16] {
        for op in OPERATORS {
            let mut program = promoted_bytes(ty, op);
            let body = program.functions[0].cfg.as_mut().unwrap();
            let old_types = body.value_types.clone();
            assert_eq!(narrow_body(body, &[]), 1);
            assert_eq!(&body.value_types[..old_types.len()], old_types);
            assert_eq!(body.value_types[4], Type::I16);
            assert!(matches!(
                body.blocks[0].instructions.last(),
                Some(Inst::Compare {
                    dest: 4,
                    operand_type: Type::U8,
                    ..
                })
            ));
            assert_eq!(narrow_body(body, &[]), 0);
            cfg::verify_program(&program).unwrap();
            for x in 0..=255 {
                for y in 0..=255 {
                    assert_eq!(cfg::compare(op, ty, x, y), cfg::compare(op, Type::U8, x, y));
                }
            }
            for x in [0, 1, 127, 128, 254, 255] {
                for y in [0, 1, 127, 128, 254, 255] {
                    assert_eq!(
                        cfg::execute_program(&program, "f", &[x, y])
                            .unwrap()
                            .return_value,
                        cfg::compare(op, ty, x, y)
                    );
                }
            }
        }
    }
}

#[test]
fn source_promotions_masks_and_nonnegative_contracts_enable_narrow_comparisons() {
    for source in [
        "int16_t f(uint8_t x,uint8_t y){return x<y;}",
        "int16_t f(uint16_t x,uint16_t y){return (x&255u)>=(y&127u);}",
        "int16_t f(uint16_t x,uint16_t y){/*@ assume(x<256u && y<256u); @*/return x!=y;}",
        "int16_t f(int16_t x,int16_t y){/*@ assume(x>=0 && x<256 && y>=0 && y<256); @*/return x<=y;}",
    ] {
        let programs = transformed(source);
        assert!(programs.2>0, "{source}");
        assert_eq!(compare_types(&programs.1).last(), Some(&Type::U8));
        for x in [0,1,127,128,254,255] {
            for y in [0,1,127,128,254,255] { same(&programs,&[x,y]); }
        }
    }
}

#[test]
fn negative_patterns_full_words_and_wide_constants_remain_word_comparisons() {
    for source in [
        "int16_t f(int16_t x,int16_t y){return x<y;}",
        "int16_t f(uint16_t x,uint16_t y){return x==y;}",
        "int16_t f(int16_t x,int16_t y){/*@ assume(x>=-16 && x<0 && y>=0 && y<256); @*/return x<y;}",
        "int16_t f(uint8_t x,uint8_t y){return x<256;}",
        "int16_t f(uint8_t x,uint8_t y){return x+y<=y;}",
    ] {
        let programs=transformed(source);
        assert_ne!(compare_types(&programs.1).last(),Some(&Type::U8),"{source}");
        for x in [0,1,255,256,32767,32768,65520,65535] {
            for y in [0,127,255,256,32768,65535] { same(&programs,&[x,y]); }
        }
    }
}

#[test]
fn snapshots_do_not_refine_previous_uses_or_their_own_debug_guards() {
    let source = "int16_t f(uint16_t x,uint16_t y){
        int16_t before=x<y;
        /*@ assume(x<16u && y<32u); @*/
        return before+(x<y);}";
    let mut original = crate::compile_with_options(
        source,
        &crate::CompileOptions {
            optimize: false,
            debug_contracts: true,
            roots: None,
        },
    )
    .unwrap();
    let mut changed = original.clone();
    assert!(narrow_body(changed.functions[0].cfg.as_mut().unwrap(), &[]) >= 1);
    cfg::verify_program(&changed).unwrap();
    let types = compare_types(&changed);
    assert_eq!(types.first(), Some(&Type::U16));
    assert_eq!(types.last(), Some(&Type::U8));
    assert!(types.iter().filter(|&&ty| ty == Type::U16).count() >= 3);
    for arguments in [[0, 15], [15, 0], [15, 31], [16, 0], [0, 65535]] {
        assert_eq!(
            cfg::execute_program(&original, "f", &arguments).map(|r| r.return_value),
            cfg::execute_program(&changed, "f", &arguments).map(|r| r.return_value)
        );
    }
    assert!(cfg::execute_program(&changed, "f", &[16, 0]).is_err());
    // The original program remains untouched by the comparison pass.
    let body = original.functions[0].cfg.as_mut().unwrap();
    assert!(body
        .blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .all(|inst| !matches!(
            inst,
            Inst::Compare {
                operand_type: Type::U8,
                ..
            }
        )));
}

#[test]
fn reassignment_joins_and_loop_updates_do_not_keep_old_byte_bounds() {
    for source in [
        "int16_t f(uint16_t x,uint16_t y){/*@ assume(x<256u); @*/x=y;return x<200u;}",
        "int16_t f(uint16_t x,uint16_t flag){if(flag){/*@ assume(x<256u); @*/}return x<200u;}",
        "int16_t f(uint16_t x,uint16_t n){/*@ assume(x<256u); @*/while(n){x=x+40u;n--;}return x<200u;}",
    ] {
        let programs=transformed(source);
        assert_eq!(compare_types(&programs.1).last(),Some(&Type::U16),"{source}");
        for arguments in [[0,0],[1,1],[255,0],[255,5],[256,0],[65535,0]] {
            same(&programs,&arguments);
        }
    }
}

#[test]
fn memory_evaluations_and_same_operand_identity_remain_intact() {
    let programs = transformed("int16_t f(uint16_t x){return (peek(x)&255u)<(peek(x)&127u);}");
    assert_eq!(programs.2, 1);
    for program in [&programs.0, &programs.1] {
        assert_eq!(
            program.functions[0]
                .cfg
                .as_ref()
                .unwrap()
                .blocks
                .iter()
                .flat_map(|b| &b.instructions)
                .filter(|i| matches!(i, Inst::Peek { .. }))
                .count(),
            2
        );
    }
    let mut program = promoted_bytes(Type::I16, CompareOp::Eq);
    let body = program.functions[0].cfg.as_mut().unwrap();
    if let Inst::Compare { rhs, .. } = &mut body.blocks[0].instructions[4] {
        *rhs = 2;
    }
    let before = body.value_types.len();
    assert_eq!(narrow_body(body, &[]), 1);
    assert_eq!(body.value_types.len(), before + 1);
    cfg::verify_program(&program).unwrap();
}
