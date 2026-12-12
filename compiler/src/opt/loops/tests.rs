use super::*;
use crate::cfg::{self, Block, ContractKind, MemoryKind, ValueConstraint};
use crate::ir::{Instruction, Program};
use crate::Span;

fn graph(edges: Vec<Terminator>) -> Body {
    let mut blocks: Vec<_> = edges
        .into_iter()
        .map(|terminator| Block {
            instructions: Vec::new(),
            terminator,
        })
        .collect();
    blocks[0].instructions.push(Inst::Value(Instruction {
        dest: 0,
        ty: Type::U8,
        kind: InstKind::Param(0),
        span: Span::default(),
    }));
    Body {
        locals: Vec::new(),
        value_types: vec![Type::U8],
        blocks,
        entry: 0,
    }
}

fn branch(then_block: usize, else_block: usize) -> Terminator {
    Terminator::Branch {
        condition: 0,
        then_block,
        else_block,
    }
}

#[test]
fn natural_loops_combine_latches_and_ignore_unreachable_predecessors() {
    let body = graph(vec![
        Terminator::Jump(1),
        branch(2, 3),
        Terminator::Jump(1),
        Terminator::Jump(1),
        Terminator::Jump(1), // Unreachable edge is not an extra loop entry.
    ]);
    let analysis = analyze(&body);
    assert_eq!(analysis.loops.len(), 1);
    let natural = &analysis.loops[0];
    assert_eq!(natural.header, 1);
    assert_eq!(natural.blocks, BTreeSet::from([1, 2, 3]));
    assert_eq!(natural.latches, BTreeSet::from([2, 3]));
    assert_eq!(natural.preheader, Some(0));
    assert_eq!(analysis.predecessors[1], BTreeSet::from([0, 2, 3]));
    assert!(analysis.dominators[4].is_empty());
}

#[test]
fn nested_loops_precede_outer_loops_and_irreducible_cycles_are_skipped() {
    let body = graph(vec![
        Terminator::Jump(1),
        branch(2, 6),
        Terminator::Jump(3),
        branch(4, 5),
        Terminator::Jump(3),
        Terminator::Jump(1),
        Terminator::Return(0),
    ]);
    let loops = analyze(&body).loops;
    assert_eq!(loops.len(), 2);
    assert_eq!((loops[0].header, loops[0].preheader), (3, Some(2)));
    assert_eq!(loops[0].blocks, BTreeSet::from([3, 4]));
    assert_eq!((loops[1].header, loops[1].preheader), (1, Some(0)));
    assert_eq!(loops[1].blocks, BTreeSet::from([1, 2, 3, 4, 5]));
    let irreducible = graph(vec![branch(1, 2), Terminator::Jump(2), Terminator::Jump(1)]);
    assert!(analyze(&irreducible).loops.is_empty());
    let conditional_entry = graph(vec![
        branch(1, 2),
        Terminator::Jump(1),
        Terminator::Return(0),
    ]);
    assert_eq!(analyze(&conditional_entry).loops[0].preheader, None);
}

fn move_source(source: &str) -> (Program, Program, usize) {
    let original = crate::parser::parse(source).unwrap();
    cfg::verify_program(&original).unwrap();
    let mut moved = original.clone();
    let count = licm(moved.functions[0].cfg.as_mut().unwrap());
    cfg::verify_program(&moved).unwrap();
    (original, moved, count)
}

fn compare(programs: &(Program, Program, usize), arguments: &[u16]) {
    let original = cfg::execute_program(&programs.0, "f", arguments);
    let moved = cfg::execute_program(&programs.1, "f", arguments);
    match (original, moved) {
        (Ok(a), Ok(b)) => {
            assert_eq!(a.return_value, b.return_value, "arguments {arguments:?}");
            assert_eq!(a.output, b.output, "arguments {arguments:?}");
        }
        (Err(a), Err(b)) => assert_eq!(a, b),
        (a, b) => panic!("different evaluation for {arguments:?}: {a:?} vs {b:?}"),
    }
}

fn definition_block(body: &Body, predicate: impl Fn(&Inst) -> bool) -> usize {
    body.blocks
        .iter()
        .position(|block| block.instructions.iter().any(&predicate))
        .unwrap()
}

