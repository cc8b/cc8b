use super::*;
use crate::machine::Instruction;

fn ins(opcode: Opcode, operand: Operand) -> Node {
    Node::Instruction(Instruction { opcode, operand })
}

fn imp(opcode: Opcode) -> Node {
    ins(opcode, Operand::Implied)
}

fn label(name: &str) -> Node {
    Node::Label(name.into())
}

fn jump(opcode: Opcode, target: &str) -> Node {
    ins(opcode, Operand::Label(target.into()))
}

fn check(mut input: Vec<Node>, removed: &[usize]) {
    let expected: Vec<_> = input
        .iter()
        .enumerate()
        .filter(|(index, _)| !removed.contains(index))
        .map(|(_, node)| node.clone())
        .collect();
    let stats = optimize(&mut input);
    assert_eq!(input, expected);
    assert_eq!(stats.removed_instructions, removed.len());
    assert_eq!(stats.removed_bytes, removed.len() as u32);
    // Re-running a completed proof must not discover speculative removals.
    let second = optimize(&mut input);
    assert_eq!(second.removed_instructions, 0);
    assert_eq!(input, expected);
}

#[test]
fn entry_carry_is_unknown_and_opposing_setups_are_kept() {
    check(vec![], &[]);
    check(vec![imp(Opcode::Clc), imp(Opcode::Sec)], &[]);
    check(vec![imp(Opcode::Sec), imp(Opcode::Clc)], &[]);
    check(
        vec![imp(Opcode::Clc), imp(Opcode::Clc), imp(Opcode::Rts)],
        &[1],
    );
    check(
        vec![imp(Opcode::Sec), imp(Opcode::Sec), imp(Opcode::Rts)],
        &[1],
    );
}

#[test]
fn flag_preserving_operations_keep_carry_without_removing_device_reads() {
    let mut preserving = vec![
        ins(Opcode::Lda, Operand::Absolute(0xd000)),
        ins(Opcode::Ldx, Operand::Immediate(17)),
        ins(Opcode::Ldy, Operand::Immediate(42)),
        ins(Opcode::Sta, Operand::Absolute(0xd001)),
        ins(Opcode::Stx, Operand::ZeroPage(3)),
        ins(Opcode::Sty, Operand::ZeroPage(4)),
        ins(Opcode::And, Operand::Immediate(15)),
        ins(Opcode::Ora, Operand::Immediate(16)),
        ins(Opcode::Eor, Operand::Immediate(64)),
        ins(Opcode::Bit, Operand::Absolute(0xd002)),
        ins(Opcode::Inc, Operand::ZeroPage(5)),
        ins(Opcode::Dec, Operand::ZeroPage(6)),
        Node::Comment("carry survives this comment".into()),
        Node::Blank,
    ];
    preserving.extend(
        [
            Opcode::Cld,
            Opcode::Sed,
            Opcode::Clv,
            Opcode::Cli,
            Opcode::Sei,
            Opcode::Tax,
            Opcode::Txa,
            Opcode::Tay,
            Opcode::Tya,
            Opcode::Inx,
            Opcode::Dex,
            Opcode::Iny,
            Opcode::Dey,
            Opcode::Nop,
            Opcode::Pha,
            Opcode::Pla,
            Opcode::Php,
        ]
        .map(imp),
    );
    for setup in [Opcode::Clc, Opcode::Sec] {
        for operation in &preserving {
            check(
                vec![imp(setup), operation.clone(), imp(setup), imp(Opcode::Rts)],
                &[2],
            );
        }
    }
}

