//! Direct result placement checked independently by integer arithmetic,
//! Clang/GCC, guarded raw/optimized 6502 and handwritten same-ABI kernels.
mod support;
use eightbit_c::c99::{
    self,
    ir::{Address, Binary, Function, Inst, Local, Object, Program, ValueType},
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
            "result-placement-{}-{}-{kind}",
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
        .expect("independent placement tests require GNU GCC alongside Clang");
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
fn mask(value: u32, width: u16) -> u32 {
    let mask = if width == 1 {
        255
    } else if width == 2 {
        65535
    } else {
        u32::MAX
    };
    value & mask
}

const OPERATIONS: [(&str, &str, Binary); 5] = [
    ("add", "+", Binary::Add),
    ("sub", "-", Binary::Sub),
    ("and", "&", Binary::And),
    ("or", "|", Binary::Or),
    ("xor", "^", Binary::Xor),
];
fn wanted(left: u32, right: u32, op: Binary, width: u16) -> u32 {
    mask(
        match op {
            Binary::Add => left.wrapping_add(right),
            Binary::Sub => left.wrapping_sub(right),
            Binary::And => left & right,
            Binary::Or => left | right,
            Binary::Xor => left ^ right,
            _ => unreachable!(),
        },
        width,
    )
}
fn source() -> String {
    let mut out = String::from("#include <stdint.h>\nuint8_t g1; uint16_t g2; uint32_t g4;\n");
    for width in [1, 2, 4] {
        for (name, symbol, _) in OPERATIONS {
            let bits = width * 8;
            out.push_str(&format!("uint{bits}_t r{width}_{name}(uint{bits}_t a,uint{bits}_t b){{return (uint{bits}_t)(a{symbol}b);}}\nvoid s{width}_{name}(uint{bits}_t a,uint{bits}_t b){{g{width}=(uint{bits}_t)(a{symbol}b);}}\n"));
        }
    }
    out
}
fn read(n: &Native, address: usize, width: u16) -> u32 {
    let mut bytes = [0; 4];
    bytes[..usize::from(width)]
        .copy_from_slice(&n.cpu.memory[address..address + usize::from(width)]);
    u32::from_le_bytes(bytes)
}

#[test]
fn placed_pointer_addition_retains_the_scaled_value_and_its_carry() {
    let source = r#"
#include <cc8b.h>
CC8B_BSS uintptr_t current;
CC8B_BSS uint8_t bytes[768];
void locate(uint8_t index) { current = (uintptr_t)(bytes + 3u * (uint16_t)index); }
uint16_t distance(uint16_t end) { return (uint16_t)(0x3120u - end); }
"#;
    let roots = ["locate".into(), "distance".into()];
    let mut image = Native::new(source, &roots, true, "");
    let base = u32::from(image.symbols["bytes"]);
    let output = usize::from(image.symbols["current"]);
    assert_ne!(
        base & 0xff,
        0,
        "exercise low-byte carry into the relocation"
    );
    for i in 0..=255u32 {
        image.call("locate", "locate", &[i]);
        let address = base + 3 * i;
        assert_eq!(read(&image, output, 2), address);
        let value = i * 257;
        assert_eq!(
            image.call("distance", "distance", &[value]),
            0x3120u32.wrapping_sub(value) & 0xffff
        );
    }
    let asm = fs::read_to_string(image.directory.join("program.asm")).unwrap();
    assert!(asm.contains("adc #<__eb_obj_bytes"));
    assert!(asm.contains("adc #>__eb_obj_bytes"));
}

#[test]
fn complete_byte_pairs_words_and_wide_boundaries_reach_final_storage() {
    let mut calls = 0;
    for optimized in [false, true] {
        let mut n = Native::new(&source(), &[], optimized, "");
        for width in [1, 2, 4] {
            for (op_name, _, op) in OPERATIONS {
                let returning = format!("r{width}_{op_name}");
                let storing = format!("s{width}_{op_name}");
                let at = usize::from(n.symbols[&format!("g{width}")]);
                for seed in 0..65536u32 {
                    let (left, right) = match width {
                        1 => (seed & 255, seed >> 8),
                        2 => (seed, seed.rotate_left(5) ^ 0xa55a),
                        _ => (
                            seed.wrapping_mul(0x10001),
                            seed.rotate_left(17) ^ 0x81ff_7f00,
                        ),
                    };
                    let result = wanted(left, mask(right, width), op, width);
                    assert_eq!(n.call(&returning, &returning, &[left, right]), result);
                    n.cpu.memory[at..at + usize::from(width)].fill(0x35);
                    n.call(&storing, &storing, &[left, right]);
                    assert_eq!(read(&n, at, width), result);
                    calls += 2;
                }
            }
        }
    }
    println!("{calls} raw/optimized final-store and memory-return cases");
}

fn overlap_program(width: u16, op: Binary, left: u32, right: u32, output: u32) -> Program {
    let t = ty(width);
    Program {
        roots: vec!["overlap".into()],
        objects: vec![Object {
            placement: Default::default(),
            name: "bytes".into(),
            data: vec![0; 16],
            relocations: vec![],
            read_only: false,
            alignment: 1,
        }],
        functions: vec![Function {
            name: "overlap".into(),
            params: vec![],
            return_type: None,
            locals: vec![],
            values: vec![ValueType::WORD; 7]
                .into_iter()
                .chain([t, t, t])
                .collect(),
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Global("bytes".into()),
                },
                Inst::Const {
                    dst: 1,
                    value: left,
                },
                Inst::Const {
                    dst: 2,
                    value: right,
                },
                Inst::Const {
                    dst: 3,
                    value: output,
                },
                Inst::Binary {
                    dst: 4,
                    op: Binary::Add,
                    lhs: 0,
                    rhs: 1,
                },
                Inst::Binary {
                    dst: 5,
                    op: Binary::Add,
                    lhs: 0,
                    rhs: 2,
                },
                Inst::Binary {
                    dst: 6,
                    op: Binary::Add,
                    lhs: 0,
                    rhs: 3,
                },
                Inst::Load {
                    dst: 7,
                    address: 4,
                    volatile: false,
                },
                Inst::Load {
                    dst: 8,
                    address: 5,
                    volatile: false,
                },
                Inst::Binary {
                    dst: 9,
                    op,
                    lhs: 7,
                    rhs: 8,
                },
                Inst::Store {
                    address: 6,
                    src: 9,
                    volatile: false,
                },
                Inst::Return(None),
            ],
        }],
    }
}
fn native_program(mut p: Program, optimized: bool) -> Native {
    if optimized {
        c99::opt::optimize(&mut p).unwrap();
    }
    let a = c99::backend::emit(&p).unwrap();
    Native::assembly(p, a, "")
}
#[test]
fn overlapping_fields_preserve_original_operands_in_both_directions() {
    let mut calls = 0;
    for optimized in [false, true] {
        for width in [1, 2, 4] {
            for (_, _, op) in OPERATIONS {
                for (left, right, output) in [
                    (4, 9, 3),
                    (4, 9, 4),
                    (4, 9, 5),
                    (9, 4, 3),
                    (9, 4, 4),
                    (9, 4, 5),
                    (4, 5, 4),
                    (4, 3, 4),
                ] {
                    let mut n =
                        native_program(overlap_program(width, op, left, right, output), optimized);
                    let base = usize::from(n.symbols["bytes"]);
                    for input in 0..=if width == 1 { 255u32 } else { 65535 } {
                        let mut bytes = [0u8; 16];
                        for (i, byte) in bytes.iter_mut().enumerate() {
                            *byte =
                                (input.rotate_left(i as u32) as u8).wrapping_add((i * 37) as u8);
                        }
                        bytes[left as usize..left as usize + usize::from(width)].copy_from_slice(
                            &input.wrapping_mul(0x10001).to_le_bytes()[..usize::from(width)],
                        );
                        n.cpu.memory[base..base + 16].copy_from_slice(&bytes);
                        let result = wanted(
                            read(&n, base + left as usize, width),
                            read(&n, base + right as usize, width),
                            op,
                            width,
                        );
                        bytes[output as usize..output as usize + usize::from(width)]
                            .copy_from_slice(&result.to_le_bytes()[..usize::from(width)]);
                        n.call("overlap", "overlap", &[]);
                        assert_eq!(&n.cpu.memory[base..base+16],&bytes,"{op:?} width{width} offsets{left}/{right}/{output} input{input} optimized{optimized}");
                        calls += 1;
                    }
                }
            }
        }
    }
    println!("{calls} exact, shifted and two-source overlap cases");
}

