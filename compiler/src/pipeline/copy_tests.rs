use super::*;
use crate::parser;

#[test]
fn empty_diamond_removal_preserves_condition_reads_and_branch_writes() {
    let source = "#include <stdint.h>\n#include <eightbit.h>\n
        uint16_t f(uint16_t value) {
            if (peek(0x6000u)) { } else { }
            if (value) { poke(0x6001u, 17); } else { poke(0x6001u, 29); }
            return value;
        }";
    let original = crate::compile(source, false).unwrap();
    let optimized = crate::compile(source, true).unwrap();
    let body = optimized.functions[0].cfg.as_ref().unwrap();
    assert_eq!(
        body.blocks
            .iter()
            .filter(|b| matches!(b.terminator, Terminator::Branch { .. }))
            .count(),
        1
    );
    assert_eq!(
        body.blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .filter(|i| matches!(i, Inst::Peek { .. }))
            .count(),
        1
    );
    for value in [0, 1, 255, 256, 65535] {
        let mut before = [0x5a; 65536];
        let mut after = before;
        let expected =
            cfg::execute_program_with_memory(&original, "f", &[value], &mut before).unwrap();
        let actual =
            cfg::execute_program_with_memory(&optimized, "f", &[value], &mut after).unwrap();
        assert_eq!(actual.return_value, expected.return_value);
        assert_eq!(after, before);
    }
}

#[test]
fn empty_jump_cycles_remain_nonterminating_and_keep_conditional_exit() {
    let mut body = Body {
        locals: Vec::new(),
        value_types: Vec::new(),
        entry: 0,
        blocks: vec![
            Block {
                instructions: Vec::new(),
                terminator: Terminator::Branch {
                    condition: 0,
                    then_block: 1,
                    else_block: 3,
                },
            },
            Block {
                instructions: Vec::new(),
                terminator: Terminator::Jump(2),
            },
            Block {
                instructions: Vec::new(),
                terminator: Terminator::Jump(1),
            },
            Block {
                instructions: Vec::new(),
                terminator: Terminator::Return(0),
            },
        ],
    };
    bypass_empty_jumps(&mut body);
    let Terminator::Branch {
        then_block,
        else_block,
        ..
    } = body.blocks[0].terminator
    else {
        panic!("the exit choice must survive");
    };
    assert_eq!(else_block, 3);
    let mut cycle = then_block;
    for _ in 0..16 {
        let Terminator::Jump(next) = body.blocks[cycle].terminator else {
            panic!("the selected infinite path must not acquire an exit");
        };
        assert!([1, 2].contains(&next));
        cycle = next;
    }
}

fn identity_count(body: &Body) -> usize {
    body.blocks.iter().flat_map(|b| &b.instructions).filter(|inst| {
        matches!(inst, Inst::Value(Instruction { ty, kind: InstKind::Cast(value), .. }) if *ty == body.value_types[*value])
    }).count()
}

#[test]
fn forwarded_locals_do_not_leave_parameter_copies_in_memory_functions() {
    let original = parser::parse("#include <stdint.h>\n#include <eightbit.h>\nuint16_t f(uint16_t address,uint16_t value){uint16_t copy=value;pokew(address,copy);return peekw(address);}").unwrap();
    let mut optimized = original.clone();
    let body = optimized.functions[0].cfg.as_mut().unwrap();
    forward_local_values(body);
    assert!(identity_count(body) >= 3);
    eliminate_identity_casts(body);
    compact_values(body);
    assert_eq!(identity_count(body), 0);
    cfg::verify(&optimized.functions[0]).unwrap();
    for address in [0, 0x4000, 0x40ff, 0xffff] {
        for value in [0, 1, 255, 256, 32767, 32768, 65535] {
            let mut before = [0x5a; 65536];
            let mut after = before;
            let expected =
                cfg::execute_program_with_memory(&original, "f", &[address, value], &mut before)
                    .unwrap();
            let actual =
                cfg::execute_program_with_memory(&optimized, "f", &[address, value], &mut after)
                    .unwrap();
            assert_eq!(actual.return_value, expected.return_value);
            assert_eq!(actual.output, expected.output);
            assert_eq!(after, before);
        }
    }
}