#[test]
fn unsigned_invariant_chain_and_initialized_local_load_move_in_dependency_order() {
    let programs = move_source(
        "uint16_t f(uint16_t n,uint16_t salt){uint16_t result=0;
         while(n){result=result+(salt*3u+7u);n--;}return result;}",
    );
    assert!(programs.2 > 0);
    let body = programs.1.functions[0].cfg.as_ref().unwrap();
    let natural = &analyze(body).loops[0];
    let multiplication = definition_block(body, |inst| {
        matches!(
            inst,
            Inst::Value(Instruction {
                kind: InstKind::Binary { op: BinOp::Mul, .. },
                ..
            })
        )
    });
    assert_eq!(Some(multiplication), natural.preheader);
    for n in 0..=8 {
        for salt in (0..=255).chain([256, 32767, 32768, 65535]) {
            compare(&programs, &[n, salt]);
        }
    }
    // Repeated runs are deterministic and moving again is a fixed point.
    let mut again = programs.1.clone();
    assert_eq!(licm(again.functions[0].cfg.as_mut().unwrap()), 0);
    assert_eq!(again, programs.1);
}

#[test]
fn nested_motion_keeps_outer_iteration_values_inside_the_outer_loop() {
    let programs = move_source(
        "uint16_t f(uint16_t n,uint16_t m,uint16_t salt){uint16_t result=0;
         while(n){uint16_t j=m;while(j){result=result+salt*3u+n*5u;j--;}n--;}
         return result;}",
    );
    let body = programs.1.functions[0].cfg.as_ref().unwrap();
    let analysis = analyze(body);
    assert_eq!(analysis.loops.len(), 2);
    let inner_preheader = analysis.loops[0].preheader.unwrap();
    let outer_preheader = analysis.loops[1].preheader.unwrap();
    let n_local = body
        .locals
        .iter()
        .position(|local| local.name == "n")
        .unwrap();
    assert!(body.blocks[inner_preheader]
        .instructions
        .iter()
        .any(|inst| matches!(inst, Inst::Load { local, .. } if *local == n_local)));
    assert!(body.blocks[outer_preheader]
        .instructions
        .iter()
        .all(|inst| !matches!(inst, Inst::Load { local, .. } if *local == n_local)));
    for n in 0..=5 {
        for m in 0..=5 {
            for salt in [0, 1, 255, 256, 32768, 65535] {
                compare(&programs, &[n, m, salt]);
            }
        }
    }
}

#[test]
fn signed_overflow_and_variable_shifts_are_not_speculated_on_zero_iterations() {
    for (expression, bad_value, other) in [
        ("x+1", 32767, "int16_t"),
        ("-x", 32768, "int16_t"),
        ("x<<count", 1, "uint16_t"),
        ("x>>count", 1, "uint16_t"),
    ] {
        let programs = move_source(&format!(
            "{other} f(uint16_t n,{other} x,uint16_t count){{{other} result=0;
             while(n){{result={expression};n--;}}return result;}}"
        ));
        compare(&programs, &[0, bad_value, 16]);
        assert_eq!(
            cfg::execute_program(&programs.1, "f", &[0, bad_value, 16])
                .unwrap()
                .return_value,
            0
        );
        let body = programs.1.functions[0].cfg.as_ref().unwrap();
        let natural = &analyze(body).loops[0];
        assert!(
            natural
                .blocks
                .iter()
                .any(
                    |&block| body.blocks[block].instructions.iter().any(|inst| matches!(
                        inst,
                        Inst::Value(Instruction {
                            kind: InstKind::Unary { .. }
                                | InstKind::Binary {
                                    op: BinOp::Shl | BinOp::Shr,
                                    ..
                                },
                            ..
                        })
                    ) || matches!(
                        inst,
                        Inst::Value(Instruction {
                            ty: Type::I16,
                            kind: InstKind::Binary { op: BinOp::Add, .. },
                            ..
                        })
                    ))
                ),
            "{expression}"
        );
        compare(&programs, &[3, 3, 1]);
    }
}

#[test]
fn changing_and_conditionally_initialized_locals_stay_inside_the_loop() {
    let programs = move_source(
        "uint16_t f(uint16_t n,uint16_t flag){uint16_t result=0;
         while(n){if(flag){uint16_t temporary=n+7u;result=result+temporary*3u;}n--;}
         return result;}",
    );
    let body = programs.1.functions[0].cfg.as_ref().unwrap();
    let natural = &analyze(body).loops[0];
    for (local, _) in body
        .locals
        .iter()
        .enumerate()
        .filter(|(_, l)| l.name == "temporary" || l.name == "n")
    {
        assert!(body.blocks[natural.preheader.unwrap()]
            .instructions
            .iter()
            .all(|inst| !matches!(inst, Inst::Load { local: loaded, .. } if *loaded == local)));
    }
    for n in 0..=12 {
        for flag in [0, 1] {
            compare(&programs, &[n, flag]);
        }
    }
}

