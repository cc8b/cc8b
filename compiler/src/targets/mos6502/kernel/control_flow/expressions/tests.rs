use super::*;
use crate::machine::Instruction as MachineInstruction;
use std::collections::BTreeSet;

fn instruction(dest: usize, ty: Type, kind: InstKind) -> Instruction {
    Instruction {
        dest,
        ty,
        kind,
        span: Span::default(),
    }
}

fn plan(opcode: Opcode, operand: Operand, scratch: u16) -> selection::Plan {
    selection::Plan {
        nodes: vec![Node::Instruction(MachineInstruction { opcode, operand })],
        scratch,
        name: "test-fragment",
    }
}

#[test]
fn synthetic_operands_keep_types_casts_and_masked_constants() {
    let cast = instruction(1, Type::U8, InstKind::Cast(0));
    let (function, arguments) = expression(
        &cast,
        &[Type::U16, Type::U8],
        &[Some(Location::Address(0x72)), None],
    )
    .unwrap();
    assert_eq!(function.params[0].ty, Type::U16);
    assert_eq!(function.return_type, Type::U8);
    assert_eq!(function.instructions[1].kind, InstKind::Cast(0));
    assert_eq!(arguments[&0x20], Operand::ZeroPage(0x72));
    assert_eq!(arguments[&0x21], Operand::ZeroPage(0x73));

    let cast = instruction(1, Type::U16, InstKind::Cast(0));
    let (function, arguments) = expression(
        &cast,
        &[Type::U8, Type::U16],
        &[Some(Location::Immediate(0x1234)), None],
    )
    .unwrap();
    assert!(arguments.is_empty());
    assert!(function.params.is_empty());
    assert_eq!(function.instructions[0].ty, Type::U8);
    assert_eq!(function.instructions[0].kind, InstKind::Const(0x34));
    assert_eq!(function.return_type, Type::U16);
    assert_eq!(crate::ir::evaluate(&function, &[]).unwrap(), 0x34);

    let shift = instruction(
        2,
        Type::I16,
        InstKind::Binary {
            op: BinOp::Shr,
            lhs: 0,
            rhs: 1,
        },
    );
    let (function, _) = expression(
        &shift,
        &[Type::I16, Type::U8, Type::I16],
        &[
            Some(Location::Address(0x96)),
            Some(Location::Address(0x22)),
            None,
        ],
    )
    .unwrap();
    assert_eq!(function.params[0].ty, Type::I16);
    assert_eq!(function.params[1].ty, Type::U8);
    assert_eq!(
        crate::ir::evaluate(&function, &[0xff00, 3]).unwrap(),
        0xffe0
    );
}

#[test]
fn repeated_operand_is_one_snapshot_and_constant_products_use_chains() {
    let square = instruction(
        1,
        Type::U16,
        InstKind::Binary {
            op: BinOp::Mul,
            lhs: 0,
            rhs: 0,
        },
    );
    let (function, arguments) = expression(
        &square,
        &[Type::U16, Type::U16],
        &[Some(Location::Address(0x70)), None],
    )
    .unwrap();
    assert_eq!(function.params.len(), 1);
    assert_eq!(arguments.len(), 2);
    assert_eq!(
        function.instructions[1].kind,
        InstKind::Binary {
            op: BinOp::Mul,
            lhs: 0,
            rhs: 0,
        }
    );

    let multiply = instruction(
        2,
        Type::U16,
        InstKind::Binary {
            op: BinOp::Mul,
            lhs: 0,
            rhs: 1,
        },
    );
    let plans = alternatives(
        &multiply,
        &[Type::U16; 3],
        &[
            Some(Location::Address(0x67)),
            Some(Location::Immediate(3)),
            None,
        ],
        0xa0,
        16,
        "@coefficient",
    );
    assert!(!plans.is_empty());
    assert!(plans.iter().any(|plan| plan.name.contains("coefficient")));
    assert!(plans.iter().any(|plan| {
        machine::cost(&plan.nodes).unwrap().cycles.is_some()
            && machine::cost(&plan.nodes).unwrap().bytes < 30
    }));
}

#[test]
fn product_relocates_noncontiguous_arguments_and_separate_scratch() {
    let multiply = instruction(
        2,
        Type::U16,
        InstKind::Binary {
            op: BinOp::Mul,
            lhs: 0,
            rhs: 1,
        },
    );
    let plans = alternatives(
        &multiply,
        &[Type::U16; 3],
        &[
            Some(Location::Address(0x70)),
            Some(Location::Address(0x94)),
            None,
        ],
        0xb0,
        16,
        "@product",
    );
    assert!(!plans.is_empty());
    for plan in plans {
        assert_eq!(plan.scratch, 5);
        let mut inputs = BTreeSet::new();
        let mut scratch = BTreeSet::new();
        for node in plan.nodes {
            if let Node::Instruction(inst) = node {
                if let Operand::ZeroPage(address) = inst.operand {
                    if [0x70, 0x71, 0x94, 0x95].contains(&address) {
                        assert!(matches!(inst.effects().memory, MemoryEffect::Read(_)));
                        inputs.insert(address);
                    } else {
                        assert!((0xb0..0xb5).contains(&address));
                        scratch.insert(address);
                    }
                }
            }
        }
        assert_eq!(inputs, BTreeSet::from([0x70, 0x71, 0x94, 0x95]));
        assert_eq!(scratch, BTreeSet::from([0xb0, 0xb1, 0xb2, 0xb3, 0xb4]));
    }
}

