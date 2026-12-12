use super::*;
use crate::{compile_with_options, CompileOptions};

#[test]
fn resolved_scalar_assumptions_keep_the_existing_instruction_selector() {
    let plain = crate::compile(
        "#include <stdint.h>\nuint8_t f(uint8_t x){return (uint8_t)(x*3u);}",
        true,
    )
    .unwrap();
    let source =
        "#include <stdint.h>\nuint8_t f(uint8_t x){/*@ assume(x<16u); @*/return (uint8_t)(x*3u);}";
    let release = compiled(source, true, false).unwrap();
    assert!(release.functions[0].cfg.is_none());
    let before = crate::mos6502::emit_program(&plain).unwrap();
    let after = crate::mos6502::emit_program(&release).unwrap();
    assert_eq!(
        after.functions[0].code_bytes,
        before.functions[0].code_bytes
    );
    assert_eq!(after.functions[0].scratch_bytes, 0);
    let debug = compiled(source, true, true).unwrap();
    assert_eq!(checks(&debug), 1);
    assert!(debug.functions[0].cfg.is_some());
}

#[test]
fn proved_refinements_add_no_copy_to_computed_array_indices() {
    let prefix = "#include <stdint.h>\nuint16_t a[300];uint16_t f(uint16_t x){uint16_t i=x&127u;";
    let plain = crate::compile(&format!("{prefix}return a[i];}}"), true).unwrap();
    let proven = compiled(
        &format!("{prefix}/*@ prove(i<128u); @*/return a[i];}}"),
        true,
        true,
    )
    .unwrap();
    assert_eq!(checks(&proven), 0);
    let plain = crate::mos6502::emit_program(&plain).unwrap();
    let proven = crate::mos6502::emit_program(&proven).unwrap();
    assert_eq!(
        plain.functions[0].code_bytes,
        proven.functions[0].code_bytes
    );
    assert_eq!(
        plain.functions[0].scratch_bytes,
        proven.functions[0].scratch_bytes
    );
}

fn compiled(source: &str, optimize: bool, debug: bool) -> Result<Program, Diagnostic> {
    compile_with_options(
        source,
        &CompileOptions {
            optimize,
            debug_contracts: debug,
            roots: None,
        },
    )
}
fn checks(program: &Program) -> usize {
    program
        .functions
        .iter()
        .filter_map(|f| f.cfg.as_ref())
        .flat_map(|b| &b.blocks)
        .flat_map(|b| &b.instructions)
        .filter(|i| matches!(i, Inst::Assert { .. }))
        .count()
}

#[test]
fn exact_assumptions_never_discharge_their_own_check_or_change_earlier_values() {
    let source="#include <stdint.h>\nuint16_t f(uint16_t x){uint16_t before=x+1u;/*@ assume(x==7u); @*/return before+x;}";
    for optimize in [false, true] {
        let debug = compiled(source, optimize, true).unwrap();
        assert_eq!(checks(&debug), 1);
        assert_eq!(
            cfg::execute_program(&debug, "f", &[7])
                .unwrap()
                .return_value,
            15
        );
        for value in [0, 6, 8, 127, 255, 256, 32768, 65535] {
            assert!(cfg::execute_program(&debug, "f", &[value])
                .unwrap_err()
                .0
                .contains("contract failed"));
        }
        assert_eq!(checks(&compiled(source, optimize, false).unwrap()), 0);
    }
}

#[test]
fn proven_conjunctions_use_prior_contracts_and_keep_only_the_original_guard() {
    let source="#include <stdint.h>\nuint16_t f(uint16_t x,uint16_t y){/*@ assume(x<128u && y<64u); @*//*@ prove(x<256u && y<128u); @*/return x+y;}";
    for optimize in [false, true] {
        let program = compiled(source, optimize, true).unwrap();
        assert_eq!(checks(&program), 1);
        assert_eq!(
            cfg::execute_program(&program, "f", &[127, 63])
                .unwrap()
                .return_value,
            190
        );
        assert!(cfg::execute_program(&program, "f", &[128, 0]).is_err());
        assert!(cfg::execute_program(&program, "f", &[0, 64]).is_err());
    }
}