#[test]
fn arithmetic_shifts_status_restore_and_calls_forget_carry() {
    let mut clobbers = vec![
        ins(Opcode::Adc, Operand::Immediate(0)),
        ins(Opcode::Sbc, Operand::Immediate(0)),
        ins(Opcode::Cmp, Operand::Immediate(1)),
        ins(Opcode::Cpx, Operand::Immediate(1)),
        ins(Opcode::Cpy, Operand::Immediate(1)),
        ins(Opcode::Cmp, Operand::ZeroPage(0)),
        imp(Opcode::Plp),
        jump(Opcode::Jsr, "external"),
    ];
    for opcode in [Opcode::Asl, Opcode::Lsr, Opcode::Rol, Opcode::Ror] {
        clobbers.push(ins(opcode, Operand::Accumulator));
        clobbers.push(ins(opcode, Operand::ZeroPage(0)));
    }
    for setup in [Opcode::Clc, Opcode::Sec] {
        for operation in &clobbers {
            check(
                vec![imp(setup), operation.clone(), imp(setup), imp(Opcode::Rts)],
                &[],
            );
        }
    }
}

#[test]
fn comparing_any_byte_register_with_zero_proves_set_in_both_decimal_modes() {
    for compare in [Opcode::Cmp, Opcode::Cpx, Opcode::Cpy] {
        for decimal in [Opcode::Cld, Opcode::Sed] {
            check(
                vec![
                    imp(decimal),
                    ins(compare, Operand::Immediate(0)),
                    imp(Opcode::Sec),
                    imp(Opcode::Rts),
                ],
                &[2],
            );
            check(
                vec![ins(compare, Operand::Immediate(0)), imp(Opcode::Clc)],
                &[],
            );
        }
    }
}

#[test]
fn carry_branches_refine_both_edges_through_long_jump_layouts() {
    for (branch, taken, fallthrough) in [
        (Opcode::Bcc, Opcode::Clc, Opcode::Sec),
        (Opcode::Bcs, Opcode::Sec, Opcode::Clc),
    ] {
        check(
            vec![
                jump(branch, "@taken"),
                jump(Opcode::Jmp, "@fall"),
                label("@taken"),
                imp(taken),
                jump(Opcode::Jmp, "@done"),
                label("@fall"),
                imp(fallthrough),
                label("@done"),
                imp(Opcode::Rts),
            ],
            &[3, 6],
        );
    }
}

#[test]
fn equal_join_facts_prove_setup_but_opposing_or_unknown_facts_do_not() {
    for other in [Opcode::Clc, Opcode::Sec, Opcode::Nop] {
        check(
            vec![
                jump(Opcode::Beq, "@other"),
                imp(Opcode::Clc),
                jump(Opcode::Jmp, "@join"),
                label("@other"),
                imp(other),
                label("@join"),
                imp(Opcode::Clc),
                imp(Opcode::Rts),
            ],
            if other == Opcode::Clc { &[6] } else { &[] },
        );
    }
}

#[test]
fn impossible_edge_does_not_pollute_join_and_unreachable_setup_stays() {
    check(
        vec![
            imp(Opcode::Clc),
            jump(Opcode::Bcs, "@impossible"),
            jump(Opcode::Jmp, "@join"),
            label("@impossible"),
            imp(Opcode::Sec),
            label("@join"),
            imp(Opcode::Clc),
            imp(Opcode::Rts),
        ],
        &[6],
    );
    check(
        vec![
            jump(Opcode::Jmp, "@end"),
            label("@dead"),
            imp(Opcode::Clc),
            imp(Opcode::Clc),
            jump(Opcode::Jmp, "@dead"),
            label("@end"),
            imp(Opcode::Rts),
        ],
        &[],
    );
}

#[test]
fn loops_need_both_preheader_and_backedge_proofs() {
    check(
        vec![
            imp(Opcode::Clc),
            label("@loop"),
            imp(Opcode::Clc),
            imp(Opcode::Dex),
            jump(Opcode::Bne, "@loop"),
            imp(Opcode::Rts),
        ],
        &[2],
    );
    check(
        vec![
            label("@loop"),
            imp(Opcode::Clc),
            imp(Opcode::Dex),
            jump(Opcode::Bne, "@loop"),
            imp(Opcode::Rts),
        ],
        &[],
    );
    check(
        vec![
            imp(Opcode::Clc),
            label("@loop"),
            imp(Opcode::Clc),
            ins(Opcode::Adc, Operand::Immediate(1)),
            jump(Opcode::Bne, "@loop"),
            imp(Opcode::Rts),
        ],
        &[],
    );
}

