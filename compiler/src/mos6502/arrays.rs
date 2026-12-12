//! Linker-placed initialized objects. Native addresses are relocation values,
//! never host pointers, and data bytes do not inflate function code costs.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub(super) struct ArrayInfo {
    pub label: String,
    pub element_type: Type,
    pub length: usize,
    pub read_only: bool,
}

pub(super) type ArrayMap = BTreeMap<String, ArrayInfo>;

pub(super) struct Data {
    pub arrays: ArrayMap,
    pub nodes: Vec<Node>,
    pub bytes: u32,
}

pub(super) fn layout(program: &Program) -> Result<Data, String> {
    let mut data = Data {
        arrays: BTreeMap::new(),
        nodes: Vec::new(),
        bytes: 0,
    };
    let mut symbols: BTreeSet<_> = program
        .functions
        .iter()
        .map(|function| format!("_{}", function.name))
        .collect();
    let mut next_symbol = 0usize;
    for array in &program.arrays {
        if !matches!(array.element_type, Type::U8 | Type::U16 | Type::I16) {
            return Err(format!(
                "array '{}' has an unsupported element type",
                array.name
            ));
        }
        let size = array
            .values
            .len()
            .checked_mul(width(array.element_type))
            .filter(|size| (1..=65535).contains(size))
            .ok_or_else(|| format!("array '{}' must occupy 1..65535 native bytes", array.name))?;
        let label = loop {
            let candidate = format!("__eightbit_array_{next_symbol}");
            next_symbol += 1;
            if symbols.insert(candidate.clone()) {
                break candidate;
            }
        };
        if data
            .arrays
            .insert(
                array.name.clone(),
                ArrayInfo {
                    label: label.clone(),
                    element_type: array.element_type,
                    length: array.values.len(),
                    read_only: array.read_only,
                },
            )
            .is_some()
        {
            return Err(format!("array '{}' is defined more than once", array.name));
        }
        data.bytes = data
            .bytes
            .checked_add(size as u32)
            .filter(|bytes| *bytes <= 65536)
            .ok_or("arrays exceed the native 16-bit address space")?;
        let mut bytes = Vec::with_capacity(size);
        for value in &array.values {
            bytes.push(*value as u8);
            if width(array.element_type) == 2 {
                bytes.push((value >> 8) as u8);
            }
        }
        data.nodes.push(Node::Blank);
        data.nodes.push(Node::Directive(Directive::Segment(
            if array.read_only { "RODATA" } else { "DATA" }.into(),
        )));
        data.nodes.push(Node::Comment(format!(
            "array {}: {size} initialized bytes",
            array.name
        )));
        data.nodes.push(Node::Label(label));
        data.nodes.push(Node::Directive(Directive::Bytes(bytes)));
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::{Block, Body, Inst, Terminator};
    use crate::ir::{Array, Instruction, Param};
    use crate::Span;

    #[test]
    fn initialized_data_is_little_endian_and_separate_from_instruction_costs() {
        let program = Program {
            functions: vec![],
            arrays: vec![
                Array {
                    name: "bytes".into(),
                    element_type: Type::U8,
                    values: vec![0, 255, 128],
                    read_only: true,
                    span: Span::default(),
                },
                Array {
                    name: "words".into(),
                    element_type: Type::I16,
                    values: vec![0x1234, 0x8000, 0xffff],
                    read_only: false,
                    span: Span::default(),
                },
            ],
        };
        let data = layout(&program).unwrap();
        assert_eq!(data.bytes, 9);
        assert_eq!(machine::cost(&data.nodes).unwrap().bytes, 0);
        let text = machine::serialize(&data.nodes);
        assert!(text.contains(".segment \"RODATA\""));
        assert!(text.contains(".byte $00, $ff, $80"));
        assert!(text.contains(".segment \"DATA\""));
        assert!(text.contains(".byte $34, $12, $00, $80, $ff, $ff"));
    }

    #[test]
    fn generated_labels_skip_every_exported_function_name() {
        let mut program =
            crate::compile("uint8_t _eightbit_array_0(void) { return 1; }", true).unwrap();
        program.arrays.push(Array {
            name: "table".into(),
            element_type: Type::U8,
            values: vec![42],
            read_only: true,
            span: Span::default(),
        });
        assert_eq!(
            layout(&program).unwrap().arrays["table"].label,
            "__eightbit_array_1"
        );
    }

    fn load_program(index: Option<u16>, element_type: Type) -> Program {
        let span = Span::default();
        Program {
            arrays: vec![Array {
                name: "table".into(),
                element_type,
                values: vec![0; 600],
                read_only: true,
                span,
            }],
            functions: vec![Function {
                name: "load".into(),
                params: vec![Param {
                    name: "index".into(),
                    ty: Type::U16,
                    span,
                }],
                return_type: element_type,
                instructions: vec![],
                return_value: 0,
                span,
                cfg: Some(Body {
                    locals: vec![],
                    value_types: vec![Type::U16, element_type],
                    entry: 0,
                    blocks: vec![Block {
                        instructions: vec![
                            Inst::Value(Instruction {
                                dest: 0,
                                ty: Type::U16,
                                kind: index.map_or(InstKind::Param(0), InstKind::Const),
                                span,
                            }),
                            Inst::ArrayLoad {
                                dest: 1,
                                array: "table".into(),
                                index: 0,
                                element_type,
                                span,
                            },
                        ],
                        terminator: Terminator::Return(1),
                    }],
                }),
            }],
        }
    }

    #[test]
    fn constant_word_indices_keep_offsets_above_a_page() {
        for (index, offset) in [(128, 256), (256, 512), (599, 1198)] {
            let output = emit_program(&load_program(Some(index), Type::U16)).unwrap();
            assert_eq!(output.data_bytes, 1200);
            assert_eq!(output.functions[0].code_bytes, 7);
            assert_eq!(output.functions[0].scratch_bytes, 0);
            assert!(output
                .assembly
                .contains(&format!("lda a:__eightbit_array_0+${offset:04x}")));
            assert!(output
                .assembly
                .contains(&format!("ldx a:__eightbit_array_0+${:04x}", offset + 1)));
        }
    }

    #[test]
    fn dynamic_word_indices_shift_both_bytes_and_add_relocated_base_with_carry() {
        let program = load_program(None, Type::U16);
        let output = emit_program(&program).unwrap();
        assert_eq!(output.functions[0].scratch_bytes, 2);
        assert_eq!(output.functions[0].code_bytes, 30);
        assert!(output
            .assembly
            .contains("lda $20\n    asl a\n    tay\n    lda $21\n    rol a\n    tax\n    tya"));
        assert!(output.assembly.contains(
            "clc\n    adc #<(__eightbit_array_0+$0000)\n    sta $40\n    txa\n    adc #>(__eightbit_array_0+$0000)\n    sta $41"
        ));
        assert!(output
            .assembly
            .contains("lda ($40),y\n    pha\n    iny\n    lda ($40),y\n    tax\n    pla\n    rts"));
        let byte = emit_program(&load_program(None, Type::U8)).unwrap();
        assert_eq!(byte.functions[0].code_bytes, 18);
        assert!(!byte.assembly.contains("    asl a\n"));
        assert!(!byte.assembly.contains("    rol a\n"));
        assert!(byte.assembly.contains("adc #>(__eightbit_array_0+$0000)"));
        let generic = emit_program_with_options(&program, false).unwrap();
        assert!(generic
            .assembly
            .contains("lda $20\n    asl a\n    sta $42\n    lda $21\n    rol a\n    sta $43"));
    }

    #[test]
    fn small_object_bounds_enable_indexed_addressing_without_alignment_assumptions() {
        for (ty, length, indexed, bytes) in [
            (Type::U8, 256, true, 6),
            (Type::U8, 257, false, 18),
            (Type::U16, 128, true, 11),
            (Type::U16, 129, false, 30),
        ] {
            let mut program = load_program(None, ty);
            program.arrays[0].values.resize(length, 0);
            let output = emit_program(&program).unwrap();
            assert_eq!(output.functions[0].code_bytes, bytes);
            assert_eq!(
                output.functions[0].scratch_bytes,
                if indexed { 0 } else { 2 }
            );
            assert_eq!(
                output.assembly.contains("lda a:__eightbit_array_0+$0000,y"),
                indexed
            );
            if indexed && ty == Type::U16 {
                assert!(output.assembly.contains("ldx a:__eightbit_array_0+$0001,y"));
                assert!(!output.assembly.contains("    iny\n"));
                assert!(!output.assembly.contains("    pha\n"));
            }
        }
    }

    #[test]
    fn masked_index_bounds_enable_only_complete_byte_offsets() {
        for (ty, mask, indexed) in [
            (Type::U8, 255, true),
            (Type::U8, 256, false),
            (Type::U16, 127, true),
            (Type::U16, 128, false),
        ] {
            let mut program = load_program(None, ty);
            let body = program.functions[0].cfg.as_mut().unwrap();
            body.value_types = vec![Type::U16, Type::U16, Type::U16, ty];
            let span = Span::default();
            body.blocks[0].instructions.truncate(1);
            body.blocks[0].instructions.extend([
                Inst::Value(Instruction {
                    dest: 1,
                    ty: Type::U16,
                    kind: InstKind::Const(mask),
                    span,
                }),
                Inst::Value(Instruction {
                    dest: 2,
                    ty: Type::U16,
                    kind: InstKind::Binary {
                        op: BinOp::And,
                        lhs: 0,
                        rhs: 1,
                    },
                    span,
                }),
                Inst::ArrayLoad {
                    dest: 3,
                    array: "table".into(),
                    index: 2,
                    element_type: ty,
                    span,
                },
            ]);
            body.blocks[0].terminator = Terminator::Return(3);
            let output = emit_program(&program).unwrap();
            assert_eq!(
                output.assembly.contains("lda a:__eightbit_array_0+$0000,y"),
                indexed
            );
        }
    }

    #[test]
    fn indexed_word_stores_use_distinct_relocated_bases_without_incrementing_y() {
        let mut program = load_program(None, Type::U16);
        program.arrays[0].values.resize(128, 0);
        program.arrays[0].read_only = false;
        let body = program.functions[0].cfg.as_mut().unwrap();
        body.value_types = vec![Type::U16; 3];
        let span = Span::default();
        body.blocks[0].instructions.truncate(1);
        body.blocks[0].instructions.extend([
            Inst::Value(Instruction {
                dest: 1,
                ty: Type::U16,
                kind: InstKind::Const(0xabcd),
                span,
            }),
            Inst::ArrayStore {
                array: "table".into(),
                index: 0,
                value: 1,
                element_type: Type::U16,
                span,
            },
            Inst::ArrayLoad {
                dest: 2,
                array: "table".into(),
                index: 0,
                element_type: Type::U16,
                span,
            },
        ]);
        body.blocks[0].terminator = Terminator::Return(2);
        let output = emit_program(&program).unwrap();
        assert_eq!(output.functions[0].scratch_bytes, 0);
        assert!(output.assembly.contains(
            "lda #$cd\n    sta a:__eightbit_array_0+$0000,y\n    lda #$ab\n    sta a:__eightbit_array_0+$0001,y"
        ));
        assert!(!output.assembly.contains("    iny\n"));
    }

    #[test]
    fn negative_constant_index_is_not_reinterpreted_as_a_large_unsigned_offset() {
        let mut program = load_program(Some(0x8000), Type::U8);
        program.arrays[0].values.resize(40000, 0);
        let body = program.functions[0].cfg.as_mut().unwrap();
        body.value_types[0] = Type::I16;
        let Inst::Value(index) = &mut body.blocks[0].instructions[0] else {
            unreachable!()
        };
        index.ty = Type::I16;
        assert!(emit_program(&program)
            .unwrap_err()
            .contains("constant index is outside array"));
    }
}