#[test]
fn repeated_shift_fragments_get_disjoint_resolved_labels() {
    let shift = instruction(
        2,
        Type::U16,
        InstKind::Binary {
            op: BinOp::Shr,
            lhs: 0,
            rhs: 1,
        },
    );
    let types = [Type::U16, Type::U8, Type::U16];
    let locations = [
        Some(Location::Address(0x80)),
        Some(Location::Address(0x91)),
        None,
    ];
    let mut all_labels = BTreeSet::new();
    for prefix in ["@fragment_4", "@fragment_19"] {
        let plans = alternatives(&shift, &types, &locations, 0xc0, 8, prefix);
        assert_eq!(plans.len(), 1);
        let labels: BTreeSet<_> = plans[0]
            .nodes
            .iter()
            .filter_map(|node| match node {
                Node::Label(label) => Some(label.clone()),
                _ => None,
            })
            .collect();
        assert!(!labels.is_empty());
        assert!(all_labels.is_disjoint(&labels));
        for node in &plans[0].nodes {
            if let Node::Instruction(MachineInstruction {
                operand: Operand::Label(label),
                ..
            }) = node
            {
                assert!(labels.contains(label));
            }
        }
        all_labels.extend(labels);
    }
}

#[test]
fn scratch_capacity_and_snapshot_overlap_are_hard_limits() {
    let arguments = BTreeMap::from([(0x20, Operand::ZeroPage(0x80))]);
    let scratch_plan = plan(Opcode::Sta, Operand::ZeroPage(TEMP_BASE), 1);
    assert!(relocate(scratch_plan.clone(), &arguments, 0xa0, 1, "@f").is_some());
    assert!(relocate(scratch_plan.clone(), &arguments, 0xa0, 0, "@f").is_none());
    assert!(relocate(scratch_plan.clone(), &arguments, 0x80, 1, "@f").is_none());
    assert!(relocate(scratch_plan.clone(), &arguments, 0xf0, 1, "@f").is_none());
    assert!(relocate(scratch_plan, &arguments, 0x20, 1, "@f").is_none());
    assert!(relocate(
        plan(Opcode::Lda, Operand::ZeroPage(TEMP_BASE + 1), 1),
        &arguments,
        0xa0,
        8,
        "@f"
    )
    .is_none());
}

#[test]
fn embedding_rejects_argument_writes_calls_external_labels_and_unknown_memory() {
    let arguments = BTreeMap::from([(0x20, Operand::ZeroPage(0x80))]);
    for (opcode, operand) in [
        (Opcode::Sta, Operand::ZeroPage(0x20)),
        (Opcode::Inc, Operand::ZeroPage(0x20)),
        (Opcode::Lda, Operand::ZeroPage(0x21)),
        (Opcode::Lda, Operand::Absolute(0x7000)),
        (Opcode::Lda, Operand::IndirectY(0x20)),
        (Opcode::Jmp, Operand::Label("@outside".into())),
        (Opcode::Jsr, Operand::Label("@outside".into())),
        (Opcode::Rts, Operand::Implied),
        (Opcode::Pha, Operand::Implied),
        (Opcode::Pla, Operand::Implied),
        (Opcode::Sed, Operand::Implied),
        (Opcode::Sei, Operand::Implied),
    ] {
        assert!(
            relocate(plan(opcode, operand.clone(), 0), &arguments, 0xa0, 8, "@f").is_none(),
            "{opcode:?} {operand:?}"
        );
    }
    let immediates = BTreeMap::from([(0x20, Operand::Immediate(0x78))]);
    let relocated = relocate(
        plan(Opcode::Lda, Operand::ZeroPage(0x20), 0),
        &immediates,
        0xa0,
        8,
        "@f",
    )
    .unwrap();
    assert_eq!(
        relocated.nodes,
        plan(Opcode::Lda, Operand::Immediate(0x78), 0).nodes
    );
    // BIT has a memory read effect, but no immediate NMOS 6502 mode.
    assert!(relocate(
        plan(Opcode::Bit, Operand::ZeroPage(0x20), 0),
        &immediates,
        0xa0,
        8,
        "@f"
    )
    .is_none());
}

#[test]
fn pointers_missing_locations_and_invalid_byte_spans_stay_generic() {
    let cast = instruction(1, Type::U16, InstKind::Cast(0));
    for (types, locations) in [
        (
            [Type::BytePtr, Type::U16],
            [Some(Location::Address(0x20)), None],
        ),
        ([Type::U16; 2], [None, None]),
        ([Type::U16; 2], [Some(Location::Address(0xff)), None]),
        ([Type::U16; 2], [Some(Location::Address(0xef)), None]),
        ([Type::U16; 2], [Some(Location::Address(0x10)), None]),
        ([Type::U16; 2], [Some(Location::Address(0x3f)), None]),
    ] {
        assert!(alternatives(&cast, &types, &locations, 0xa0, 8, "@f").is_empty());
    }
    for kind in [InstKind::Param(0), InstKind::Const(7)] {
        assert!(alternatives(
            &instruction(0, Type::U8, kind),
            &[Type::U8],
            &[None],
            0xa0,
            8,
            "@f"
        )
        .is_empty());
    }
}