#[test]
fn noncarry_branches_preserve_facts_on_both_edges() {
    for opcode in [
        Opcode::Beq,
        Opcode::Bne,
        Opcode::Bmi,
        Opcode::Bpl,
        Opcode::Bvc,
        Opcode::Bvs,
    ] {
        check(
            vec![
                imp(Opcode::Sec),
                jump(opcode, "@taken"),
                imp(Opcode::Sec),
                label("@taken"),
                imp(Opcode::Sec),
            ],
            &[2, 4],
        );
    }
}

#[test]
fn independent_entries_reset_carry_even_after_known_fallthrough() {
    check(
        vec![imp(Opcode::Clc), label("external_entry"), imp(Opcode::Clc)],
        &[],
    );
    check(
        vec![
            Node::Directive(Directive::Export("@exported".into())),
            imp(Opcode::Clc),
            label("@exported"),
            imp(Opcode::Clc),
        ],
        &[],
    );
    check(
        vec![
            imp(Opcode::Clc),
            label("@helper"),
            imp(Opcode::Clc),
            imp(Opcode::Rts),
            label("other_entry"),
            imp(Opcode::Sec),
            jump(Opcode::Jsr, "@helper"),
            imp(Opcode::Rts),
        ],
        &[],
    );
}

#[test]
fn every_directive_splits_analysis_and_reused_procedure_labels_are_scoped() {
    for directive in [
        Directive::Cpu6502,
        Directive::Segment("CODE".into()),
        Directive::Export("entry".into()),
        Directive::Import("external".into()),
        Directive::Proc("entry".into()),
        Directive::EndProc,
        Directive::Bytes(vec![0xea]),
    ] {
        check(
            vec![
                imp(Opcode::Clc),
                Node::Directive(directive),
                imp(Opcode::Clc),
                imp(Opcode::Clc),
            ],
            &[3],
        );
    }
    check(
        vec![
            Node::Directive(Directive::Proc("a".into())),
            label("@loop"),
            imp(Opcode::Clc),
            imp(Opcode::Clc),
            Node::Directive(Directive::EndProc),
            Node::Directive(Directive::Proc("b".into())),
            label("@loop"),
            imp(Opcode::Sec),
            imp(Opcode::Sec),
            Node::Directive(Directive::EndProc),
        ],
        &[3, 8],
    );
}

#[test]
fn targets_across_directives_are_independent_entry_roots() {
    for flow in [Opcode::Jmp, Opcode::Bcs, Opcode::Jsr] {
        check(
            vec![
                imp(Opcode::Sec),
                jump(flow, "@target"),
                Node::Directive(Directive::Import("external".into())),
                imp(Opcode::Clc),
                label("@target"),
                imp(Opcode::Clc),
                imp(Opcode::Rts),
            ],
            &[],
        );
    }
}

#[test]
fn ambiguous_or_unresolved_regions_are_unchanged() {
    for middle in [
        vec![label("@same"), label("@same")],
        vec![jump(Opcode::Jmp, "@missing")],
        vec![jump(Opcode::Bcc, "@missing")],
        vec![ins(Opcode::Adc, Operand::Implied)],
    ] {
        let mut input = vec![imp(Opcode::Clc), imp(Opcode::Clc)];
        input.extend(middle);
        input.push(Node::Directive(Directive::EndProc));
        input.extend([imp(Opcode::Sec), imp(Opcode::Sec)]);
        let remove = input.len() - 1;
        check(input, &[remove]);
    }
}

#[test]
fn numeric_and_expression_control_flow_disable_the_entire_pass() {
    for opcode in [Opcode::Jmp, Opcode::Jsr] {
        for operand in [
            Operand::Absolute(0xc000),
            Operand::Label("@target+0".into()),
            Operand::Label("proc::target".into()),
        ] {
            check(
                vec![
                    ins(opcode, operand),
                    Node::Directive(Directive::Import("external".into())),
                    imp(Opcode::Clc),
                    imp(Opcode::Clc),
                    label("@target"),
                    imp(Opcode::Rts),
                ],
                &[],
            );
        }
    }
}