#[test]
fn numeric_aliases_and_out_of_object_extents_keep_the_snapshot_fallback() {
    let mut calls = 0;
    for optimized in [false, true] {
        for width in [2, 4] {
            for (_, _, op) in OPERATIONS {
                for variant in 0..3 {
                    let mut p = overlap_program(width, op, 4, 9, 5);
                    if variant == 0 {
                        // The linker places this first object at $0200. The
                        // explicit numeric source aliases the target object,
                        // but no symbolic disjointness may be inferred.
                        p.functions[0].instructions[4] = Inst::Const {
                            dst: 4,
                            value: 0x204,
                        };
                    } else {
                        p.objects[0].data.truncate(8);
                        p.objects.push(Object {
                            placement: Default::default(),
                            name: "neighbor".into(),
                            data: vec![0; 8],
                            relocations: vec![],
                            read_only: false,
                            alignment: 1,
                        });
                        // Keep the adjacent allocated object live in optimized
                        // IR; otherwise dead-object removal puts private frame
                        // bytes here and their writes are not user observations.
                        p.functions[0]
                            .values
                            .extend([ValueType::WORD, ValueType::BYTE]);
                        p.functions[0].instructions.splice(
                            0..0,
                            [
                                Inst::Address {
                                    dst: 10,
                                    address: Address::Global("neighbor".into()),
                                },
                                Inst::Load {
                                    dst: 11,
                                    address: 10,
                                    volatile: true,
                                },
                            ],
                        );
                        if variant == 2 {
                            p.functions[0].instructions[5] = Inst::Const { dst: 3, value: 7 };
                        }
                    }
                    let mut n = native_program(p, optimized);
                    let base = usize::from(n.symbols["bytes"]);
                    assert_eq!(base, 0x200);
                    let output = if variant == 2 { 7 } else { 5 };
                    for seed in 0..65536u32 {
                        let mut expected = [0u8; 16];
                        for (i, b) in expected.iter_mut().enumerate() {
                            *b = (seed.rotate_left(i as u32) as u8).wrapping_add(i as u8 * 11);
                        }
                        n.cpu.memory[base..base + 16].copy_from_slice(&expected);
                        let result = wanted(
                            read(&n, base + 4, width),
                            read(&n, base + 9, width),
                            op,
                            width,
                        );
                        expected[output..output + usize::from(width)]
                            .copy_from_slice(&result.to_le_bytes()[..usize::from(width)]);
                        n.call("overlap", "overlap", &[]);
                        assert_eq!(
                            &n.cpu.memory[base..base + 16],
                            &expected,
                            "width{width} variant{variant} {op:?} seed{seed} opt{optimized}"
                        );
                        calls += 1;
                    }
                }
            }
        }
    }
    println!("{calls} numeric and out-of-object snapshot fallback cases");
}