#[test]
fn assignments_branch_joins_and_loop_updates_do_not_inherit_old_contracts() {
    for source in [
        "#include <stdint.h>\nuint16_t f(uint16_t x){/*@ assume(x<128u); @*/x=500;/*@ prove(x<128u); @*/return x;}",
        "#include <stdint.h>\nuint16_t f(uint16_t x,uint8_t flag){if(flag){/*@ assume(x<128u); @*/}/*@ prove(x<128u); @*/return x;}",
        "#include <stdint.h>\nuint16_t f(uint16_t x,uint8_t count){/*@ assume(x<128u); @*/while(count){x=x+1u;count--;}/*@ prove(x<128u); @*/return x;}",
    ]{
        for optimize in [false,true]{assert!(compiled(source,optimize,true).is_err(),"{source}");}
    }
}

#[test]
fn signed_bits_and_masks_prove_only_the_supported_domain() {
    let source="#include <stdint.h>\nuint16_t f(int16_t x,uint16_t bits){/*@ assume(x>=0 && x<128 && (bits&0xff80u)==0u); @*//*@ prove(x<256 && bits<128u); @*/return (uint16_t)x+bits;}";
    for optimize in [false, true] {
        let program = compiled(source, optimize, true).unwrap();
        assert_eq!(checks(&program), 1);
        assert_eq!(
            cfg::execute_program(&program, "f", &[127, 127])
                .unwrap()
                .return_value,
            254
        );
        for args in [[65535, 0], [32768, 0], [128, 0], [0, 128], [0, 32768]] {
            assert!(cfg::execute_program(&program, "f", &args).is_err());
        }
    }
}

#[test]
fn numeric_false_and_dead_contracts_have_reachability_aware_diagnostics() {
    for optimize in [false, true] {
        let good="#include <stdint.h>\nuint16_t f(void){/*@ prove(1u<2u); @*/if(0){/*@ assume(2u>3u); @*/}return 9;}";
        assert_eq!(checks(&compiled(good, optimize, true).unwrap()), 0);
        let bad = "#include <stdint.h>\nuint16_t f(void){/*@ assume(2u>3u); @*/return 9;}";
        assert!(compiled(bad, optimize, false)
            .unwrap_err()
            .message
            .contains("provably false"));
        let unknown =
            "#include <stdint.h>\nuint16_t f(uint16_t x){/*@ prove(x<128u); @*/return x;}";
        assert!(compiled(unknown, optimize, true)
            .unwrap_err()
            .message
            .contains("could not prove"));
    }
}

#[test]
fn comparison_proofs_match_all_word_patterns_in_constrained_signed_and_unsigned_sets() {
    for ty in [Type::U16, Type::I16] {
        for constraint in [
            interval(ty, 0, 127),
            interval(ty, 32768, 65535),
            Facts {
                intervals: vec![(0, 127), (65500, 65535)],
                ..Facts::full(ty)
            },
            Facts {
                known_zero: 0xff80,
                ..Facts::full(ty)
            },
        ] {
            for constant in [0, 1, 127, 128, 255, 32767, 32768, 65535] {
                let rhs = Facts::singleton(constant, ty);
                for op in [
                    CompareOp::Eq,
                    CompareOp::Ne,
                    CompareOp::Lt,
                    CompareOp::Le,
                    CompareOp::Gt,
                    CompareOp::Ge,
                ] {
                    if let Some(expected) = compare(op, ty, &constraint, &rhs) {
                        for value in 0..=65535 {
                            if constraint.contains(value) {
                                assert_eq!(
                                    cfg::compare(op, ty, value, constant) != 0,
                                    expected,
                                    "{ty:?} {op:?} {value} {constant}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
