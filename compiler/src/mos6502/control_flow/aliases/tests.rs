use super::super::*;
use crate::cfg::{Block, Local};

fn value(dest: usize, ty: Type, kind: InstKind) -> Inst {
    Inst::Value(Instruction {
        dest,
        ty,
        kind,
        span: Span::default(),
    })
}
fn load(dest: usize) -> Inst {
    Inst::Load {
        dest,
        local: 0,
        span: Span::default(),
    }
}
fn store(value: usize) -> Inst {
    Inst::Store {
        local: 0,
        value,
        span: Span::default(),
    }
}
fn allocated(body: Body) -> Allocation {
    let function = Function {
        name: "aliases".into(),
        params: Vec::new(),
        return_type: Type::U8,
        instructions: Vec::new(),
        return_value: 0,
        span: Span::default(),
        cfg: Some(body),
    };
    crate::cfg::verify(&function).unwrap();
    allocation(
        &function,
        function.cfg.as_ref().unwrap(),
        &BTreeSet::new(),
        true,
    )
    .unwrap()
}
fn body(instructions: Vec<Inst>, types: Vec<Type>, result: usize) -> Body {
    Body {
        locals: vec![Local {
            name: "x".into(),
            ty: Type::U16,
        }],
        value_types: types,
        entry: 0,
        blocks: vec![Block {
            instructions,
            terminator: Terminator::Return(result),
        }],
    }
}

#[test]
fn immutable_local_snapshots_and_narrow_descendants_share_the_local_slot() {
    let allocation = allocated(body(
        vec![
            value(0, Type::U16, InstKind::Const(0x1234)),
            store(0),
            load(1),
            value(2, Type::U8, InstKind::Cast(1)),
        ],
        vec![Type::U16, Type::U16, Type::U8],
        2,
    ));
    assert!(allocation.copies.contains(&1));
    assert!(allocation.copies.contains(&2));
    for id in [1, 2] {
        assert!(
            matches!(allocation.values[id], Some(Location::Address(a)) if a == allocation.locals[0])
        );
    }
}

#[test]
fn a_live_narrow_descendant_protects_the_entire_saved_value_family() {
    let allocation = allocated(body(
        vec![
            value(0, Type::U16, InstKind::Const(0x1234)),
            store(0),
            load(1),
            value(2, Type::U8, InstKind::Cast(1)),
            value(3, Type::U16, InstKind::Const(0xabcd)),
            store(3),
        ],
        vec![Type::U16, Type::U16, Type::U8, Type::U16],
        2,
    ));
    assert!(!allocation.copies.contains(&1));
    assert!(!allocation.copies.contains(&2));
}

#[test]
fn stores_on_either_branch_and_backedges_preserve_earlier_snapshots() {
    for backedge in [false, true] {
        let mut input = body(
            vec![
                value(0, Type::U16, InstKind::Const(0x1234)),
                store(0),
                load(1),
                value(2, Type::U8, InstKind::Cast(1)),
            ],
            vec![Type::U16, Type::U16, Type::U8],
            2,
        );
        input.blocks[0].terminator = Terminator::Jump(1);
        input.blocks.push(Block {
            instructions: vec![value(3, Type::U8, InstKind::Const(1))],
            terminator: Terminator::Branch {
                condition: 3,
                then_block: 2,
                else_block: 3,
            },
        });
        input.value_types.push(Type::U8);
        input.blocks.push(Block {
            instructions: vec![store(0)],
            terminator: Terminator::Jump(if backedge { 1 } else { 3 }),
        });
        input.blocks.push(Block {
            instructions: Vec::new(),
            terminator: Terminator::Return(2),
        });
        let allocation = allocated(input);
        assert!(!allocation.copies.contains(&1));
        assert!(!allocation.copies.contains(&2));
    }
}

#[test]
fn widening_materializes_a_new_word_and_ends_the_alias_family() {
    let mut input = body(
        vec![
            value(0, Type::U16, InstKind::Const(0x1234)),
            store(0),
            load(1),
            value(2, Type::U8, InstKind::Cast(1)),
            value(3, Type::U16, InstKind::Cast(2)),
            store(0),
            value(4, Type::U8, InstKind::Cast(3)),
        ],
        vec![Type::U16, Type::U16, Type::U8, Type::U16, Type::U8],
        4,
    );
    let allocation = allocated(input.clone());
    assert!(allocation.copies.contains(&1));
    assert!(allocation.copies.contains(&2));
    assert!(!allocation.copies.contains(&3));
    assert!(!allocation.copies.contains(&4));
    // A later independent load may alias even though a preceding family may
    // have needed a real snapshot. The identity is the load, not the local.
    input.blocks[0].instructions.push(load(5));
    input.value_types.push(Type::U16);
    input.blocks[0]
        .instructions
        .push(value(6, Type::U8, InstKind::Cast(5)));
    input.value_types.push(Type::U8);
    input.blocks[0].terminator = Terminator::Return(6);
    let allocation = allocated(input);
    assert!(allocation.copies.contains(&5));
    assert!(allocation.copies.contains(&6));
}

#[test]
fn parameter_truncation_is_read_only_and_constant_aliases_keep_only_their_width() {
    let mut input = body(
        vec![
            value(0, Type::U16, InstKind::Param(0)),
            value(1, Type::U8, InstKind::Cast(0)),
            value(2, Type::U16, InstKind::Const(0x1234)),
            value(3, Type::U8, InstKind::Cast(2)),
            value(
                4,
                Type::U8,
                InstKind::Binary {
                    op: BinOp::Add,
                    lhs: 1,
                    rhs: 3,
                },
            ),
        ],
        vec![Type::U16, Type::U8, Type::U16, Type::U8, Type::U8],
        4,
    );
    input.locals.clear();
    let function = Function {
        name: "immutable_aliases".into(),
        params: vec![crate::ir::Param {
            name: "word".into(),
            ty: Type::U16,
            span: Span::default(),
        }],
        return_type: Type::U8,
        instructions: Vec::new(),
        return_value: 4,
        span: Span::default(),
        cfg: Some(input),
    };
    crate::cfg::verify(&function).unwrap();
    let body = function.cfg.as_ref().unwrap();
    let assigned = allocation(&function, body, &BTreeSet::new(), true).unwrap();
    assert!(matches!(
        assigned.values[1],
        Some(Location::Address(ARG_BASE))
    ));
    assert!(matches!(
        assigned.values[3],
        Some(Location::Immediate(0x34))
    ));
    let (text, _) = emit_function(&function, body, true, &arrays::ArrayMap::new()).unwrap();
    assert!(!text.contains("sta $20") && !text.contains("sta $21"));
    assert!(text.contains("adc #$34"));
}
