use crate::cfg::{self, Inst};
use crate::ir::{self, BinOp, Function, InstKind, Program, Type};

fn compile(body: &str) -> Program {
    crate::compile(&format!("#include <stdint.h>\n{body}"), true).unwrap()
}

fn binary_types(function: &Function, operation: BinOp) -> Vec<Type> {
    let values: Vec<_> = match &function.cfg {
        Some(body) => body
            .blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .filter_map(|i| match i {
                Inst::Value(value) => Some(value),
                _ => None,
            })
            .collect(),
        None => function.instructions.iter().collect(),
    };
    values
        .into_iter()
        .filter(|i| matches!(i.kind, InstKind::Binary { op, .. } if op == operation))
        .map(|i| i.ty)
        .collect()
}

#[test]
fn constrained_word_return_uses_byte_multiply_without_changing_abi() {
    let p = compile("uint16_t f(uint16_t x) { /*@ assume(x < 16u); @*/ return x * 3u; }");
    let f = &p.functions[0];
    assert!(f.cfg.is_none());
    assert_eq!(f.params[0].ty, Type::U16);
    assert_eq!(f.return_type, Type::U16);
    assert_eq!(f.value_type(f.return_value), Type::U16);
    assert_eq!(binary_types(f, BinOp::Mul), [Type::U8]);
    for x in 0..16 {
        assert_eq!(ir::evaluate(f, &[x]).unwrap(), x * 3);
    }
}

#[test]
fn ordinary_masks_and_promotions_also_supply_range_facts() {
    let p = compile("uint16_t f(uint16_t x) { return (x & 15u) * 3u; }");
    let f = &p.functions[0];
    assert_eq!(binary_types(f, BinOp::And), [Type::U8]);
    assert_eq!(binary_types(f, BinOp::Mul), [Type::U8]);
    for x in 0..=65535 {
        assert_eq!(ir::evaluate(f, &[x]).unwrap(), (x & 15) * 3);
    }
}

#[test]
fn result_range_is_required_even_when_each_operand_fits_in_a_byte() {
    let p = compile(
        "uint16_t add(uint8_t x, uint8_t y) { return x + y; }
         uint16_t sub(uint16_t x) { /*@ assume(x < 16u); @*/ return x - 1u; }
         uint16_t product(uint16_t x) { /*@ assume(x < 256u); @*/ return x * 3u; }",
    );
    assert_eq!(binary_types(&p.functions[0], BinOp::Add), [Type::I16]);
    assert_eq!(binary_types(&p.functions[1], BinOp::Sub), [Type::U16]);
    assert_eq!(binary_types(&p.functions[2], BinOp::Mul), [Type::U16]);
    assert_eq!(ir::evaluate(&p.functions[0], &[255, 255]).unwrap(), 510);
    assert_eq!(ir::evaluate(&p.functions[1], &[0]).unwrap(), 65535);
    assert_eq!(ir::evaluate(&p.functions[2], &[255]).unwrap(), 765);
}

#[test]
fn shifts_preserve_high_input_bits_and_original_legal_counts() {
    let p = compile(
        "uint16_t wide(uint16_t x) { /*@ assume(x < 512u); @*/ return x >> 1; }
         uint16_t small(uint16_t x) { /*@ assume(x < 256u); @*/ return x >> 1; }
         uint16_t high_count(uint16_t x) { /*@ assume(x < 256u); @*/ return x >> 8; }
         uint16_t variable(uint16_t x, uint16_t n) {
             /*@ assume(x < 256u); @*/ /*@ assume(n < 16u); @*/ return x >> n;
         }",
    );
    assert_eq!(binary_types(&p.functions[0], BinOp::Shr), [Type::U16]);
    assert_eq!(binary_types(&p.functions[1], BinOp::Shr), [Type::U8]);
    assert_eq!(binary_types(&p.functions[2], BinOp::Shr), [Type::U16]);
    assert_eq!(binary_types(&p.functions[3], BinOp::Shr), [Type::U16]);
    for x in 0..512 {
        assert_eq!(ir::evaluate(&p.functions[0], &[x]).unwrap(), x >> 1);
    }
    for x in 0..256 {
        for n in 0..16 {
            assert_eq!(ir::evaluate(&p.functions[3], &[x, n]).unwrap(), x >> n);
        }
    }
}

#[test]
fn signed_nonnegative_ranges_narrow_but_negative_right_shifts_stay_signed() {
    let p = compile(
        "int16_t positive(int16_t x) {
             /*@ assume(x >= 0 && x < 16); @*/ return x * 3;
         }
         int16_t negative(int16_t x) {
             /*@ assume(x >= -16 && x < 0); @*/ return x >> 1;
         }",
    );
    assert_eq!(binary_types(&p.functions[0], BinOp::Mul), [Type::U8]);
    assert_eq!(binary_types(&p.functions[1], BinOp::Shr), [Type::I16]);
    for x in -16i16..0 {
        assert_eq!(
            ir::evaluate(&p.functions[1], &[x as u16]).unwrap(),
            (x >> 1) as u16
        );
    }
}