#[test]
fn export_aliases_disable_the_pass_instead_of_hiding_an_entry() {
    check(
        vec![
            label("base"),
            imp(Opcode::Clc),
            label("@target"),
            imp(Opcode::Clc),
            imp(Opcode::Rts),
            // Defining the export alias ends ca65's cheap-local scope, so the
            // alias follows the local target it exposes as another entry.
            Node::Directive(Directive::Export("entry := @target".into())),
        ],
        &[],
    );
}

#[test]
fn oversized_input_is_unchanged() {
    let mut nodes = vec![imp(Opcode::Clc); MAX_NODES + 1];
    let original = nodes.clone();
    let stats = optimize(&mut nodes);
    assert_eq!(stats.removed_instructions, 0);
    assert_eq!(nodes, original);
}

#[test]
fn address_taken_local_code_is_an_independent_entry() {
    check(
        vec![
            jump(Opcode::Bcc, "@direct"),
            ins(Opcode::Lda, Operand::LowByte("@helper".into(), 0)),
            ins(Opcode::Ldx, Operand::HighByte("@helper".into(), 0)),
            jump(Opcode::Jsr, "external_dispatch"),
            imp(Opcode::Rts),
            label("@direct"),
            imp(Opcode::Clc),
            label("@helper"),
            imp(Opcode::Clc),
            imp(Opcode::Rts),
        ],
        &[6],
    );
    for operand in [
        Operand::LowByte("@helper".into(), 0),
        Operand::HighByte("@helper".into(), 0),
        Operand::AbsoluteLabel("@helper".into(), 0),
    ] {
        check(
            vec![
                ins(Opcode::Lda, operand),
                imp(Opcode::Clc),
                label("@helper"),
                imp(Opcode::Clc),
                imp(Opcode::Rts),
            ],
            &[],
        );
    }
}

#[test]
fn offsets_or_indexing_into_code_disable_the_pass() {
    for operand in [
        Operand::LowByte("@helper".into(), 1),
        Operand::HighByte("@helper".into(), 1),
        Operand::AbsoluteLabel("@helper".into(), 1),
        Operand::AbsoluteLabelY("@helper".into(), 0),
        Operand::LowByte("entry".into(), 1),
    ] {
        check(
            vec![
                Node::Directive(Directive::Proc("entry".into())),
                ins(Opcode::Lda, operand),
                imp(Opcode::Clc),
                imp(Opcode::Clc),
                label("@helper"),
                imp(Opcode::Rts),
                Node::Directive(Directive::EndProc),
            ],
            &[],
        );
    }
}

#[test]
fn expression_addresses_cannot_hide_code_entry_aliases() {
    for operand in [
        Operand::LowByte("@helper+1".into(), 0),
        Operand::HighByte("scope::helper".into(), 0),
        Operand::AbsoluteLabel("@helper+0".into(), 0),
        Operand::AbsoluteLabelY("@helper+0".into(), 0),
    ] {
        check(
            vec![
                ins(Opcode::Lda, operand),
                imp(Opcode::Clc),
                imp(Opcode::Clc),
                label("@helper"),
                imp(Opcode::Rts),
            ],
            &[],
        );
    }
}

#[test]
fn ordinary_data_table_addresses_do_not_disable_carry_proofs() {
    for operand in [
        Operand::LowByte("table".into(), 3),
        Operand::HighByte("table".into(), 3),
        Operand::AbsoluteLabel("table".into(), 3),
        Operand::AbsoluteLabelY("table".into(), 3),
    ] {
        check(
            vec![
                imp(Opcode::Clc),
                ins(Opcode::Lda, operand),
                imp(Opcode::Clc),
                imp(Opcode::Rts),
                Node::Directive(Directive::Segment("RODATA".into())),
                label("table"),
                Node::Comment("initialized table".into()),
                Node::Blank,
                Node::Directive(Directive::Bytes(vec![7; 16])),
            ],
            &[2],
        );
    }
    // Normal function/selector fragments do not contain their array definitions.
    check(
        vec![
            imp(Opcode::Clc),
            ins(
                Opcode::Lda,
                Operand::AbsoluteLabelY("external_table".into(), 3),
            ),
            imp(Opcode::Clc),
        ],
        &[2],
    );
}