const EFFECT_SOURCE: &str = r#"
#include <stdint.h>
uint16_t global_result;
uint16_t snapshot(uint16_t *p,uint16_t *q){uint16_t saved=*p;*q=0xa55a;global_result=(uint16_t)(saved+7u);return saved;}
uint16_t twice(volatile uint16_t *p){return (uint16_t)(*p+*p);}
void volatile_output(volatile uint16_t *p,uint16_t a,uint16_t b){*p=(uint16_t)(a^b);}
void numeric_output(uint16_t a,uint16_t b){*(uint16_t*)0x9000=(uint16_t)(a+b);}
int16_t signed_add(int16_t a,int16_t b){return (int16_t)(a+b);}
int16_t signed_sub(int16_t a,int16_t b){return (int16_t)(a-b);}
uint16_t prefix(uint16_t *p){return ++*p;}
uint16_t postfix(uint16_t *p){return (*p)++;}
uint32_t adjacent(uint16_t a,uint16_t b){uint16_t lo=(uint16_t)(a+b);uint16_t hi=(uint16_t)(a-b);return ((uint32_t)hi<<16)|lo;}
"#;
fn external_trace(n: &Native) -> Vec<MemoryAccess> {
    n.cpu
        .memory_accesses()
        .iter()
        .filter(|access| {
            let address = match access {
                MemoryAccess::Read { address, .. } | MemoryAccess::Write { address, .. } => {
                    *address
                }
            };
            (BASE..BASE + EXTENT).contains(&usize::from(address))
        })
        .cloned()
        .collect()
}
#[test]
fn snapshots_volatile_accesses_updates_and_adjacent_carry_chains_survive() {
    let mut calls = 0;
    for optimized in [false, true] {
        let mut n = Native::new(EFFECT_SOURCE, &[], optimized, "");
        let global = usize::from(n.symbols["global_result"]);
        for input in 0..65536u32 {
            n.cpu.memory[BASE..BASE + 2].copy_from_slice(&(input as u16).to_le_bytes());
            assert_eq!(
                n.call("snapshot", "snapshot", &[BASE as u32, BASE as u32]),
                input
            );
            assert_eq!(read(&n, global, 2), (input + 7) & 65535);
            assert_eq!(read(&n, BASE, 2), 0xa55a);
            assert_eq!(
                n.call("adjacent", "adjacent", &[input, input ^ 0xa55a]),
                (input.wrapping_sub(input ^ 0xa55a) & 65535) << 16
                    | ((input + (input ^ 0xa55a)) & 65535)
            );
            let signed = (input as i16 as i32) / 2;
            let other = -(input as i16 as i32) / 3;
            assert_eq!(
                n.call("signed_add", "signed_add", &[signed as u32, other as u32]),
                (signed + other) as u16 as u32
            );
            assert_eq!(
                n.call("signed_sub", "signed_sub", &[signed as u32, other as u32]),
                (signed - other) as u16 as u32
            );
            for (name, old) in [("prefix", false), ("postfix", true)] {
                n.cpu.memory[BASE..BASE + 2].copy_from_slice(&(input as u16).to_le_bytes());
                assert_eq!(
                    n.call(name, name, &[BASE as u32]),
                    if old { input } else { (input + 1) & 65535 }
                );
                assert_eq!(read(&n, BASE, 2), (input + 1) & 65535);
            }
            calls += 6;
        }
        n.cpu.trace_user_memory(true);
        for input in 0..256u32 {
            let value = (input << 8) | (input ^ 0x5a);
            n.cpu.memory[BASE..BASE + 2].copy_from_slice(&(value as u16).to_le_bytes());
            assert_eq!(
                n.call("twice", "twice", &[BASE as u32]),
                (value * 2) & 65535
            );
            let expected: Vec<_> = (0..2)
                .flat_map(|_| {
                    [
                        MemoryAccess::Read {
                            address: BASE as u16,
                            value: value as u8,
                        },
                        MemoryAccess::Read {
                            address: BASE as u16 + 1,
                            value: (value >> 8) as u8,
                        },
                    ]
                })
                .collect();
            assert_eq!(external_trace(&n), expected);
            for (name, value) in [
                ("volatile_output", value ^ 0xa55a),
                ("numeric_output", (value + 0xa55a) & 65535),
            ] {
                let args = if name == "volatile_output" {
                    vec![BASE as u32, (input << 8) | (input ^ 0x5a), 0xa55a]
                } else {
                    vec![(input << 8) | (input ^ 0x5a), 0xa55a]
                };
                n.call(name, name, &args);
                assert_eq!(
                    external_trace(&n),
                    [
                        MemoryAccess::Write {
                            address: BASE as u16,
                            value: value as u8
                        },
                        MemoryAccess::Write {
                            address: BASE as u16 + 1,
                            value: (value >> 8) as u8
                        }
                    ]
                );
            }
            calls += 3;
        }
    }
    println!("{calls} snapshot, volatile, signed, unit-update and carry-chain cases");
}

