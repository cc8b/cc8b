//! Execute whole-program IR through its native static-frame ABI. The oracle
//! uses Rust arithmetic and explicit bytes, never the compiler's evaluator.
mod support;

use eightbit_c::c99;
use eightbit_c::c99::{backend, ir::*, opt, verify};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::Cpu;

const U32: ValueType = ValueType {
    size: 4,
    signed: false,
};
const I16: ValueType = ValueType {
    size: 2,
    signed: true,
};
const I8: ValueType = ValueType {
    size: 1,
    signed: true,
};
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    function: Function,
}
impl Fixture {
    fn new(name: &str, params: &[ValueType], result: ValueType) -> Self {
        Self {
            function: Function {
                name: name.into(),
                params: (0..params.len()).collect(),
                return_type: Some(result),
                locals: params
                    .iter()
                    .enumerate()
                    .map(|(index, ty)| Local {
                        name: format!("p{index}"),
                        size: ty.size,
                        alignment: 1,
                        volatile: false,
                    })
                    .collect(),
                values: vec![],
                instructions: vec![],
            },
        }
    }
    fn value(&mut self, ty: ValueType) -> usize {
        let id = self.function.values.len();
        self.function.values.push(ty);
        id
    }
    fn emit(&mut self, inst: Inst) {
        self.function.instructions.push(inst);
    }
    fn constant(&mut self, ty: ValueType, value: u32) -> usize {
        let dst = self.value(ty);
        self.emit(Inst::Const { dst, value });
        dst
    }
    fn parameter(&mut self, local: usize, ty: ValueType) -> usize {
        let address = self.value(ValueType::WORD);
        self.emit(Inst::Address {
            dst: address,
            address: Address::Local(local),
        });
        let dst = self.value(ty);
        self.emit(Inst::Load {
            dst,
            address,
            volatile: false,
        });
        dst
    }
    fn binary(&mut self, ty: ValueType, op: Binary, lhs: usize, rhs: usize) -> usize {
        let dst = self.value(ty);
        self.emit(Inst::Binary { dst, op, lhs, rhs });
        dst
    }
    fn call(&mut self, ty: ValueType, function: &str, args: Vec<usize>) -> usize {
        let dst = self.value(ty);
        self.emit(Inst::Call {
            dst: Some(dst),
            function: function.into(),
            args,
        });
        dst
    }
    fn finish(mut self, value: usize) -> Function {
        self.emit(Inst::Return(Some(value)));
        self.function
    }
}

struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    directory: PathBuf,
}
impl Native {
    fn new(mut program: Program, optimized: bool) -> Self {
        verify::verify(&program).unwrap();
        if optimized {
            opt::optimize(&mut program).unwrap();
        }
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "c99-native-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&directory).unwrap();
        let assembly = directory.join("program.s");
        let object = directory.join("program.o");
        let binary = directory.join("code.bin");
        let ram = directory.join("data.bin");
        let labels = directory.join("symbols.lbl");
        let config = directory.join("link.cfg");
        fs::write(&assembly, backend::emit(&program).unwrap()).unwrap();
        fs::write(&config, format!("MEMORY {{ ZP: start=$0040,size=$00B0,type=rw,file=\"\"; RAM: start=$2000,size=$4000,type=rw,file=\"{}\"; ROM: start=$8000,size=$7FFE,type=ro,file=%O; }}\nSEGMENTS {{ ZEROPAGE: load=ZP,type=zp; DATA: load=RAM,type=rw; BSS: load=RAM,type=bss; CODE: load=ROM,type=ro; RODATA: load=ROM,type=ro; }}\n", ram.display())).unwrap();
        run("ca65", &[&assembly, Path::new("-o"), &object]);
        run(
            "ld65",
            &[
                Path::new("-C"),
                &config,
                Path::new("-o"),
                &binary,
                Path::new("-Ln"),
                &labels,
                &object,
            ],
        );
        let symbols = fs::read_to_string(&labels)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                (fields.len() == 3 && fields[0] == "al").then(|| {
                    (
                        fields[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(fields[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let mut cpu = Cpu::new(&fs::read(&binary).unwrap(), 0x8000);
        cpu.allow_user_memory(0x2000, 0x4000).unwrap();
        // Startup owns BSS zeroing and DATA initialization, as on real targets.
        cpu.memory[0x2000..0x6000].fill(0);
        let data = fs::read(&ram).unwrap();
        cpu.memory[0x2000..0x2000 + data.len()].copy_from_slice(&data);
        Self {
            cpu,
            symbols,
            directory,
        }
    }
    fn call(&mut self, name: &str, arguments: &[&[u8]], width: usize) -> Vec<u8> {
        for (index, argument) in arguments.iter().enumerate() {
            let start = usize::from(self.symbols[&format!("{name}__arg{index}")]);
            self.cpu.memory[start..start + argument.len()].copy_from_slice(argument);
        }
        self.cpu
            .call(self.symbols[name], &[])
            .unwrap_or_else(|error| {
                panic!("{name}: {error}; artifacts {}", self.directory.display())
            });
        let start = usize::from(self.symbols[&format!("{name}__result")]);
        self.cpu.memory[start..start + width].to_vec()
    }
    fn word(&mut self, name: &str, arguments: &[&[u8]]) -> u16 {
        u16::from_le_bytes(self.call(name, arguments, 2).try_into().unwrap())
    }
    fn dword(&mut self, name: &str, arguments: &[&[u8]]) -> u32 {
        u32::from_le_bytes(self.call(name, arguments, 4).try_into().unwrap())
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "Retained native whole-program artifacts: {}",
                self.directory.display()
            );
        } else {
            fs::remove_dir_all(&self.directory).unwrap();
        }
    }
}
fn run(tool: &str, args: &[&Path]) {
    let result = Command::new(tool).args(args).output().unwrap();
    assert!(
        result.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}
fn program(functions: Vec<Function>, objects: Vec<Object>) -> Program {
    Program {
        roots: functions
            .iter()
            .map(|function| function.name.clone())
            .collect(),
        functions,
        objects,
    }
}

#[test]
fn scalar_u32_operations_casts_and_comparisons_execute_as_native_code() {
    let operators = [
        ("add", Binary::Add),
        ("sub", Binary::Sub),
        ("mul", Binary::Mul),
        ("div", Binary::Div),
        ("mod", Binary::Mod),
        // C identifiers may be reserved mnemonics in the target assembler.
        ("and", Binary::And),
        ("or", Binary::Or),
        ("xor", Binary::Xor),
        ("eq", Binary::Eq),
        ("lt", Binary::Lt),
        ("ge", Binary::Ge),
    ];
    let mut functions = vec![];
    for (name, op) in operators {
        let result = if matches!(op, Binary::Eq | Binary::Lt | Binary::Ge) {
            ValueType::BYTE
        } else {
            U32
        };
        let mut f = Fixture::new(name, &[U32, U32], result);
        let a = f.parameter(0, U32);
        let b = f.parameter(1, U32);
        let result = f.binary(result, op, a, b);
        functions.push(f.finish(result));
    }
    for (name, op) in [("shl", Binary::Shl), ("shr", Binary::Shr)] {
        let mut f = Fixture::new(name, &[U32, ValueType::BYTE], U32);
        let a = f.parameter(0, U32);
        let b = f.parameter(1, ValueType::BYTE);
        let result = f.binary(U32, op, a, b);
        functions.push(f.finish(result));
    }
    let mut f = Fixture::new("signed_lt", &[I16, I16], ValueType::BYTE);
    let a = f.parameter(0, I16);
    let b = f.parameter(1, I16);
    let result = f.binary(ValueType::BYTE, Binary::Lt, a, b);
    functions.push(f.finish(result));
    for (name, input, output, boolean) in [
        ("signed_extend", I8, U32, false),
        ("truncate", U32, ValueType::BYTE, false),
        ("bool_cast", U32, ValueType::BYTE, true),
    ] {
        let mut f = Fixture::new(name, &[input], output);
        let src = f.parameter(0, input);
        let dst = f.value(output);
        f.emit(Inst::Cast { dst, src, boolean });
        functions.push(f.finish(dst));
    }
    let source = program(functions, vec![]);
    let cases = [
        0u32,
        1,
        127,
        255,
        256,
        65535,
        65536,
        0x7fff_ffff,
        0x8000_0000,
        u32::MAX,
    ];
    for optimized in [false, true] {
        let mut native = Native::new(source.clone(), optimized);
        for a in cases {
            for b in cases {
                for (name, op) in operators {
                    if b == 0 && matches!(op, Binary::Div | Binary::Mod) {
                        continue;
                    }
                    let expected = match op {
                        Binary::Add => a.wrapping_add(b),
                        Binary::Sub => a.wrapping_sub(b),
                        Binary::Mul => a.wrapping_mul(b),
                        Binary::Div => a / b,
                        Binary::Mod => a % b,
                        Binary::And => a & b,
                        Binary::Or => a | b,
                        Binary::Xor => a ^ b,
                        Binary::Eq => u32::from(a == b),
                        Binary::Lt => u32::from(a < b),
                        Binary::Ge => u32::from(a >= b),
                        _ => unreachable!(),
                    };
                    let actual = if matches!(op, Binary::Eq | Binary::Lt | Binary::Ge) {
                        u32::from(native.call(name, &[&a.to_le_bytes(), &b.to_le_bytes()], 1)[0])
                    } else {
                        native.dword(name, &[&a.to_le_bytes(), &b.to_le_bytes()])
                    };
                    assert_eq!(
                        actual, expected,
                        "{name}({a:#x},{b:#x}), optimized={optimized}"
                    );
                }
                let actual = native.call(
                    "signed_lt",
                    &[&(a as u16).to_le_bytes(), &(b as u16).to_le_bytes()],
                    1,
                )[0];
                assert_eq!(actual, u8::from((a as i16) < (b as i16)));
            }
            for count in [0u8, 1, 7, 8, 15, 16, 17, 24, 31] {
                assert_eq!(
                    native.dword("shl", &[&a.to_le_bytes(), &[count]]),
                    a.wrapping_shl(u32::from(count))
                );
                assert_eq!(
                    native.dword("shr", &[&a.to_le_bytes(), &[count]]),
                    a >> count
                );
            }
            assert_eq!(native.call("truncate", &[&a.to_le_bytes()], 1)[0], a as u8);
            assert_eq!(
                native.call("bool_cast", &[&a.to_le_bytes()], 1)[0],
                u8::from(a != 0)
            );
        }
        for byte in 0..=255u8 {
            assert_eq!(
                native.dword("signed_extend", &[&[byte]]),
                (byte as i8 as i32) as u32
            );
        }
    }
}

#[test]
fn signed_word_division_remainder_and_arithmetic_shift() {
    let mut functions = vec![];
    for (name, op) in [
        ("signed_div", Binary::Div),
        ("signed_mod", Binary::Mod),
        ("signed_shr", Binary::Shr),
    ] {
        let mut f = Fixture::new(name, &[I16, I16], I16);
        let a = f.parameter(0, I16);
        let b = f.parameter(1, I16);
        let value = f.binary(I16, op, a, b);
        functions.push(f.finish(value));
    }
    let source = program(functions, vec![]);
    let cases = [
        i16::MIN,
        -32767,
        -257,
        -256,
        -127,
        -1,
        0,
        1,
        127,
        256,
        32767,
    ];
    for optimized in [false, true] {
        let mut native = Native::new(source.clone(), optimized);
        for a in cases {
            for b in cases {
                if b == 0 || (a == i16::MIN && b == -1) {
                    continue;
                }
                assert_eq!(
                    native.word("signed_div", &[&a.to_le_bytes(), &b.to_le_bytes()]) as i16,
                    a / b,
                    "division {a}/{b}"
                );
                assert_eq!(
                    native.word("signed_mod", &[&a.to_le_bytes(), &b.to_le_bytes()]) as i16,
                    a % b,
                    "remainder {a}%{b}"
                );
            }
            for count in [0i16, 1, 7, 8, 15] {
                assert_eq!(
                    native.word("signed_shr", &[&a.to_le_bytes(), &count.to_le_bytes()]) as i16,
                    a >> count
                );
            }
        }
    }
}

#[test]
fn cse_respects_mutated_operands_and_branch_join_snapshots() {
    let mut f = Fixture::new(
        "snapshots",
        &[ValueType::WORD, ValueType::WORD, ValueType::BYTE],
        ValueType::WORD,
    );
    let a = f.parameter(0, ValueType::WORD);
    let b = f.parameter(1, ValueType::WORD);
    let condition = f.parameter(2, ValueType::BYTE);
    let first = f.binary(ValueType::WORD, Binary::Add, a, b);
    let repeated = f.binary(ValueType::WORD, Binary::Add, a, b);
    f.emit(Inst::Copy {
        dst: a,
        src: repeated,
    });
    let changed = f.binary(ValueType::WORD, Binary::Add, a, b);
    let joined = f.value(ValueType::WORD);
    f.emit(Inst::Branch {
        condition,
        yes: 1,
        no: 2,
    });
    f.emit(Inst::Label(1));
    f.emit(Inst::Copy {
        dst: joined,
        src: first,
    });
    f.emit(Inst::Jump(3));
    f.emit(Inst::Label(2));
    f.emit(Inst::Copy {
        dst: joined,
        src: changed,
    });
    f.emit(Inst::Label(3));
    let source = program(vec![f.finish(joined)], vec![]);
    for optimized in [false, true] {
        let mut native = Native::new(source.clone(), optimized);
        for a in [0u16, 1, 255, 65535] {
            for b in [0u16, 257, 65535] {
                for flag in [0u8, 1] {
                    let expected = a
                        .wrapping_add(b)
                        .wrapping_add(if flag == 0 { b } else { 0 });
                    assert_eq!(
                        native.word("snapshots", &[&a.to_le_bytes(), &b.to_le_bytes(), &[flag]]),
                        expected
                    );
                }
            }
        }
    }
}

#[test]
fn local_forwarding_preserves_old_snapshots_and_overlapping_stores() {
    let mut f = Fixture::new(
        "local_overlap",
        &[ValueType::WORD, ValueType::BYTE],
        ValueType::WORD,
    );
    f.function.locals.push(Local {
        name: "saved".into(),
        size: 2,
        alignment: 1,
        volatile: false,
    });
    let input = f.parameter(0, ValueType::WORD);
    let high = f.parameter(1, ValueType::BYTE);
    let local = f.value(ValueType::WORD);
    f.emit(Inst::Address {
        dst: local,
        address: Address::Local(2),
    });
    f.emit(Inst::Store {
        address: local,
        src: input,
        volatile: false,
    });
    let saved = f.value(ValueType::WORD);
    f.emit(Inst::Load {
        dst: saved,
        address: local,
        volatile: false,
    });
    // Reusing input must not change the saved local or the earlier snapshot.
    f.emit(Inst::Const {
        dst: input,
        value: 0,
    });
    let one = f.constant(ValueType::WORD, 1);
    let next = f.binary(ValueType::WORD, Binary::Add, local, one);
    f.emit(Inst::Store {
        address: next,
        src: high,
        volatile: false,
    });
    let modified = f.value(ValueType::WORD);
    f.emit(Inst::Load {
        dst: modified,
        address: local,
        volatile: false,
    });
    let result = f.binary(ValueType::WORD, Binary::Xor, saved, modified);
    let source = program(vec![f.finish(result)], vec![]);
    for optimized in [false, true] {
        let mut native = Native::new(source.clone(), optimized);
        for value in [0u16, 1, 255, 0xabcd, 65535] {
            for high in [0u8, 1, 127, 255] {
                assert_eq!(
                    native.word("local_overlap", &[&value.to_le_bytes(), &[high]]),
                    value ^ ((u16::from(high) << 8) | (value & 255))
                );
            }
        }
    }
}

#[test]
fn loops_mutable_join_values_and_nested_call_snapshots_survive() {
    let mut sum = Fixture::new("sum", &[ValueType::BYTE], ValueType::WORD);
    let bound = sum.parameter(0, ValueType::BYTE);
    let index = sum.constant(ValueType::BYTE, 0);
    let total = sum.constant(ValueType::WORD, 0);
    let one = sum.constant(ValueType::BYTE, 1);
    let step = sum.constant(ValueType::WORD, 257);
    sum.emit(Inst::Label(0));
    let cond = sum.binary(ValueType::BYTE, Binary::Lt, index, bound);
    sum.emit(Inst::Branch {
        condition: cond,
        yes: 1,
        no: 2,
    });
    sum.emit(Inst::Label(1));
    sum.emit(Inst::Binary {
        dst: total,
        op: Binary::Add,
        lhs: total,
        rhs: step,
    });
    sum.emit(Inst::Binary {
        dst: index,
        op: Binary::Add,
        lhs: index,
        rhs: one,
    });
    sum.emit(Inst::Jump(0));
    sum.emit(Inst::Label(2));
    let sum = sum.finish(total);
    let mut parent = Fixture::new(
        "nested",
        &[ValueType::BYTE, ValueType::BYTE],
        ValueType::WORD,
    );
    let a = parent.parameter(0, ValueType::BYTE);
    let b = parent.parameter(1, ValueType::BYTE);
    let first = parent.call(ValueType::WORD, "sum", vec![a]);
    let second = parent.call(ValueType::WORD, "sum", vec![b]);
    let result = parent.binary(ValueType::WORD, Binary::Xor, first, second);
    let source = program(vec![sum, parent.finish(result)], vec![]);
    for optimized in [false, true] {
        let mut native = Native::new(source.clone(), optimized);
        for count in 0..=255u8 {
            assert_eq!(
                native.word("sum", &[&[count]]),
                u16::from(count).wrapping_mul(257)
            );
        }
        for a in [0u8, 1, 7, 128, 255] {
            for b in [0u8, 3, 129, 255] {
                assert_eq!(
                    native.word("nested", &[&[a], &[b]]),
                    u16::from(a).wrapping_mul(257) ^ u16::from(b).wrapping_mul(257)
                );
            }
        }
    }
}

#[test]
fn aggregate_returns_and_address_taken_temporaries_keep_independent_storage() {
    let aggregate = ValueType {
        size: 7,
        signed: false,
    };
    let mut maker = Fixture::new("record", &[ValueType::WORD], aggregate);
    let input = maker.parameter(0, ValueType::WORD);
    let record = maker.constant(aggregate, 0);
    let pointer = maker.value(ValueType::WORD);
    maker.emit(Inst::Address {
        dst: pointer,
        address: Address::Value(record),
    });
    maker.emit(Inst::Store {
        address: pointer,
        src: input,
        volatile: false,
    });
    let maker = maker.finish(record);
    let mut caller = Fixture::new("pair", &[ValueType::WORD, ValueType::WORD], ValueType::WORD);
    let a = caller.parameter(0, ValueType::WORD);
    let b = caller.parameter(1, ValueType::WORD);
    let first = caller.call(aggregate, "record", vec![a]);
    let second = caller.call(aggregate, "record", vec![b]);
    let mut words = vec![];
    for value in [first, second] {
        let address = caller.value(ValueType::WORD);
        let word = caller.value(ValueType::WORD);
        caller.emit(Inst::Address {
            dst: address,
            address: Address::Value(value),
        });
        caller.emit(Inst::Load {
            dst: word,
            address,
            volatile: false,
        });
        words.push(word);
    }
    let result = caller.binary(ValueType::WORD, Binary::Add, words[0], words[1]);
    let source = program(vec![maker, caller.finish(result)], vec![]);
    for optimized in [false, true] {
        let mut native = Native::new(source.clone(), optimized);
        for a in [0u16, 1, 255, 256, 65535] {
            let bytes = native.call("record", &[&a.to_le_bytes()], 7);
            assert_eq!(&bytes[..2], &a.to_le_bytes());
            assert_eq!(&bytes[2..], &[0; 5]);
            for b in [0u16, 257, 65535] {
                assert_eq!(
                    native.word("pair", &[&a.to_le_bytes(), &b.to_le_bytes()]),
                    a.wrapping_add(b)
                );
            }
        }
    }
}

#[test]
fn initialized_relocations_and_cross_page_pointer_transactions() {
    let mut data = vec![0x5a; 512];
    data[255..259].copy_from_slice(&0x89ab_cdefu32.to_le_bytes());
    let objects = vec![
        Object {
            placement: Default::default(),
            name: "buffer".into(),
            data,
            relocations: vec![],
            read_only: false,
            alignment: 128,
        },
        Object {
            placement: Default::default(),
            name: "pointer".into(),
            data: vec![0; 2],
            relocations: vec![Relocation {
                offset: 0,
                symbol: "buffer".into(),
                addend: 255,
            }],
            read_only: false,
            alignment: 1,
        },
    ];
    let mut f = Fixture::new("transaction", &[U32], U32);
    let replacement = f.parameter(0, U32);
    let address = f.value(ValueType::WORD);
    f.emit(Inst::Address {
        dst: address,
        address: Address::Global("pointer".into()),
    });
    let pointer = f.value(ValueType::WORD);
    f.emit(Inst::Load {
        dst: pointer,
        address,
        volatile: false,
    });
    let before = f.value(U32);
    f.emit(Inst::Load {
        dst: before,
        address: pointer,
        volatile: true,
    });
    f.emit(Inst::Store {
        address: pointer,
        src: replacement,
        volatile: true,
    });
    let source = program(vec![f.finish(before)], objects);
    for optimized in [false, true] {
        let mut native = Native::new(source.clone(), optimized);
        let start = usize::from(native.symbols["buffer"]) + 255;
        assert_eq!(start & 255, 255, "fixture must cross a page");
        let mut expected = 0x89ab_cdef;
        for replacement in [0u32, 0x1234_5678, u32::MAX] {
            assert_eq!(
                native.dword("transaction", &[&replacement.to_le_bytes()]),
                expected
            );
            assert_eq!(
                &native.cpu.memory[start..start + 4],
                &replacement.to_le_bytes()
            );
            assert_eq!(native.cpu.memory[start - 1], 0x5a);
            assert_eq!(native.cpu.memory[start + 4], 0x5a);
            expected = replacement;
        }
    }
}

#[test]
fn demanded_bytes_preserve_c_promotions_carries_shifts_and_wide_uses() {
    let source = r#"
#include <stdint.h>
uint8_t byteadd(uint8_t a, uint8_t b) { return (uint8_t)(a + b); }
uint8_t average(uint8_t a, uint8_t b) { return (uint8_t)((a + b) >> 1); }
uint8_t carry(uint8_t a, uint8_t b) { return (uint8_t)((a + b) >> 8); }
uint16_t mixed(uint8_t a, uint8_t b) { uint16_t sum = a + b; uint8_t low = (uint8_t)sum; return sum + low; }
uint8_t low32(uint32_t a, uint32_t b) { return (uint8_t)(a * b + a - b); }
uint16_t lowword(uint32_t a, uint32_t b) { return (uint16_t)(a + b); }
uint8_t truth(uint32_t a) { return !a; }
uint8_t choose(uint8_t a, uint8_t b, uint8_t flag) { uint16_t result; if(flag) result=a+b; else result=a*257u; return (uint8_t)result; }
"#;
    let roots: Vec<String> = [
        "byteadd", "average", "carry", "mixed", "low32", "lowword", "truth", "choose",
    ]
    .iter()
    .map(|name| (*name).into())
    .collect();
    let raw = c99::compile(source, &[], &roots, false).unwrap();
    let mut optimized = raw.clone();
    opt::optimize(&mut optimized).unwrap();
    let function = |name: &str| optimized.functions.iter().find(|f| f.name == name).unwrap();
    assert!(function("byteadd").instructions.iter().any(|inst| matches!(inst, Inst::Binary { dst, op: Binary::Add, .. } if function("byteadd").values[*dst].size == 1)));
    assert!(function("average").instructions.iter().any(|inst| matches!(inst, Inst::Binary { dst, op: Binary::Add, .. } if function("average").values[*dst].size == 2)));
    assert!(function("low32").instructions.iter().any(|inst| matches!(inst, Inst::Binary { dst, op: Binary::Mul, .. } if function("low32").values[*dst].size == 1)));
    for p in [raw, optimized] {
        let mut native = Native::new(p, false);
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                let sum = u16::from(a) + u16::from(b);
                assert_eq!(native.call("byteadd", &[&[a], &[b]], 1)[0], sum as u8);
                assert_eq!(
                    native.call("average", &[&[a], &[b]], 1)[0],
                    (sum >> 1) as u8
                );
                assert_eq!(native.call("carry", &[&[a], &[b]], 1)[0], (sum >> 8) as u8);
                assert_eq!(
                    native.word("mixed", &[&[a], &[b]]),
                    sum + u16::from(sum as u8)
                );
            }
        }
        for a in [0u32, 1, 255, 256, 65535, 65536, 0x8000_0000, u32::MAX] {
            assert_eq!(
                native.call("truth", &[&a.to_le_bytes()], 1)[0],
                u8::from(a == 0)
            );
            for b in [0u32, 1, 257, 65535, u32::MAX] {
                assert_eq!(
                    native.call("low32", &[&a.to_le_bytes(), &b.to_le_bytes()], 1)[0],
                    a.wrapping_mul(b).wrapping_add(a).wrapping_sub(b) as u8
                );
                assert_eq!(
                    native.word("lowword", &[&a.to_le_bytes(), &b.to_le_bytes()]),
                    a.wrapping_add(b) as u16
                );
            }
        }
        for a in [0u8, 1, 127, 255] {
            for b in [0u8, 1, 255] {
                for flag in [0u8, 1] {
                    assert_eq!(
                        native.call("choose", &[&[a], &[b], &[flag]], 1)[0],
                        if flag == 0 { a } else { a.wrapping_add(b) }
                    );
                }
            }
        }
    }
}

#[test]
fn private_local_forwarding_handles_calls_pointer_copies_and_dynamic_aliases() {
    let source = r#"
#include <stdint.h>
uint16_t sink;
void mutate(uint16_t *p, uint16_t value) { if (value != 0u) *p=value; else *p=0u; }
uint16_t private_kept(uint16_t a, uint16_t *p) { uint16_t x=a; uint16_t before=x; *p=9; return x+before; }
uint16_t call_alias(uint16_t a,uint16_t b) { uint16_t x=a; uint16_t before=x; mutate(&x,b); return before^x; }
uint16_t copied_alias(uint16_t a,uint16_t b) { uint16_t x=a; uint16_t *p=&x; uint16_t before=x; *p=b; return before^x; }
uint16_t offset_alias(uint16_t a,uint8_t b,uint8_t i) { uint16_t x=a; uint16_t before=x; ((uint8_t*)&x)[i]=b; return before^x; }
uint16_t joined_alias(uint16_t a,uint16_t b,uint8_t flag) { uint16_t x=a; uint16_t y=b; uint16_t *p; if(flag)p=&x;else p=&y; *p=7; return x+y; }
uint16_t private_entry(uint16_t a) { return private_kept(a,&sink); }
"#;
    let roots: Vec<String> = [
        "private_entry",
        "private_kept",
        "call_alias",
        "copied_alias",
        "offset_alias",
        "joined_alias",
    ]
    .iter()
    .map(|name| (*name).into())
    .collect();
    let raw = c99::compile(source, &[], &roots, false).unwrap();
    let mut optimized = raw.clone();
    opt::optimize(&mut optimized).unwrap();
    // Keep this a test of call-side alias invalidation even when small
    // straight-line helpers elsewhere are inlined. Export the helper inspected
    // below so reachability cannot remove its separate callable definition.
    assert!(optimized
        .functions
        .iter()
        .find(|f| f.name == "call_alias")
        .unwrap()
        .instructions
        .iter()
        .any(|i| matches!(i, Inst::Call {function,..} if function == "mutate")));
    let private = optimized
        .functions
        .iter()
        .find(|f| f.name == "private_kept")
        .unwrap();
    assert!(
        private
            .instructions
            .iter()
            .filter(|inst| matches!(inst, Inst::Load { .. }))
            .count()
            <= 2,
        "private locals should survive the unrelated pointer write"
    );
    for p in [raw, optimized] {
        let mut native = Native::new(p, false);
        for a in [0u16, 1, 255, 256, 0x1234, 65535] {
            assert_eq!(
                native.word("private_entry", &[&a.to_le_bytes()]),
                a.wrapping_mul(2)
            );
            for b in [0u16, 1, 0xabcd, 65535] {
                for name in ["call_alias", "copied_alias"] {
                    assert_eq!(
                        native.word(name, &[&a.to_le_bytes(), &b.to_le_bytes()]),
                        a ^ b,
                        "{name}"
                    );
                }
                for index in [0u8, 1] {
                    let mut bytes = a.to_le_bytes();
                    bytes[usize::from(index)] = b as u8;
                    assert_eq!(
                        native.word("offset_alias", &[&a.to_le_bytes(), &[b as u8], &[index]]),
                        a ^ u16::from_le_bytes(bytes)
                    );
                    assert_eq!(
                        native.word(
                            "joined_alias",
                            &[&a.to_le_bytes(), &b.to_le_bytes(), &[index]]
                        ),
                        if index == 0 {
                            a.wrapping_add(7)
                        } else {
                            b.wrapping_add(7)
                        }
                    );
                }
            }
        }
    }
}

#[test]
fn indexed_pointer_offsets_keep_base_snapshots_and_overlapping_word_copies() {
    let mut functions = vec![];
    for (offset, width) in [(1u16, ValueType::BYTE), (254, ValueType::BYTE), (255, U32)] {
        for mutate in [false, true] {
            let name = format!("offset_{offset}_{}", u8::from(mutate));
            let mut f = Fixture::new(&name, &[ValueType::WORD, ValueType::WORD, U32], U32);
            let base = f.parameter(0, ValueType::WORD);
            let displacement = f.constant(ValueType::WORD, u32::from(offset));
            let address = f.binary(ValueType::WORD, Binary::Add, base, displacement);
            let seed = f.parameter(2, U32);
            let multiplier = f.constant(U32, 257);
            let pressure = f.binary(U32, Binary::Mul, seed, multiplier);
            if mutate {
                let replacement = f.parameter(1, ValueType::WORD);
                f.emit(Inst::Copy {
                    dst: base,
                    src: replacement,
                });
            }
            let loaded = f.value(width);
            f.emit(Inst::Load {
                dst: loaded,
                address,
                volatile: false,
            });
            let widened = f.value(U32);
            f.emit(Inst::Cast {
                dst: widened,
                src: loaded,
                boolean: false,
            });
            let result = f.binary(U32, Binary::Xor, widened, pressure);
            functions.push(f.finish(result));
        }
    }
    let mut copy = Fixture::new("overlap_snapshot", &[], ValueType::BYTE);
    let source = copy.value(ValueType::WORD);
    copy.emit(Inst::Address {
        dst: source,
        address: Address::Global("overlap".into()),
    });
    let word = copy.value(ValueType::WORD);
    copy.emit(Inst::Load {
        dst: word,
        address: source,
        volatile: false,
    });
    let one = copy.constant(ValueType::WORD, 1);
    let target = copy.binary(ValueType::WORD, Binary::Add, source, one);
    copy.emit(Inst::Store {
        address: target,
        src: word,
        volatile: false,
    });
    let zero = copy.constant(ValueType::BYTE, 0);
    functions.push(copy.finish(zero));
    let source = program(
        functions,
        vec![Object {
            placement: Default::default(),
            name: "overlap".into(),
            data: vec![0x34, 0x12, 0x56],
            relocations: vec![],
            read_only: false,
            alignment: 1,
        }],
    );
    for optimized in [false, true] {
        let mut native = Native::new(source.clone(), optimized);
        for address in 0x3000usize..0x3400 {
            native.cpu.memory[address] =
                ((address as u8).wrapping_mul(37)).wrapping_add((address >> 8) as u8);
        }
        for base in [0x3000u16, 0x30fd] {
            for (offset, size) in [(1u16, 1usize), (254, 1), (255, 4)] {
                let mut bytes = [0u8; 4];
                let start = usize::from(base + offset);
                bytes[..size].copy_from_slice(&native.cpu.memory[start..start + size]);
                let loaded = u32::from_le_bytes(bytes);
                for mutate in [false, true] {
                    for seed in [0u32, 1, 0x1234_5678, u32::MAX] {
                        let result = native.dword(
                            &format!("offset_{offset}_{}", u8::from(mutate)),
                            &[
                                &base.to_le_bytes(),
                                &0x3300u16.to_le_bytes(),
                                &seed.to_le_bytes(),
                            ],
                        );
                        assert_eq!(result, loaded ^ seed.wrapping_mul(257));
                    }
                }
            }
        }
        native.call("overlap_snapshot", &[], 1);
        let start = usize::from(native.symbols["overlap"]);
        assert_eq!(&native.cpu.memory[start..start + 3], &[0x34, 0x34, 0x12]);
    }
}
