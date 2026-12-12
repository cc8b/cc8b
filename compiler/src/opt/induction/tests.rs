use crate::{cfg, ir, CompileOptions};

fn pair(source: &str) -> (ir::Program, ir::Program, usize) {
    let source = format!("#include <stdint.h>\n{source}");
    let original = crate::compile_with_options(
        &source,
        &CompileOptions {
            optimize: false,
            debug_contracts: false,
            roots: None,
        },
    )
    .unwrap();
    let mut changed = original.clone();
    let mut count = 0;
    for f in &mut changed.functions {
        if let Some(body) = &mut f.cfg {
            crate::pipeline::optimize_body(body);
            count += super::reduce(body);
            crate::pipeline::optimize_body(body);
        }
    }
    cfg::verify_program(&changed).unwrap();
    (original, changed, count)
}

fn same(a: &ir::Program, b: &ir::Program, args: &[u16]) {
    assert_eq!(
        ir::evaluate_program(a, "f", args).unwrap(),
        ir::evaluate_program(b, "f", args).unwrap(),
        "{args:?}"
    );
}

#[test]
fn word_stride_recurrence_handles_every_byte_trip_count_including_zero() {
    let (a, b, n) = pair(
        "uint16_t f(uint8_t count) {
        uint16_t i=0u; uint16_t sum=0u;
        while(i<count) { sum=sum+i*3u; i++; } return sum;
    }",
    );
    assert_eq!(n, 1);
    for count in 0..=255 {
        same(&a, &b, &[count]);
    }
}

#[test]
fn modular_recurrences_preserve_word_wrap_nonunit_steps_and_decrements() {
    for update in ["i=i+3u", "i=i-1u", "i=i+257u"] {
        let (a, b, n) = pair(&format!(
            "uint16_t f(uint16_t i,uint8_t count) {{
            uint16_t sum=0u;
            while(count) {{ sum=sum+(i<<5); {update}; count--; }} return sum;
        }}"
        ));
        assert_eq!(n, 1, "{update}");
        for start in [0, 1, 31, 127, 255, 256, 32767, 32768, 65533, 65534, 65535] {
            for count in [0, 1, 2, 3, 7, 16, 255] {
                same(&a, &b, &[start, count]);
            }
        }
    }
}

#[test]
fn byte_counter_wrap_and_conditional_updates_are_not_word_recurrences() {
    for source in [
        "uint16_t f(uint8_t i,uint8_t n) { uint16_t sum=0u;
         while(n) { sum=sum+i*3u; i++; n--; } return sum; }",
        "uint16_t f(uint16_t i,uint8_t n) { uint16_t sum=0u;
         while(n) { sum=sum+i*3u; if(n&1u){i++;} n--; } return sum; }",
        "uint16_t f(uint16_t i,uint8_t n) { uint16_t sum=0u;
         while(n) { sum=sum+i*3u; i++; if(n&1u){i++;} n--; } return sum; }",
    ] {
        let (a, b, count) = pair(source);
        assert_eq!(count, 0);
        for i in [0, 1, 254, 255] {
            for n in [0, 1, 2, 3, 16] {
                same(&a, &b, &[i, n]);
            }
        }
    }
}

#[test]
fn saved_preupdate_values_are_not_replaced_with_the_current_offset() {
    let (a, b, n) = pair(
        "uint16_t f(uint16_t i,uint8_t count) {
        uint16_t sum=0u;
        while(count) { uint16_t old=i; i++; sum=sum+old*3u; count--; }
        return sum;
    }",
    );
    assert_eq!(n, 0);
    for i in [0, 255, 65535] {
        for count in [0, 1, 2, 17] {
            same(&a, &b, &[i, count]);
        }
    }
}

#[test]
fn continue_break_and_nested_loops_preserve_original_iteration_state() {
    for source in [
        "uint16_t f(uint8_t n) { uint16_t sum=0u;
         for(uint16_t i=0u;i<n;i++) { if(i==7u){break;} if(i&1u){continue;} sum=sum+i*3u; } return sum; }",
        "uint16_t f(uint8_t n) { uint16_t sum=0u;
         for(uint16_t i=0u;i<n;i++) { for(uint16_t j=0u;j<3u;j++){sum=sum+i*3u+j*5u;} } return sum; }",
    ] {
        let (a,b,_)=pair(source);
        for n in 0..32 { same(&a,&b,&[n]); }
    }
}

#[test]
fn every_word_start_satisfies_the_modular_recurrence_identity() {
    for factor in [2u16, 3, 28, 256, 32767, 65535] {
        for step in [1u16, 3, 257, 65535] {
            for start in 0..=65535u16 {
                assert_eq!(
                    start.wrapping_add(step).wrapping_mul(factor),
                    start
                        .wrapping_mul(factor)
                        .wrapping_add(step.wrapping_mul(factor))
                );
            }
        }
    }
}