#[test]
fn copies_follow_dominance_across_non_topological_blocks() {
    let mut original = parser::parse("uint16_t f(uint16_t value){return value;}").unwrap();
    let span = Span::default();
    let value = |dest, kind| {
        Inst::Value(Instruction {
            dest,
            ty: Type::U16,
            kind,
            span,
        })
    };
    original.functions[0].instructions.clear();
    original.functions[0].cfg = Some(Body {
        locals: vec![],
        value_types: vec![Type::U16; 4],
        entry: 1,
        blocks: vec![
            Block {
                instructions: vec![
                    value(3, InstKind::Const(0x4000)),
                    Inst::Poke {
                        address: 3,
                        value: 2,
                        kind: cfg::MemoryKind::Word,
                        span,
                    },
                ],
                terminator: Terminator::Return(2),
            },
            Block {
                instructions: vec![value(0, InstKind::Param(0))],
                terminator: Terminator::Jump(2),
            },
            Block {
                instructions: vec![value(1, InstKind::Cast(0)), value(2, InstKind::Cast(1))],
                terminator: Terminator::Jump(0),
            },
        ],
    });
    cfg::verify(&original.functions[0]).unwrap();
    let mut optimized = original.clone();
    let body = optimized.functions[0].cfg.as_mut().unwrap();
    eliminate_identity_casts(body);
    compact_values(body);
    assert_eq!(identity_count(body), 0);
    assert_eq!(body.value_types.len(), 2);
    cfg::verify(&optimized.functions[0]).unwrap();
    for value in [0, 1, 255, 256, 32767, 32768, 65535] {
        let mut memory = [0; 65536];
        let result =
            cfg::execute_program_with_memory(&optimized, "f", &[value], &mut memory).unwrap();
        assert_eq!(result.return_value, value);
        assert_eq!(&memory[0x4000..0x4002], &value.to_le_bytes());
    }
}

#[test]
fn identity_propagation_keeps_width_sign_pointer_and_volatile_boundaries() {
    let mut program = parser::parse("#include <stdint.h>\n#include <eightbit.h>\nuint16_t f(uint16_t address,uint16_t value){volatile uint8_t *p=toptr(address);uint8_t low=value;int16_t signed_value=value;peekw(address);poke(address,low);return peekw(addrof(p))^(uint16_t)signed_value;}").unwrap();
    let body = program.functions[0].cfg.as_mut().unwrap();
    forward_local_values(body);
    let casts = |body: &Body| {
        body.blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .filter_map(|inst| match inst {
                Inst::Value(Instruction {
                    ty,
                    kind: InstKind::Cast(value),
                    ..
                }) if *ty != body.value_types[*value] => Some((body.value_types[*value], *ty)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let before = casts(body);
    assert!(before.contains(&(Type::U16, Type::U8)));
    assert!(before.contains(&(Type::U16, Type::I16)));
    assert!(before.contains(&(Type::U16, Type::BytePtr)));
    assert!(before.contains(&(Type::BytePtr, Type::U16)));
    eliminate_identity_casts(body);
    compact_values(body);
    assert_eq!(casts(body), before);
    let effects: Vec<_> = body
        .blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .filter_map(|inst| match inst {
            Inst::Peek { kind, .. } => Some((false, *kind)),
            Inst::Poke { kind, .. } => Some((true, *kind)),
            _ => None,
        })
        .collect();
    assert_eq!(
        effects,
        vec![
            (false, cfg::MemoryKind::Word),
            (true, cfg::MemoryKind::Byte),
            (false, cfg::MemoryKind::Word)
        ]
    );
    cfg::verify(&program.functions[0]).unwrap();
}