#[test]
fn code_classification_handles_empty_data_and_duplicate_names_conservatively() {
    for suffix in [
        vec![
            label("@target"),
            Node::Directive(Directive::Bytes(vec![])),
            imp(Opcode::Rts),
        ],
        vec![
            label("@target"),
            imp(Opcode::Rts),
            Node::Directive(Directive::Segment("RODATA".into())),
            label("@target"),
            Node::Directive(Directive::Bytes(vec![0; 16])),
        ],
        vec![
            label("@target"),
            Node::Directive(Directive::Import("external".into())),
            Node::Directive(Directive::Bytes(vec![0; 16])),
        ],
    ] {
        let mut input = vec![
            ins(Opcode::Lda, Operand::LowByte("@target".into(), 1)),
            imp(Opcode::Clc),
            imp(Opcode::Clc),
        ];
        input.extend(suffix);
        check(input, &[]);
    }
}

#[test]
fn label_aliases_before_data_remain_data() {
    for name in ["table", "alias"] {
        check(
            vec![
                ins(Opcode::Lda, Operand::AbsoluteLabelY(name.into(), 3)),
                imp(Opcode::Clc),
                imp(Opcode::Clc),
                imp(Opcode::Rts),
                Node::Directive(Directive::Segment("RODATA".into())),
                label("table"),
                Node::Blank,
                label("alias"),
                Node::Comment("another name for the same table".into()),
                Node::Directive(Directive::Bytes(vec![])),
                Node::Directive(Directive::Bytes(vec![0; 16])),
            ],
            &[2],
        );
    }
}

#[test]
fn static_offsets_outside_known_data_cannot_hide_code_entry() {
    for operand in [
        Operand::LowByte("table".into(), 2),
        Operand::HighByte("table".into(), 2),
        Operand::AbsoluteLabel("table".into(), 2),
        Operand::AbsoluteLabelY("table".into(), 2),
    ] {
        check(
            vec![
                ins(Opcode::Lda, operand),
                jump(Opcode::Jmp, "@direct"),
                label("table"),
                Node::Directive(Directive::Bytes(vec![0xea])),
                label("@direct"),
                imp(Opcode::Clc),
                label("@helper"),
                imp(Opcode::Clc),
                imp(Opcode::Rts),
            ],
            &[],
        );
    }
}

#[test]
fn data_extent_includes_adjacent_byte_records_and_stops_at_boundaries() {
    for offset in [0, 1, 2, 3, 4] {
        check(
            vec![
                ins(Opcode::Lda, Operand::LowByte("table".into(), offset)),
                imp(Opcode::Clc),
                imp(Opcode::Clc),
                imp(Opcode::Rts),
                Node::Directive(Directive::Segment("RODATA".into())),
                label("table"),
                Node::Directive(Directive::Bytes(vec![0; 2])),
                Node::Blank,
                Node::Directive(Directive::Bytes(vec![0; 2])),
                Node::Directive(Directive::Segment("OTHER".into())),
                Node::Directive(Directive::Bytes(vec![0; 2])),
            ],
            if offset < 4 { &[2] } else { &[] },
        );
    }
}

#[test]
fn explicit_symbolic_code_writes_disable_the_pass() {
    for opcode in [Opcode::Sta, Opcode::Stx, Opcode::Sty] {
        check(
            vec![
                ins(opcode, Operand::AbsoluteLabel("@modified".into(), 0)),
                label("@modified"),
                imp(Opcode::Clc),
                imp(Opcode::Clc),
                imp(Opcode::Rts),
            ],
            &[],
        );
    }
}
