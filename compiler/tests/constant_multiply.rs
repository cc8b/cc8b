//! Constant multiply semantics checked independently by integer arithmetic,
//! Clang/GCC, guarded raw/optimized 6502 and handwritten same-ABI kernels.
mod support;
use eightbit_c::c99::{
    self,
    ir::{Address, Binary, Function, Inst, Local, Program, ValueType},
};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
const BASE: usize = 0x9000;
const EXTENT: usize = 8;
fn directory(kind: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "constant-multiply-{}-{}-{kind}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&path).unwrap();
    path
}
fn execute(command: &mut Command) -> Vec<u8> {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}
fn field(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|value| value.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
fn compilers() -> [String; 2] {
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|name| {
            Command::new(name)
                .arg("--version")
                .output()
                .is_ok_and(|out| {
                    out.status.success()
                        && !String::from_utf8_lossy(&out.stdout)
                            .to_lowercase()
                            .contains("clang")
                })
        })
        .expect("independent multiply tests require GNU GCC alongside Clang");
    ["clang".into(), gcc.into()]
}
#[derive(Clone)]
struct Abi {
    args: Vec<usize>,
    result: usize,
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    abi: HashMap<String, Abi>,
    directory: PathBuf,
    code: usize,
}
impl Native {
    fn new(source: &str, roots: &[String], optimized: bool, extra: &str) -> Self {
        let program = c99::compile(source, &[], roots, optimized).unwrap();
        let assembly = c99::backend::emit(&program).unwrap();
        let native = Self::assembly(program, assembly, extra);
        fs::write(native.directory.join("source.c"), source).unwrap();
        native
    }
    fn assembly(program: Program, mut assembly: String, extra: &str) -> Self {
        let directory = directory("native");
        let abi = program
            .functions
            .iter()
            .map(|f| {
                (
                    f.name.clone(),
                    Abi {
                        args: f
                            .params
                            .iter()
                            .map(|&p| usize::from(f.locals[p].size))
                            .collect(),
                        result: f.return_type.map_or(0, |t| usize::from(t.size)),
                    },
                )
            })
            .collect();
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(extra);
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin") as u16;
        let symbols: HashMap<String, u16> = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let f: Vec<_> = line.split_whitespace().collect();
                (f.len() == 3 && f[0] == "al").then(|| {
                    (
                        f[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(f[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let image = fs::read(binary).unwrap();
        assert!(usize::from(origin) + image.len() < BASE);
        let mut cpu = Cpu::new(&image, origin);
        let ram_end = field(&manifest, "bss_origin") + field(&manifest, "bss_bytes");
        cpu.allow_user_memory(0x200, ram_end - 0x200).unwrap();
        cpu.memory[0x200..ram_end].fill(0);
        let data = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        cpu.allow_user_memory(BASE as u16, EXTENT).unwrap();
        let code = usize::from(symbols["generated_end"] - origin);
        Self {
            cpu,
            symbols,
            abi,
            directory,
            code,
        }
    }
    fn call(&mut self, target: &str, name: &str, args: &[u32]) -> u32 {
        let abi = &self.abi[name];
        assert_eq!(args.len(), abi.args.len());
        for (index, (&value, &size)) in args.iter().zip(&abi.args).enumerate() {
            let at = usize::from(self.symbols[&format!("{name}__arg{index}")]);
            self.cpu.memory[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.symbols[target], &[])
            .unwrap_or_else(|error| panic!("{target}: {error}; {}", self.directory.display()));
        let at = usize::from(self.symbols[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..abi.result].copy_from_slice(&self.cpu.memory[at..at + abi.result]);
        u32::from_le_bytes(bytes)
    }
}

fn local(name: &str, size: u16) -> Local {
    Local {
        name: name.into(),
        size,
        alignment: 1,
        volatile: false,
    }
}
fn ty(width: u16) -> ValueType {
    ValueType {
        size: width,
        signed: false,
    }
}
fn modulo(value: u32, coefficient: u32, width: u16) -> u32 {
    let mask = if width == 1 {
        255
    } else if width == 2 {
        65535
    } else {
        u32::MAX
    };
    value.wrapping_mul(coefficient) & mask
}
fn arithmetic_program(width: u16, coefficients: &[u32], variant: u8) -> Program {
    let mut functions = Vec::new();
    for &coefficient in coefficients {
        let name = format!("m{width}_{coefficient}");
        let destination = match variant {
            1 => 1,
            2 => 2,
            _ => 3,
        };
        functions.push(Function {
            name,
            params: vec![0],
            return_type: Some(ty(width)),
            locals: vec![local("input", width)],
            values: vec![ValueType::WORD, ty(width), ty(width), ty(width)],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Local(0),
                },
                Inst::Load {
                    dst: 1,
                    address: 0,
                    volatile: false,
                },
                Inst::Const {
                    dst: 2,
                    value: coefficient,
                },
                Inst::Binary {
                    dst: destination,
                    op: Binary::Mul,
                    lhs: 1,
                    rhs: 2,
                },
                Inst::Return(Some(destination)),
            ],
        });
    }
    Program {
        objects: vec![],
        roots: functions.iter().map(|f| f.name.clone()).collect(),
        functions,
    }
}
fn native_program(mut p: Program, optimized: bool) -> Native {
    if optimized {
        c99::opt::optimize(&mut p).unwrap();
    }
    c99::verify::verify(&p).unwrap();
    let a = c99::backend::emit(&p).unwrap();
    Native::assembly(p, a, "")
}
#[test]
fn every_byte_coefficient_and_word_three_five_match_modular_arithmetic() {
    let mut calls = 0;
    for width in [1, 2] {
        let coefficients = if width == 1 {
            (0..=255).collect::<Vec<_>>()
        } else {
            vec![3, 5]
        };
        for variant in 0..3 {
            for optimized in [false, true] {
                let mut n =
                    native_program(arithmetic_program(width, &coefficients, variant), optimized);
                for &coefficient in &coefficients {
                    let name = format!("m{width}_{coefficient}");
                    for value in 0..=if width == 1 { 255 } else { 65535 } {
                        assert_eq!(n.call(&name,&name,&[value]),modulo(value,coefficient,width),"width{width} coefficient{coefficient} value{value} reused{variant} opt{optimized}");
                        calls += 1;
                    }
                }
            }
        }
    }
    println!("{calls} direct BYTE/WORD multiplication calls, all coefficients/values and distinct/source/coefficient destination IDs");
}
fn source_chunk(begin: u32, end: u32) -> String {
    let mut s = String::from("#include <stdint.h>\n");
    for coefficient in begin..end {
        for commuted in [false, true] {
            let name = format!("b{coefficient}_{}", u8::from(commuted));
            let expression = if commuted {
                format!("{coefficient}u*value")
            } else {
                format!("value*{coefficient}u")
            };
            s.push_str(&format!(
                "uint8_t {name}(uint8_t value){{return (uint8_t)({expression});}}\n"
            ));
        }
    }
    s
}
const WIDE_SOURCE: &str = r#"
#include <stdint.h>
uint16_t w3(uint16_t value){return (uint16_t)(value*3u);}
uint16_t w3c(uint16_t value){return (uint16_t)(3u*value);}
uint16_t w5(uint16_t value){return (uint16_t)(value*5u);}
uint16_t w5c(uint16_t value){return (uint16_t)(5u*value);}
uint16_t wide3(uint8_t value){return (uint16_t)((uint16_t)value*3u);}
uint16_t wide3c(uint8_t value){return (uint16_t)(3u*(uint16_t)value);}
uint16_t wide6(uint8_t value){return (uint16_t)((uint16_t)value*6u);}
uint16_t wide6c(uint8_t value){return (uint16_t)(6u*(uint16_t)value);}
int16_t signed3(int16_t value){return (int16_t)(value*3);}
int16_t signed5(int16_t value){return (int16_t)(value*5);}
int8_t signedbyte3(int8_t value){return (int8_t)(value*3);}
uint32_t long3(uint32_t value){return value*3ul;}
uint32_t long7(uint32_t value){return value*7ul;}
uint16_t word7(uint16_t value){return (uint16_t)(value*7u);}
uint16_t variable(uint16_t value,uint16_t coefficient){return (uint16_t)(value*coefficient);}
"#;
#[test]
fn c_source_promotions_commutation_signed_domains_and_wider_fallbacks() {
    let mut calls = 0;
    for optimized in [false, true] {
        for chunk in 0..4 {
            let mut n = Native::new(
                &source_chunk(chunk * 64, (chunk + 1) * 64),
                &[],
                optimized,
                "",
            );
            for coefficient in chunk * 64..(chunk + 1) * 64 {
                for commuted in [false, true] {
                    let name = format!("b{coefficient}_{}", u8::from(commuted));
                    for value in 0..=255 {
                        assert_eq!(
                            n.call(&name, &name, &[value]),
                            modulo(value, coefficient, 1)
                        );
                        calls += 1;
                    }
                }
            }
        }
        let mut n = Native::new(WIDE_SOURCE, &[], optimized, "");
        for (name, coefficient, maximum, width) in [
            ("w3", 3, 65535, 2),
            ("w3c", 3, 65535, 2),
            ("w5", 5, 65535, 2),
            ("w5c", 5, 65535, 2),
            ("wide3", 3, 255, 2),
            ("wide3c", 3, 255, 2),
            ("wide6", 6, 255, 2),
            ("wide6c", 6, 255, 2),
        ] {
            for value in 0..=maximum {
                assert_eq!(
                    n.call(name, name, &[value]),
                    modulo(value, coefficient, width)
                );
                calls += 1;
            }
        }
        for (name, coefficient, limit) in [("signed3", 3, 10922), ("signed5", 5, 6553)] {
            for value in -limit..=limit {
                let v = value as i16 as u16 as u32;
                assert_eq!(
                    n.call(name, name, &[v]),
                    (value * coefficient) as i16 as u16 as u32
                );
                calls += 1;
            }
        }
        for value in -42i16..=42 {
            assert_eq!(
                n.call("signedbyte3", "signedbyte3", &[value as i8 as u8 as u32]),
                (value * 3) as i8 as u8 as u32
            );
            calls += 1;
        }
        for value in (0..=65535u32).step_by(31) {
            let wide = ((value ^ 0xa55a) << 16) | value;
            for (name, coefficient) in [("long3", 3), ("long7", 7)] {
                assert_eq!(n.call(name, name, &[wide]), wide.wrapping_mul(coefficient));
                calls += 1;
            }
            assert_eq!(n.call("word7", "word7", &[value]), modulo(value, 7, 2));
            assert_eq!(
                n.call("variable", "variable", &[value, value ^ 0x5aa5]),
                modulo(value, value ^ 0x5aa5, 2)
            );
            calls += 2;
        }
    }
    println!("{calls} C-source raw/optimized calls across promotions, commutation, signed defined domains and fallbacks");
}
const EFFECTS: &str = r#"
#include <stdint.h>
uint8_t aliasbyte(uint8_t *p,uint8_t *q){uint8_t old=*p;*q=0x5au;return (uint8_t)(old*7u);}
uint16_t aliasword(uint16_t *p,uint8_t *q){uint16_t old=*p;*q=0x5au;return (uint16_t)(old*5u);}
uint16_t volatilewide(volatile uint8_t *p){uint8_t v=*p;return (uint16_t)((uint16_t)v*6u);}
uint16_t volatileword(volatile uint16_t *p){uint16_t v=*p;return (uint16_t)(v*3u);}
uint8_t volatiletwice(volatile uint8_t *p,volatile uint8_t *q){uint8_t a=*p;*q=(uint8_t)(a+1u);return (uint8_t)(a*3u+*p*5u);}
static uint8_t tick(volatile uint8_t *p){uint8_t v=p[0];p[0]=(uint8_t)(v+1u);return p[1];}
uint16_t callwide(volatile uint8_t *p){return (uint16_t)((uint16_t)tick(p)*3u);}
"#;
#[test]
fn saved_inputs_aliases_volatile_reads_and_calls_remain_observable() {
    let mut calls = 0;
    for optimized in [false, true] {
        let mut n = Native::new(EFFECTS, &[], optimized, "");
        for low in 0..=255u32 {
            let initial = [
                low as u8,
                (low ^ 0xa5) as u8,
                0x63,
                0xc1,
                0x92,
                0x17,
                0xbe,
                0x44,
            ];
            let word = u16::from_le_bytes(initial[..2].try_into().unwrap()) as u32;
            for offset in 0..4 {
                for (name, value, width, coefficient) in
                    [("aliasbyte", low, 1, 7), ("aliasword", word, 2, 5)]
                {
                    n.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&initial);
                    assert_eq!(
                        n.call(name, name, &[BASE as u32, (BASE + offset) as u32]),
                        modulo(value, coefficient, width)
                    );
                    let mut expected = initial;
                    expected[offset] = 0x5a;
                    assert_eq!(&n.cpu.memory[BASE..BASE + EXTENT], &expected);
                    calls += 1;
                }
            }
            for (name, width, coefficient) in [("volatilewide", 1, 6), ("volatileword", 2, 3)] {
                n.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&initial);
                n.cpu.trace_user_memory(true);
                let wanted = if width == 1 {
                    low * coefficient
                } else {
                    modulo(word, coefficient, 2)
                };
                assert_eq!(n.call(name, name, &[BASE as u32]), wanted);
                let expected: Vec<_> = (0..width)
                    .map(|i| MemoryAccess::Read {
                        address: (BASE + i) as u16,
                        value: initial[i],
                    })
                    .collect();
                assert_eq!(external_trace(&n), expected);
                assert_eq!(&n.cpu.memory[BASE..BASE + EXTENT], &initial);
                calls += 1;
            }
            for offset in 0..2 {
                n.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&initial);
                n.cpu.trace_user_memory(true);
                let next = (low as u8).wrapping_add(1);
                let last = if offset == 0 { next } else { low as u8 };
                assert_eq!(
                    n.call(
                        "volatiletwice",
                        "volatiletwice",
                        &[BASE as u32, (BASE + offset) as u32]
                    ),
                    (low * 3 + u32::from(last) * 5) & 255
                );
                assert_eq!(
                    external_trace(&n),
                    [
                        MemoryAccess::Read {
                            address: BASE as u16,
                            value: low as u8
                        },
                        MemoryAccess::Write {
                            address: (BASE + offset) as u16,
                            value: next
                        },
                        MemoryAccess::Read {
                            address: BASE as u16,
                            value: last
                        }
                    ]
                );
                calls += 1;
            }
            n.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&initial);
            n.cpu.trace_user_memory(true);
            assert_eq!(
                n.call("callwide", "callwide", &[BASE as u32]),
                u32::from(initial[1]) * 3
            );
            assert_eq!(
                external_trace(&n),
                [
                    MemoryAccess::Read {
                        address: BASE as u16,
                        value: initial[0]
                    },
                    MemoryAccess::Write {
                        address: BASE as u16,
                        value: initial[0].wrapping_add(1)
                    },
                    MemoryAccess::Read {
                        address: BASE as u16 + 1,
                        value: initial[1]
                    }
                ]
            );
            calls += 1;
            n.cpu.trace_user_memory(false);
        }
    }
    println!("{calls} native alias/volatile/call cases with exact external memory traces");
}
#[test]
fn mutable_sources_coefficients_intermediates_and_joins_keep_current_values() {
    let mut calls = 0;
    for width in [1, 2] {
        for variant in 0..4 {
            for optimized in [false, true] {
                let mut p = arithmetic_program(width, &[3], 0);
                let f = &mut p.functions[0];
                f.values
                    .extend([ty(width), ValueType::WORD, ValueType::BYTE]);
                f.locals.push(local("condition", 1));
                f.params.push(1);
                let end = f.instructions.len() - 2;
                let tail = match variant {
                    0 => vec![
                        Inst::Const {
                            dst: 4,
                            value: 0x5a,
                        },
                        Inst::Copy { dst: 1, src: 4 },
                    ],
                    1 => vec![Inst::Const { dst: 2, value: 5 }],
                    2 => vec![Inst::Binary {
                        dst: 1,
                        op: Binary::Mul,
                        lhs: 1,
                        rhs: 2,
                    }],
                    _ => vec![
                        Inst::Address {
                            dst: 5,
                            address: Address::Local(1),
                        },
                        Inst::Load {
                            dst: 6,
                            address: 5,
                            volatile: false,
                        },
                        Inst::Branch {
                            condition: 6,
                            yes: 0,
                            no: 1,
                        },
                        Inst::Label(0),
                        Inst::Const { dst: 2, value: 5 },
                        Inst::Jump(2),
                        Inst::Label(1),
                        Inst::Const { dst: 2, value: 3 },
                        Inst::Label(2),
                    ],
                };
                f.instructions.splice(end..end, tail);
                let name = f.name.clone();
                let mut n = native_program(p, optimized);
                for value in 0..=if width == 1 { 255 } else { 65535 } {
                    for branch in [0, 1] {
                        let (input, coefficient) = match variant {
                            0 => (0x5a, 3),
                            1 => (value, 5),
                            2 => (value, 9),
                            _ => (value, if branch == 0 { 3 } else { 5 }),
                        };
                        assert_eq!(n.call(&name,&name,&[value,branch]),modulo(input,coefficient,width),"width{width} variant{variant} value{value} branch{branch} optimized{optimized}");
                        calls += 1;
                    }
                }
            }
        }
    }
    println!("{calls} mutable-source/coefficient/branch native calls");
}
#[test]
fn partially_overlapping_source_and_result_storage_preserves_full_input() {
    let mut calls = 0;
    for width in [1, 2] {
        for coefficient in if width == 1 {
            vec![3, 7, 255]
        } else {
            vec![3, 5]
        } {
            for delta in [-1i8, 0, 1] {
                for optimized in [false, true] {
                    let name = "__eb_obj_alias";
                    let t = ty(width);
                    let f = Function {
                        name: name.into(),
                        params: vec![0],
                        return_type: Some(t),
                        locals: vec![local("input", width)],
                        values: vec![
                            t,
                            t,
                            ValueType::WORD,
                            ValueType::WORD,
                            ValueType::WORD,
                            ValueType::WORD,
                            t,
                            t,
                            t,
                        ],
                        instructions: vec![
                            Inst::Address {
                                dst: 2,
                                address: Address::Local(0),
                            },
                            Inst::Load {
                                dst: 0,
                                address: 2,
                                volatile: false,
                            },
                            Inst::Address {
                                dst: 3,
                                address: Address::Value(0),
                            },
                            Inst::Const {
                                dst: 5,
                                value: u32::from(delta.unsigned_abs()),
                            },
                            Inst::Binary {
                                dst: 4,
                                op: if delta < 0 { Binary::Sub } else { Binary::Add },
                                lhs: 3,
                                rhs: 5,
                            },
                            Inst::Load {
                                dst: 1,
                                address: 4,
                                volatile: false,
                            },
                            Inst::Const {
                                dst: 6,
                                value: coefficient,
                            },
                            Inst::Binary {
                                dst: 0,
                                op: Binary::Mul,
                                lhs: 1,
                                rhs: 6,
                            },
                            Inst::Const {
                                dst: 7,
                                value: 0x5a,
                            },
                            Inst::Binary {
                                dst: 8,
                                op: Binary::Xor,
                                lhs: 0,
                                rhs: 7,
                            },
                            Inst::Return(Some(8)),
                        ],
                    };
                    let mut p = Program {
                        objects: vec![],
                        functions: vec![f],
                        roots: vec![name.into()],
                    };
                    if optimized {
                        c99::opt::optimize(&mut p).unwrap();
                    }
                    let pinned = p.functions[0]
                        .instructions
                        .iter()
                        .find_map(|i| {
                            if let Inst::Address {
                                address: Address::Value(v),
                                ..
                            } = i
                            {
                                Some(*v)
                            } else {
                                None
                            }
                        })
                        .unwrap();
                    let mut a = c99::backend::emit(&p).unwrap();
                    a.push_str(&format!("\n.export alias_value\nalias_value={name}__value{pinned}\n.segment \"BSS\"\n.res 8\n"));
                    let mut n = Native::assembly(p, a, "");
                    let at = usize::from(n.symbols["alias_value"]);
                    for input in 0u32..=if width == 1 { 255 } else { 65535 } {
                        let neighbor = (input as u8).wrapping_mul(37) ^ 0xa5;
                        n.cpu.memory[at - 1..at + usize::from(width) + 1].fill(neighbor);
                        let mut storage = vec![neighbor; usize::from(width) + 2];
                        storage[1..1 + usize::from(width)]
                            .copy_from_slice(&input.to_le_bytes()[..usize::from(width)]);
                        let start = (1i8 + delta) as usize;
                        let mut b = [0; 4];
                        b[..usize::from(width)]
                            .copy_from_slice(&storage[start..start + usize::from(width)]);
                        let wanted = modulo(u32::from_le_bytes(b), coefficient, width) ^ 0x5a;
                        assert_eq!(n.call(name,name,&[input]),wanted,"width{width} coefficient{coefficient} delta{delta} input{input} opt{optimized}");
                        calls += 1;
                    }
                }
            }
        }
    }
    println!("{calls} partially overlapping physical source/result cases");
}

fn external_trace(n: &Native) -> Vec<MemoryAccess> {
    n.cpu
        .memory_accesses()
        .iter()
        .copied()
        .filter(|access| match access {
            MemoryAccess::Read { address, .. } | MemoryAccess::Write { address, .. } => {
                (BASE..BASE + EXTENT).contains(&usize::from(*address))
            }
        })
        .collect()
}
#[test]
fn exact_widening_three_six_and_physical_aliases_keep_both_result_bytes() {
    let mut calls = 0;
    for coefficient in [3, 6] {
        for commuted in [false, true] {
            for optimized in [false, true] {
                let name = "wide";
                let (lhs, rhs) = if commuted { (2, 1) } else { (1, 2) };
                let f = Function {
                    name: name.into(),
                    params: vec![0],
                    return_type: Some(ValueType::WORD),
                    locals: vec![local("input", 1)],
                    values: vec![
                        ValueType::WORD,
                        ValueType::BYTE,
                        ValueType::BYTE,
                        ValueType::WORD,
                    ],
                    instructions: vec![
                        Inst::Address {
                            dst: 0,
                            address: Address::Local(0),
                        },
                        Inst::Load {
                            dst: 1,
                            address: 0,
                            volatile: false,
                        },
                        Inst::Const {
                            dst: 2,
                            value: coefficient,
                        },
                        Inst::WideningMul { dst: 3, lhs, rhs },
                        Inst::Return(Some(3)),
                    ],
                };
                let p = Program {
                    objects: vec![],
                    functions: vec![f],
                    roots: vec![name.into()],
                };
                let mut n = native_program(p, optimized);
                for value in 0..=255 {
                    assert_eq!(n.call(name, name, &[value]), value * coefficient);
                    calls += 1;
                }
            }
        }
    }
    for coefficient in [3, 6] {
        for delta in [-1i8, 0, 1] {
            for optimized in [false, true] {
                let name = "wide_alias";
                let f = Function {
                    name: name.into(),
                    params: vec![0],
                    return_type: Some(ValueType::WORD),
                    locals: vec![local("input", 2)],
                    values: vec![
                        ValueType::WORD,
                        ValueType::BYTE,
                        ValueType::WORD,
                        ValueType::WORD,
                        ValueType::WORD,
                        ValueType::WORD,
                        ValueType::BYTE,
                        ValueType::WORD,
                        ValueType::WORD,
                    ],
                    instructions: vec![
                        Inst::Address {
                            dst: 2,
                            address: Address::Local(0),
                        },
                        Inst::Load {
                            dst: 0,
                            address: 2,
                            volatile: false,
                        },
                        Inst::Address {
                            dst: 3,
                            address: Address::Value(0),
                        },
                        Inst::Const {
                            dst: 5,
                            value: u32::from(delta.unsigned_abs()),
                        },
                        Inst::Binary {
                            dst: 4,
                            op: if delta < 0 { Binary::Sub } else { Binary::Add },
                            lhs: 3,
                            rhs: 5,
                        },
                        Inst::Load {
                            dst: 1,
                            address: 4,
                            volatile: false,
                        },
                        Inst::Const {
                            dst: 6,
                            value: coefficient,
                        },
                        Inst::WideningMul {
                            dst: 0,
                            lhs: 1,
                            rhs: 6,
                        },
                        Inst::Const {
                            dst: 7,
                            value: 0x5a,
                        },
                        Inst::Binary {
                            dst: 8,
                            op: Binary::Xor,
                            lhs: 0,
                            rhs: 7,
                        },
                        Inst::Return(Some(8)),
                    ],
                };
                let mut p = Program {
                    objects: vec![],
                    functions: vec![f],
                    roots: vec![name.into()],
                };
                if optimized {
                    c99::opt::optimize(&mut p).unwrap();
                }
                let pinned = p.functions[0]
                    .instructions
                    .iter()
                    .find_map(|i| {
                        if let Inst::Address {
                            address: Address::Value(v),
                            ..
                        } = i
                        {
                            Some(*v)
                        } else {
                            None
                        }
                    })
                    .unwrap();
                let mut a = c99::backend::emit(&p).unwrap();
                a.push_str(&format!("\n.export alias_value\nalias_value={name}__value{pinned}\n.segment \"BSS\"\n.res 8\n"));
                let mut n = Native::assembly(p, a, "");
                let at = usize::from(n.symbols["alias_value"]);
                for input in 0..=65535u32 {
                    let neighbor = (input as u8).wrapping_mul(37) ^ 0xa5;
                    n.cpu.memory[at - 1..at + 3].fill(neighbor);
                    let mut bytes = [neighbor; 4];
                    bytes[1..3].copy_from_slice(&(input as u16).to_le_bytes());
                    let original = u32::from(bytes[(1 + delta) as usize]);
                    assert_eq!(
                        n.call(name, name, &[input]),
                        (original * coefficient) ^ 0x5a,
                        "wide{coefficient} delta{delta} input{input} opt{optimized}"
                    );
                    calls += 1;
                }
            }
        }
    }
    println!("{calls} exact widening/direct-return and overlapping physical-output cases");
}
#[test]
fn host_compilers_match_independent_constant_multiply_streams() {
    let d = directory("host");
    let file = d.join("source.c");
    let mut source = source_chunk(0, 256);
    source.push_str(WIDE_SOURCE);
    source.push_str("#include <stdio.h>\nstatic void emit(uint32_t n,unsigned bytes){while(bytes--){putchar((int)(n&255u));n>>=8;}}\nint main(void){unsigned value;int signed_value;\n");
    let mut expected = Vec::new();
    for coefficient in 0..=255u32 {
        for commuted in [false, true] {
            source.push_str(&format!(
                "for(value=0;value<256u;++value)emit(b{coefficient}_{}((uint8_t)value),1);\n",
                u8::from(commuted)
            ));
            for value in 0..=255 {
                expected.push(modulo(value, coefficient, 1) as u8);
            }
        }
    }
    for (name, coefficient, maximum) in [
        ("w3", 3, 65535),
        ("w3c", 3, 65535),
        ("w5", 5, 65535),
        ("w5c", 5, 65535),
        ("wide3", 3, 255),
        ("wide3c", 3, 255),
        ("wide6", 6, 255),
        ("wide6c", 6, 255),
    ] {
        source.push_str(&format!(
            "for(value=0;value<={}u;++value)emit({name}(value),2);\n",
            maximum
        ));
        for value in 0..=maximum {
            expected.extend_from_slice(&(modulo(value, coefficient, 2) as u16).to_le_bytes());
        }
    }
    for (name, coefficient, limit) in [("signed3", 3, 10922), ("signed5", 5, 6553)] {
        source.push_str(&format!("for(signed_value=-{limit};signed_value<={limit};++signed_value)emit((uint16_t){name}((int16_t)signed_value),2);\n"));
        for value in -limit..=limit {
            expected.extend_from_slice(&((value * coefficient) as i16).to_le_bytes());
        }
    }
    source.push_str("return 0;}\n");
    fs::write(&file, &source).unwrap();
    for (index, cc) in compilers().iter().enumerate() {
        for opt in ["-O0", "-O2"] {
            let out = d.join(format!("host-{index}{opt}"));
            execute(
                Command::new(cc)
                    .args(["-std=c99", opt, "-Wall", "-Wextra", "-Werror"])
                    .arg(&file)
                    .arg("-o")
                    .arg(&out),
            );
            assert_eq!(execute(&mut Command::new(out)), expected);
        }
    }
    println!(
        "Clang/GCC O0/O2 agree on {} independently computed result bytes",
        expected.len()
    );
}
#[test]
fn identical_abi_handwritten_and_optional_saved_compiler_costs() {
    let mut report =
        String::from("kernel,variant,code_bytes,calls,min_cycles,mean_cycles,max_cycles\n");
    for (name, input_width, output_width, coefficient, hand_bytes, hand_cycles) in [
        ("b3", 1, 1, 3, 12, 22),
        ("b7", 1, 1, 7, 14, 26),
        ("b255", 1, 1, 255, 10, 18),
        ("w3", 2, 2, 3, 34, 52),
        ("w5", 2, 2, 5, 40, 64),
        ("wide3", 1, 2, 3, 24, 40),
        ("wide6", 1, 2, 6, 28, 48),
    ] {
        let source=format!("#include <stdint.h>\nuint{}_t {name}(uint{}_t value){{return (uint{}_t)(value*{coefficient}u);}}\n",output_width*8,input_width*8,output_width*8);
        let roots = [name.to_owned()];
        let mut n = Native::new(
            &source,
            &roots,
            true,
            include_str!("fixtures/constant_multiply_handwritten_6502.s"),
        );
        assert_eq!(
            usize::from(n.symbols["hand_end"] - n.symbols["hand"]),
            hand_bytes
        );
        let mut baseline =
            std::env::var_os("EIGHTBIT_CONSTANT_MUL_BASELINE_COMPILER").map(|path| {
                let s = n.directory.join("baseline.c");
                let a = n.directory.join("baseline.s");
                fs::write(&s, &source).unwrap();
                execute(
                    Command::new(path)
                        .args(["--whole-program", "--entry", name])
                        .arg(s)
                        .arg(&a),
                );
                Native::assembly(
                    c99::compile(&source, &[], &roots, true).unwrap(),
                    fs::read_to_string(a).unwrap(),
                    "",
                )
            });
        let inputs = if input_width == 1 { 256 } else { 65536 };
        for variant in ["generated", "handwritten", "baseline"] {
            if variant == "baseline" && baseline.is_none() {
                continue;
            }
            let mut min = u64::MAX;
            let mut max = 0;
            let mut total = 0;
            for value in 0..inputs {
                let machine = if variant == "baseline" {
                    baseline.as_mut().unwrap()
                } else {
                    &mut n
                };
                let target = if variant == "handwritten" {
                    "hand"
                } else {
                    name
                };
                assert_eq!(
                    machine.call(target, name, &[value]),
                    modulo(value, coefficient, output_width)
                );
                let cycles = machine.cpu.last_cycles();
                min = min.min(cycles);
                max = max.max(cycles);
                total += cycles;
                if variant == "handwritten" {
                    assert_eq!(cycles, hand_cycles);
                }
            }
            let code = if variant == "handwritten" {
                hand_bytes
            } else if variant == "baseline" {
                baseline.as_ref().unwrap().code
            } else {
                n.code
            };
            report.push_str(&format!(
                "{name},{variant},{code},{inputs},{min},{:.6},{max}\n",
                total as f64 / f64::from(inputs)
            ));
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/constant-multiply-costs.csv");
    fs::write(&path, &report).unwrap();
    println!("{report}Costs: {}", path.display());
}