#[test]
fn effects_and_refinement_snapshots_never_move() {
    let mut program = crate::parser::parse(
        "uint16_t data[1]={3};uint16_t f(uint16_t n,uint16_t x){uint16_t result=0;
         while(n){/*@ assume(x<16u); @*/result=peekw(16384)+data[0];
         data[0]=result;pokew(16384,result);n--;}return result;}",
    )
    .unwrap();
    let body = program.functions[0].cfg.as_mut().unwrap();
    // Add a resolved runtime guard too: the motion pass accepts either stage.
    let contract = body
        .blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .find_map(|inst| match inst {
            Inst::Contract {
                condition,
                site,
                span,
                kind: ContractKind::Assume,
            } => Some((*condition, *site, *span)),
            _ => None,
        })
        .unwrap();
    let block = definition_block(body, |inst| matches!(inst, Inst::Contract { .. }));
    body.blocks[block].instructions.push(Inst::Assert {
        condition: contract.0,
        site: contract.1,
        span: contract.2,
    });
    let positions: Vec<_> = body
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(block, b)| {
            b.instructions
                .iter()
                .filter(|inst| {
                    matches!(
                        inst,
                        Inst::Contract { .. }
                            | Inst::Assert { .. }
                            | Inst::Refine { .. }
                            | Inst::Peek { .. }
                            | Inst::Poke { .. }
                            | Inst::ArrayLoad { .. }
                            | Inst::ArrayStore { .. }
                    )
                })
                .cloned()
                .map(move |inst| (block, inst))
        })
        .collect();
    assert!(licm(body) > 0);
    for (block, inst) in positions {
        assert!(body.blocks[block].instructions.contains(&inst));
    }
    cfg::verify_program(&program).unwrap();
}

#[test]
fn load_without_a_dominating_initialization_is_not_speculated() {
    let mut body = graph(vec![
        Terminator::Jump(1),
        branch(2, 3),
        Terminator::Jump(1),
        Terminator::Return(0),
    ]);
    body.locals.push(cfg::Local {
        name: "uninitialized".into(),
        ty: Type::U16,
    });
    let dest = body.new_value(Type::U16);
    let load = Inst::Load {
        dest,
        local: 0,
        span: Span::default(),
    };
    body.blocks[2].instructions.push(load.clone());
    assert_eq!(licm(&mut body), 0);
    assert_eq!(body.blocks[2].instructions, vec![load]);
    // Keep this deliberately uninitialized IR case separate from source tests:
    // the frontend correctly rejects reachable uses before definite assignment.
}

#[test]
fn speculation_whitelist_requires_valid_shift_counts_and_keeps_guards() {
    let value = |ty, kind| {
        Inst::Value(Instruction {
            dest: 2,
            ty,
            kind,
            span: Span::default(),
        })
    };
    let shift = |ty, op| value(ty, InstKind::Binary { op, lhs: 0, rhs: 1 });
    for ty in [Type::U8, Type::U16, Type::I16] {
        for count in [0, u16::from(ty.bits()) - 1, u16::from(ty.bits()), 65535] {
            let constants = [None, Some(count), None];
            assert_eq!(
                total(&shift(ty, BinOp::Shl), &constants, &[], &[]),
                ty != Type::I16 && count < u16::from(ty.bits())
            );
            assert_eq!(
                total(&shift(ty, BinOp::Shr), &constants, &[], &[]),
                count < u16::from(ty.bits())
            );
        }
    }
    for inst in [
        Inst::Peek {
            dest: 2,
            address: 0,
            kind: MemoryKind::Byte,
            span: Span::default(),
        },
        Inst::Refine {
            dest: 2,
            value: 0,
            constraint: ValueConstraint::full(Type::U16),
            span: Span::default(),
        },
        Inst::Assert {
            condition: 0,
            site: 1,
            span: Span::default(),
        },
    ] {
        assert!(!total(&inst, &[None; 3], &[], &[]));
    }
}
