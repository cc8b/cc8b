use super::*;

fn compiled(source: &str) -> (Function, Body) {
    let mut program = crate::compile(source, true).unwrap();
    let function = program.functions.remove(0);
    let body = function.cfg.clone().expect("test retains a CFG");
    (function, body)
}

fn arguments(function: &Function) -> Vec<u8> {
    let mut next = ARG_BASE;
    function
        .params
        .iter()
        .map(|p| {
            let address = next;
            next += width(p.ty) as u8;
            address
        })
        .collect()
}

fn build(function: &Function, body: &Body) -> Option<Tree> {
    tree(
        function,
        body,
        body.entry,
        Path {
            values: vec![None; body.value_types.len()],
            locals: vec![None; body.locals.len()],
            instructions: vec![],
            visited: vec![false; body.blocks.len()],
        },
        &arguments(function),
        &mut 0,
    )
}

fn evaluate(tree: &Tree, signature: &Function, values: &[u16]) -> u16 {
    let mut bytes = Vec::new();
    for (param, value) in signature.params.iter().zip(values) {
        bytes.push(*value as u8);
        if width(param.ty) == 2 {
            bytes.push((value >> 8) as u8);
        }
    }
    let operand = |operand: &Operand| match operand {
        Operand::Immediate(value) => *value,
        Operand::ZeroPage(address) => bytes[usize::from(address - ARG_BASE)],
        _ => panic!("predicate must have direct immutable operands"),
    };
    let mut current = tree;
    loop {
        match current {
            Tree::Return(function) => return crate::ir::evaluate(function, values).unwrap(),
            Tree::Branch { predicate, yes, no } => {
                let a = operand(&predicate.left);
                let b = operand(&predicate.right);
                let taken = match predicate.when_true {
                    Opcode::Bcc => a < b,
                    Opcode::Bcs => a >= b,
                    Opcode::Beq => a == b,
                    Opcode::Bne => a != b,
                    _ => unreachable!(),
                };
                current = if taken { yes } else { no };
            }
        }
    }
}

#[test]
fn guarded_add_and_subtract_match_nine_byte_zero_scratch_hand_plans() {
    for source in [
        "uint8_t f(uint8_t a,uint8_t b,uint8_t c){if(a<b)return a+c;return a;}",
        "uint8_t f(uint8_t a,uint8_t b,uint8_t c){if(a>=b)return a-c;return a;}",
        "uint8_t f(uint8_t a,uint8_t b,uint8_t c){if(a>=b)return a;return a+c;}",
        "uint8_t f(uint8_t a,uint8_t b,uint8_t c){if(a<b)return a;return a-c;}",
    ] {
        let (function, body) = compiled(source);
        let plans = alternatives(&function, &body);
        let best = plans
            .iter()
            .min_by_key(|p| machine::cost(&p.nodes).unwrap().bytes)
            .unwrap();
        assert_eq!(
            machine::cost(&best.nodes).unwrap().bytes + 1,
            9,
            "{source}\n{}",
            machine::serialize(&best.nodes)
        );
        assert_eq!(best.scratch, 0);
        assert!(best.nodes.iter().all(|n| !matches!(
            n,
            Node::Instruction(machine::Instruction {
                opcode: Opcode::Clc | Opcode::Sec | Opcode::Sta,
                ..
            })
        )));
    }
}

#[test]
fn both_arithmetic_returns_use_separate_rts_without_jump_overhead() {
    let (function, body) =
        compiled("uint8_t f(uint8_t a,uint8_t b){if(a<b)return a+b;return a-b;}");
    let plans = alternatives(&function, &body);
    let best = plans
        .iter()
        .min_by_key(|p| machine::cost(&p.nodes).unwrap().bytes)
        .unwrap();
    assert_eq!(machine::cost(&best.nodes).unwrap().bytes + 1, 12);
    assert_eq!(best.scratch, 0);
    assert!(best.nodes.iter().any(|n| matches!(
        n,
        Node::Instruction(machine::Instruction {
            opcode: Opcode::Rts,
            ..
        })
    )));
    assert!(best.nodes.iter().all(|n| !matches!(
        n,
        Node::Instruction(machine::Instruction {
            opcode: Opcode::Jmp,
            ..
        })
    )));
}

#[test]
fn path_snapshots_preserve_local_mutation_and_shared_join_values() {
    for source in [
        "uint8_t f(uint8_t a,uint8_t b,uint8_t c){uint8_t x=a;uint8_t old=x;if(a<b){x=x+c;}if(c<b)return old+x;return x-c;}",
        "uint8_t f(uint8_t a,uint8_t b,uint8_t c){uint8_t x;if(a<b)x=a+c;else x=a-c;return x*3u;}",
        "uint8_t f(uint8_t a,uint8_t b,uint8_t c){if(a<b){if(c<=b)return (uint8_t)(a+c)>>1;return a^c;}return a;}",
    ] {
        let original = crate::parser::parse(source).unwrap();
        let (function, body) = compiled(source);
        let tree = build(&function, &body).unwrap();
        assert!(!alternatives(&function, &body).is_empty(), "{source}");
        for a in [0, 1, 63, 127, 128, 254, 255] {
            for b in [0, 1, 127, 128, 254, 255] {
                for c in [0, 1, 127, 128, 254, 255] {
                    let args = [a,b,c];
                    assert_eq!(evaluate(&tree, &function, &args), crate::ir::evaluate_program(&original, "f", &args).unwrap(), "{source} {args:?}");
                }
            }
        }
    }
}