#[test]
fn mutable_results_and_operand_snapshots_are_not_confused() {
    let mut calls = 0;
    for width in [1, 2, 4] {
        for optimized in [false, true] {
            for variant in 0..4 {
                let t = ty(width);
                let mut f = Function {
                    name: "mutable".into(),
                    params: vec![0, 1],
                    return_type: Some(t),
                    locals: vec![local("a", width), local("b", width)],
                    values: vec![ValueType::WORD, ValueType::WORD, t, t, t, t, t],
                    instructions: vec![
                        Inst::Address {
                            dst: 0,
                            address: Address::Local(0),
                        },
                        Inst::Address {
                            dst: 1,
                            address: Address::Local(1),
                        },
                        Inst::Load {
                            dst: 2,
                            address: 0,
                            volatile: false,
                        },
                        Inst::Load {
                            dst: 3,
                            address: 1,
                            volatile: false,
                        },
                    ],
                };
                match variant {
                    0 => {
                        f.instructions.extend([
                            Inst::Binary {
                                dst: 2,
                                op: Binary::Add,
                                lhs: 2,
                                rhs: 3,
                            },
                            Inst::Return(Some(2)),
                        ]);
                    }
                    1 => {
                        f.instructions.extend([
                            Inst::Binary {
                                dst: 4,
                                op: Binary::Add,
                                lhs: 2,
                                rhs: 3,
                            },
                            Inst::Const { dst: 2, value: 7 },
                            Inst::Binary {
                                dst: 5,
                                op: Binary::Xor,
                                lhs: 4,
                                rhs: 2,
                            },
                            Inst::Return(Some(5)),
                        ]);
                    }
                    2 => {
                        f.instructions.extend([
                            Inst::Binary {
                                dst: 4,
                                op: Binary::Add,
                                lhs: 2,
                                rhs: 3,
                            },
                            Inst::Binary {
                                dst: 4,
                                op: Binary::Sub,
                                lhs: 3,
                                rhs: 2,
                            },
                            Inst::Return(Some(4)),
                        ]);
                    }
                    _ => {
                        f.instructions.extend([
                            Inst::Branch {
                                condition: 2,
                                yes: 0,
                                no: 1,
                            },
                            Inst::Label(0),
                            Inst::Binary {
                                dst: 4,
                                op: Binary::Add,
                                lhs: 2,
                                rhs: 3,
                            },
                            Inst::Jump(2),
                            Inst::Label(1),
                            Inst::Binary {
                                dst: 4,
                                op: Binary::Sub,
                                lhs: 2,
                                rhs: 3,
                            },
                            Inst::Label(2),
                            Inst::Return(Some(4)),
                        ]);
                    }
                }
                let mut n = native_program(
                    Program {
                        objects: vec![],
                        functions: vec![f],
                        roots: vec!["mutable".into()],
                    },
                    optimized,
                );
                for seed in 0..=if width == 1 { 255u32 } else { 65535 } {
                    let left = mask(seed.wrapping_mul(0x10001), width);
                    let right = mask(seed.rotate_left(7) ^ 0xa55a_81ff, width);
                    let expected = mask(
                        match variant {
                            0 => left.wrapping_add(right),
                            1 => left.wrapping_add(right) ^ 7,
                            2 => right.wrapping_sub(left),
                            _ => {
                                if left == 0 {
                                    left.wrapping_sub(right)
                                } else {
                                    left.wrapping_add(right)
                                }
                            }
                        },
                        width,
                    );
                    assert_eq!(
                        n.call("mutable", "mutable", &[left, right]),
                        expected,
                        "width{width} variant{variant} seed{seed} opt{optimized}"
                    );
                    calls += 1;
                }
            }
        }
    }
    println!("{calls} mutable-result, saved-input and branch-join cases");
}