#[test]
fn debug_guards_and_previous_uses_keep_original_width() {
    let p = crate::compile_with_options(
        "#include <stdint.h>\n#include <eightbit.h>\n
         uint16_t f(uint16_t x) {
             pokew(0x6000u, x * 3u);
             /*@ assume(x < 16u); @*/ return x * 3u;
         }",
        &crate::CompileOptions {
            optimize: true,
            debug_contracts: true,
            roots: None,
        },
    )
    .unwrap();
    cfg::verify_program(&p).unwrap();
    let f = &p.functions[0];
    assert_eq!(binary_types(f, BinOp::Mul), [Type::U16, Type::U8]);
    let body = f.cfg.as_ref().unwrap();
    assert!(body
        .blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .any(|i| matches!(i, Inst::Assert { .. })));
    assert!(body
        .blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .any(|i| matches!(
            i,
            Inst::Compare {
                operand_type: Type::U16,
                ..
            }
        )));
    for x in 0..16 {
        assert_eq!(ir::evaluate_program(&p, "f", &[x]).unwrap(), x * 3);
    }
    assert!(ir::evaluate_program(&p, "f", &[0x101]).is_err());
}

#[test]
fn changing_local_and_loop_values_do_not_inherit_old_assumptions() {
    let p = compile(
        "uint16_t change(uint16_t x, uint16_t y) {
             /*@ assume(x < 16u); @*/ x = y; return x * 3u;
         }
         uint16_t loop(uint16_t x, uint8_t n) {
             /*@ assume(x < 16u); @*/
             while (n != 0) { x = x + 40u; n = n - 1; }
             return x * 3u;
         }",
    );
    assert_eq!(binary_types(&p.functions[0], BinOp::Mul), [Type::U16]);
    assert_eq!(binary_types(&p.functions[1], BinOp::Mul), [Type::U16]);
    assert_eq!(ir::evaluate_program(&p, "change", &[1, 300]).unwrap(), 900);
    assert_eq!(ir::evaluate_program(&p, "loop", &[15, 5]).unwrap(), 645);
}

#[test]
fn conjunction_scaffolding_disappears_after_release_contract_resolution() {
    let p = compile(
        "uint16_t f(uint16_t x) {
             /*@ assume(x >= 1000u && x < 1016u); @*/ return x - 1000u;
         }",
    );
    let f = &p.functions[0];
    assert!(f.cfg.is_none());
    assert_eq!(binary_types(f, BinOp::Sub), [Type::U8]);
    for x in 1000..1016 {
        assert_eq!(ir::evaluate(f, &[x]).unwrap(), x - 1000);
    }
}

#[test]
fn narrow_array_offsets_keep_full_word_data_and_pointer_conversions() {
    let p = compile(
        "#include <eightbit.h>\n
         uint16_t slots[256];
         uint16_t f(uint16_t x) {
             uint16_t index = (uint16_t)(uint8_t)(x & 127u);
             slots[index] = x;
             return slots[index];
         }
         uint16_t address(uint16_t x) { return addrof(toptr(x & 255u)); }",
    );
    let body = p.functions[0].cfg.as_ref().unwrap();
    for inst in body.blocks.iter().flat_map(|b| &b.instructions) {
        if let Inst::ArrayLoad { index, .. } | Inst::ArrayStore { index, .. } = inst {
            assert_eq!(body.value_types[*index], Type::U8);
        }
    }
    cfg::verify_program(&p).unwrap();
    for x in [0, 1, 127, 128, 255, 256, 32768, 65535] {
        assert_eq!(ir::evaluate_program(&p, "f", &[x]).unwrap(), x);
        assert_eq!(ir::evaluate_program(&p, "address", &[x]).unwrap(), x & 255);
    }
}

#[test]
fn existing_array_examples_do_not_pay_for_redundant_word_index_copies() {
    let p = crate::compile(include_str!("../../../examples/array_kernels.c"), true).unwrap();
    let output = crate::mos6502::emit_program(&p).unwrap();
    for (name, bytes) in [
        ("tile_color", 13),
        ("advance_voice", 75),
        ("set_voice_level", 26),
    ] {
        let stats = output.functions.iter().find(|s| s.name == name).unwrap();
        assert!(
            stats.code_bytes <= bytes,
            "{}: {} bytes > {bytes}",
            name,
            stats.code_bytes
        );
    }
}