#[test]
fn each_unsigned_byte_relation_preserves_truth_and_parameter_offsets() {
    for comparison in ["<", "<=", ">", ">=", "==", "!="] {
        let source = format!("uint8_t f(uint16_t wide,uint8_t a,uint8_t b){{if(a{comparison}b)return (uint8_t)wide+a;return b;}}");
        let original = crate::parser::parse(&source).unwrap();
        let (function, body) = compiled(&source);
        let tree = build(&function, &body).unwrap();
        for a in 0..=255 {
            for b in [0, 1, 127, 128, 254, 255] {
                let args = [0xabcd, a, b];
                assert_eq!(
                    evaluate(&tree, &function, &args),
                    crate::ir::evaluate_program(&original, "f", &args).unwrap()
                );
            }
        }
    }
}

#[test]
fn comparison_requires_whole_byte_value_not_merely_an_available_low_byte() {
    for source in [
        "uint8_t f(uint16_t a,uint8_t b){if(a<b)return 1;return 2;}",
        "uint8_t f(int16_t a,uint8_t b){if(a<b)return 1;return 2;}",
        "uint8_t f(uint16_t a,uint8_t b){if((int16_t)a<b)return 1;return 2;}",
        "uint8_t f(uint8_t a,uint8_t b){if(a+b<256u)return a;return b;}",
    ] {
        let (function, body) = compiled(source);
        assert!(alternatives(&function, &body).is_empty(), "{source}");
    }
    let source = "uint8_t f(uint16_t a,uint8_t b){if((uint8_t)a<b)return a+1;return a;}";
    let (function, body) = compiled(source);
    assert!(!alternatives(&function, &body).is_empty());
}

#[test]
fn effects_guards_loops_pointer_types_and_wide_returns_keep_generic_lowering() {
    for source in [
        "uint8_t f(uint8_t a,uint8_t b){if(a<b)return peek(0xd000u);return a;}",
        "uint8_t f(uint8_t a,uint8_t b){if(a<b)poke(0xd000u,a);return a;}",
        "uint8_t f(uint8_t a,uint8_t b){while(a<b)a++;return a;}",
        "uint16_t f(uint8_t a,uint8_t b){if(a<b)return a+b;return a;}",
        "uint8_t f(uint8_t a,uint8_t b){if(a<b)return a<b;return a;}",
    ] {
        let (function, body) = compiled(source);
        assert!(alternatives(&function, &body).is_empty(), "{source}");
    }
    let program = crate::compile_with_options(
        "uint8_t f(uint8_t a,uint8_t b){/*@ assume(a<16u); @*/ if(a<b)return a+b;return a;}",
        &crate::CompileOptions {
            optimize: true,
            debug_contracts: true,
            roots: None,
        },
    )
    .unwrap();
    let function = &program.functions[0];
    assert!(alternatives(function, function.cfg.as_ref().unwrap()).is_empty());
}

#[test]
fn accumulator_reuse_retains_load_when_nz_is_observed() {
    let operand = Operand::ZeroPage(ARG_BASE);
    let mut plan = selection::Plan {
        nodes: vec![
            instruction(Opcode::Lda, operand.clone()),
            instruction(Opcode::Beq, Operand::Label("@done".into())),
            Node::Label("@done".into()),
        ],
        scratch: 0,
        name: "test",
    };
    reuse_accumulator(&mut plan, Some(&operand));
    assert_eq!(plan.nodes.len(), 3);
    plan.nodes[1] = instruction(Opcode::Ldx, Operand::Immediate(0));
    reuse_accumulator(&mut plan, Some(&operand));
    assert_eq!(plan.nodes.len(), 2);
}

#[test]
fn final_relative_branches_are_bounded_in_both_directions() {
    for (filler, fits) in [(127, true), (128, false)] {
        let mut nodes = vec![instruction(Opcode::Beq, Operand::Label("@end".into()))];
        nodes.extend((0..filler).map(|_| instruction(Opcode::Nop, Operand::Implied)));
        nodes.push(Node::Label("@end".into()));
        assert_eq!(relative_edges_fit(&nodes).is_some(), fits);
    }
    for (filler, fits) in [(126, true), (127, false)] {
        let mut nodes = vec![Node::Label("@top".into())];
        nodes.extend((0..filler).map(|_| instruction(Opcode::Nop, Operand::Implied)));
        nodes.push(instruction(Opcode::Bne, Operand::Label("@top".into())));
        assert_eq!(relative_edges_fit(&nodes).is_some(), fits);
    }
}

#[test]
fn path_expansion_and_input_sizes_have_explicit_budgets() {
    let (function, mut body) =
        compiled("uint8_t f(uint8_t a,uint8_t b){if(a<b)return a+b;return a;}");
    let path = Path {
        values: vec![None; body.value_types.len()],
        locals: vec![None; body.locals.len()],
        instructions: vec![],
        visited: vec![false; body.blocks.len()],
    };
    let mut exhausted = MAX_VISITS;
    assert!(tree(
        &function,
        &body,
        body.entry,
        path,
        &arguments(&function),
        &mut exhausted
    )
    .is_none());
    body.value_types.resize(MAX_VALUES + 1, Type::U8);
    assert!(alternatives(&function, &body).is_empty());
}