#[test]
fn constant_multiply_returns_capture_inputs_overlapping_the_abi_result() {
    let mut calls = 0;
    for optimized in [false, true] {
        for coefficient in [3, 5] {
            for offset in [0, 1, 2] {
                let f = Function {
                    name: "product".into(),
                    params: vec![],
                    return_type: Some(ValueType::WORD),
                    locals: vec![],
                    values: vec![ValueType::WORD; 4],
                    instructions: vec![
                        Inst::Const {
                            dst: 0,
                            value: 0x200 + offset,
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
                            dst: 3,
                            op: Binary::Mul,
                            lhs: 1,
                            rhs: 2,
                        },
                        Inst::Return(Some(3)),
                    ],
                };
                let mut n = native_program(
                    Program {
                        objects: vec![],
                        functions: vec![f],
                        roots: vec!["product".into()],
                    },
                    optimized,
                );
                let result = usize::from(n.symbols["product__result"]);
                assert_eq!(result, 0x200);
                for value in 0..65536u32 {
                    let at = result + offset as usize;
                    n.cpu.memory[at..at + 2].copy_from_slice(&(value as u16).to_le_bytes());
                    assert_eq!(
                        n.call("product", "product", &[]),
                        (value * coefficient) & 65535
                    );
                    calls += 1;
                }
            }
        }
    }
    println!("{calls} constant-multiply return cases with physical ABI overlap");
}

