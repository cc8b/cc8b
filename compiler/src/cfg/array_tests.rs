use super::*;
use crate::{compile, parser, search};

#[test]
fn array_verifier_resolves_objects_and_rejects_malformed_types_and_stores() {
    let original = parser::parse("#include <stdint.h>\nuint16_t table[2]={1,2}; uint16_t f(uint16_t i){table[i]=7;return table[i];}").unwrap();
    verify_program(&original).unwrap();
    let reject = |program: &Program, message: &str| {
        assert!(verify_program(program)
            .unwrap_err()
            .message
            .contains(message));
    };
    let mut program = original.clone();
    program.arrays.clear();
    reject(&program, "unknown array");
    let mut program = original.clone();
    program.arrays[0].read_only = true;
    reject(&program, "const array");
    let mut program = original.clone();
    program.arrays[0].element_type = Type::U8;
    reject(&program, "element type disagrees");
    let mut program = original.clone();
    program.arrays[0].name = "f".into();
    reject(&program, "duplicate");
    for values in [vec![], vec![0; 32768]] {
        let mut program = original.clone();
        program.arrays[0].values = values;
        reject(&program, "invalid array");
    }
    let mut program = original.clone();
    program.arrays[0].element_type = Type::U8;
    program.arrays[0].values[0] = 256;
    reject(&program, "invalid array");
    let mut program = original;
    let body = program.functions[0].cfg.as_mut().unwrap();
    for inst in body.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
        if let Inst::ArrayStore { element_type, .. } = inst {
            *element_type = Type::BytePtr;
        }
    }
    reject(&program, "array store needs");
}

#[test]
fn signed_negative_indices_do_not_become_valid_large_unsigned_offsets() {
    let source = "#include <stdint.h>\nuint8_t table[40000u]; uint8_t f(int16_t i){return table[i];} uint8_t g(uint16_t i){return table[i];}";
    for program in [
        parser::parse(source).unwrap(),
        compile(source, true).unwrap(),
    ] {
        for index in [0x8000, 0x8001, 0xffff] {
            assert!(execute_program(&program, "f", &[index])
                .unwrap_err()
                .0
                .contains("out of bounds"));
        }
        assert_eq!(
            execute_program(&program, "g", &[32768])
                .unwrap()
                .return_value,
            0
        );
        assert_eq!(
            execute_program(&program, "g", &[39999])
                .unwrap()
                .return_value,
            0
        );
        assert!(execute_program(&program, "g", &[40000]).is_err());
    }
}

#[test]
fn calls_share_array_mutation_but_each_execution_starts_a_fresh_program() {
    let source = "#include <stdint.h>\nuint16_t state[2]={3,5}; uint16_t step(uint16_t v){state[0]=state[0]+v;return state[0];} uint16_t f(uint16_t v){uint16_t first=step(v);uint16_t second=step(v);return first+second+state[1];}";
    for program in [
        parser::parse(source).unwrap(),
        compile(source, false).unwrap(),
        compile(source, true).unwrap(),
    ] {
        for _ in 0..2 {
            for value in [0u16, 1, 255, 256, 32767, 65535] {
                let expected = value.wrapping_mul(3).wrapping_add(11);
                assert_eq!(
                    execute_program(&program, "f", &[value])
                        .unwrap()
                        .return_value,
                    expected
                );
            }
        }
    }
}

#[test]
fn deleting_unused_array_load_preserves_index_expression_io() {
    let source = "#include <stdint.h>\n#include <eightbit.h>\nconst uint8_t table[2]={3,7}; uint16_t index(void){poke(0x4000u,9);return 1;} uint8_t main(void){table[index()];return peek(0x4000u);}";
    let program = compile(source, true).unwrap();
    assert!(program.arrays.is_empty());
    assert_eq!(program.functions.len(), 1);
    let mut memory = [0; 65536];
    let result = execute_program_with_memory(&program, "main", &[], &mut memory).unwrap();
    assert_eq!(result.return_value, 9);
    assert_eq!(memory[0x4000], 9);
}

#[test]
fn table_constants_fold_across_inline_calls_and_prune_dead_recursion() {
    let source = "#include <stdint.h>\nconst uint8_t enabled[2]={0,1}; uint8_t recursive(void){return recursive();} uint8_t lookup(uint8_t i){return enabled[i];} uint8_t main(void){if(lookup(0)){return recursive();}return lookup(1);}";
    let program = compile(source, true).unwrap();
    assert!(program.arrays.is_empty());
    assert_eq!(program.functions.len(), 1);
    assert_eq!(
        execute_program(&program, "main", &[]).unwrap().return_value,
        1
    );
    assert!(compile(source, false).is_err());
}

#[test]
fn loop_table_reads_keep_changing_indices_and_mutable_values() {
    let source = "#include <stdint.h>\nconst uint16_t table[5]={1,3,7,15,31};uint16_t state[1]={2};uint16_t f(uint8_t n){uint8_t i=0;uint16_t sum=0;while(i<n){sum=sum+table[i]+state[0];state[0]=state[0]+1u;i++;}return sum;}";
    let original = parser::parse(source).unwrap();
    let program = compile(source, true).unwrap();
    for (n, expected) in [0, 3, 9, 20, 40, 77].into_iter().enumerate() {
        assert_eq!(
            execute_program(&original, "f", &[n as u16])
                .unwrap()
                .return_value,
            expected
        );
        assert_eq!(
            execute_program(&program, "f", &[n as u16])
                .unwrap()
                .return_value,
            expected
        );
    }
}

#[test]
fn evolutionary_search_preserves_referenced_objects_and_cfg_baseline() {
    let source = "#include <stdint.h>\nconst uint16_t table[3]={1,257,65535u};uint16_t f(uint8_t i){return table[i];}";
    let program = compile(source, true).unwrap();
    for objective in [search::Objective::Size, search::Objective::Speed] {
        let output = search::optimize_program(
            &program,
            &search::Options {
                objective,
                budget: 8,
                seed: 1,
            },
        )
        .unwrap();
        assert_eq!(output.program.arrays, program.arrays);
        assert_eq!(output.reports[0].evaluations, 1);
        for (index, expected) in [1, 257, 65535].into_iter().enumerate() {
            assert_eq!(
                execute_program(&output.program, "f", &[index as u16])
                    .unwrap()
                    .return_value,
                expected
            );
        }
    }
}