#[test]
fn clang_and_gcc_match_the_independent_arithmetic_stream() {
    let d = directory("host");
    let input = d.join("source.c");
    let mut text = source();
    text.push_str("#include <stdio.h>\nstatic void emit(uint32_t value,unsigned bytes){while(bytes--){putchar((int)(value&255u));value>>=8;}}\nint main(void){uint32_t seed,left,right;\n");
    let mut expected = Vec::new();
    for width in [1, 2, 4] {
        for (name, _, op) in OPERATIONS {
            let pair = match width {
                1 => "left=seed&255u;right=seed>>8;",
                2 => "left=seed;right=((seed<<5)|(seed>>27))^0xa55au;",
                _ => "left=seed*0x10001u;right=((seed<<17)|(seed>>15))^0x81ff7f00u;",
            };
            text.push_str(&format!("for(seed=0;seed<65536u;++seed){{{pair}emit(r{width}_{name}(left,right),{width});s{width}_{name}(left,right);emit(g{width},{width});}}\n"));
            for seed in 0..65536u32 {
                let (left, right) = match width {
                    1 => (seed & 255, seed >> 8),
                    2 => (seed, seed.rotate_left(5) ^ 0xa55a),
                    _ => (
                        seed.wrapping_mul(0x10001),
                        seed.rotate_left(17) ^ 0x81ff7f00,
                    ),
                };
                let value = wanted(left, mask(right, width), op, width);
                for _ in 0..2 {
                    expected.extend_from_slice(&value.to_le_bytes()[..usize::from(width)]);
                }
            }
        }
    }
    text.push_str("return 0;}\n");
    fs::write(&input, text).unwrap();
    for (index, cc) in compilers().iter().enumerate() {
        for opt in ["-O0", "-O2"] {
            let out = d.join(format!("host-{index}{opt}"));
            execute(
                Command::new(cc)
                    .args(["-std=c99", opt, "-Wall", "-Wextra", "-Werror"])
                    .arg(&input)
                    .arg("-o")
                    .arg(&out),
            );
            assert_eq!(execute(&mut Command::new(out)), expected);
        }
    }
    println!(
        "Clang/GCC O0/O2 each match {} independently computed bytes",
        expected.len()
    );
}

#[test]
fn same_abi_handwritten_kernels_measure_final_placement() {
    let mut report = String::from("kernel,variant,bytes,min_cycles,max_cycles\n");
    for (name, width, op, bytes, cycles, store) in [
        ("r2_add", 2, Binary::Add, 20, 32, false),
        ("r2_xor", 2, Binary::Xor, 19, 30, false),
        ("s2_add", 2, Binary::Add, 20, 32, true),
        ("r4_sub", 4, Binary::Sub, 38, 56, false),
    ] {
        let roots = [name.into()];
        let mut n = Native::new(
            &source(),
            &roots,
            true,
            include_str!("fixtures/result_placement_handwritten_6502.s"),
        );
        assert_eq!(
            usize::from(n.symbols["hand_end"] - n.symbols["hand"]),
            bytes
        );
        // These complete scalar kernels need no temporary result copy.
        assert_eq!(n.code, bytes, "generated size for {name}");
        for target in [name, "hand"] {
            let mut low = u64::MAX;
            let mut high = 0;
            for seed in 0..65536u32 {
                let left = mask(seed.wrapping_mul(0x10001), width);
                let right = mask(seed.rotate_left(9) ^ 0xa55a81ff, width);
                let returned = n.call(target, name, &[left, right]);
                let got = if store {
                    read(&n, usize::from(n.symbols["g2"]), 2)
                } else {
                    returned
                };
                assert_eq!(got, wanted(left, right, op, width));
                let elapsed = n.cpu.last_cycles();
                assert_eq!(elapsed, cycles);
                low = low.min(elapsed);
                high = high.max(elapsed);
            }
            report.push_str(&format!("{name},{target},{bytes},{low},{high}\n"));
        }
        if let Some(path) = std::env::var_os("EIGHTBIT_RESULT_PLACEMENT_BASELINE_COMPILER") {
            let file = n.directory.join("baseline.c");
            let asm = n.directory.join("baseline.s");
            fs::write(&file, source()).unwrap();
            execute(
                Command::new(path)
                    .args(["--whole-program", "--entry", name])
                    .arg(&file)
                    .arg(&asm),
            );
            let p = c99::compile(&source(), &[], &roots, true).unwrap();
            let mut baseline = Native::assembly(p, fs::read_to_string(asm).unwrap(), "");
            let mut low = u64::MAX;
            let mut high = 0;
            for seed in 0..65536u32 {
                let left = mask(seed.wrapping_mul(0x10001), width);
                let right = mask(seed.rotate_left(9) ^ 0xa55a81ff, width);
                let returned = baseline.call(name, name, &[left, right]);
                let got = if store {
                    read(&baseline, usize::from(baseline.symbols["g2"]), 2)
                } else {
                    returned
                };
                assert_eq!(got, wanted(left, right, op, width));
                let elapsed = baseline.cpu.last_cycles();
                low = low.min(elapsed);
                high = high.max(elapsed);
            }
            report.push_str(&format!("{name},baseline,{},{low},{high}\n", baseline.code));
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/result-placement-costs.csv");
    fs::write(&path, &report).unwrap();
    println!("{report}Costs: {}", path.display());
}
