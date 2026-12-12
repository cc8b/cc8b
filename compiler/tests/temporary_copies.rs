//! Private temporary cleanup: independent host/numeric results, guarded native
//! execution, volatile traces and handwritten kernels with the same static ABI.
mod support;
use eightbit_c::c99::{self, ir::Program};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
const BASE: usize = 0x8000;
const EXTENT: usize = 640;
const MEASURE: &str = r#"
#include <stdint.h>
uint32_t pack_three(uint8_t a,uint8_t b,uint8_t c){return (uint32_t)a|((uint32_t)b<<8)|((uint32_t)c<<16);}
void boolean_store(uint8_t x,uint8_t *p){*p=(uint8_t)(x==0u);}
"#;
const SOURCE: &str = r#"
#include <stdint.h>
static uint32_t assemble(uint8_t a,uint8_t b,uint8_t c){return (uint32_t)a|((uint32_t)b<<8)|((uint32_t)c<<16);}
static uint32_t read_four(const uint8_t *p){return assemble(p[0],p[1],p[2])|((uint32_t)p[3]<<24);}
static void alter(uint32_t *p,uint8_t n){if(n&1u)*p^=0x81234567ul;else *p+=0x01010101ul;}
static void mutate(uint8_t *p,uint8_t n){if(n&1u)p[0]^=n;else p[1]=(uint8_t)(p[1]+n);}
uint32_t temporary_probe(uint8_t op,uint8_t a,uint8_t b,uint8_t c,uint8_t *p,uint8_t *q){
 uint32_t value,saved;uint8_t x,y,z,i;volatile uint8_t *vp;volatile uint32_t held;
 switch(op){
 case 0:return assemble(a,b,c);
 case 1:saved=read_four(p);*q=c;return saved^read_four(p);
 case 2:vp=p;x=vp[0];y=vp[1];z=vp[2];vp[0]=(uint8_t)(x^a);return assemble(x,y,z);
 case 3:x=(uint8_t)((a<=b)||(c==0u));*q=x;if(x==0u)return 0x80fffffful;return (uint32_t)(a==0u);
 case 4:value=assemble(a,b,c);saved=value;alter(&value,a);return saved^value;
 case 5:saved=assemble(a,b,c);mutate(p,c);return saved^assemble(p[0],p[1],p[2]);
 case 6:if(a&1u)value=assemble(a,b,c);else value=assemble(c,a,b);for(i=0u;i<(b&7u);++i){value=(value<<1)|(value>>31);p[i]^=(uint8_t)value;}return value;
 case 7:held=assemble(a,b,c);value=held;held=value+(uint32_t)c;return held;
 case 8:vp=p;x=vp[0];*q=c;y=vp[0];vp[1]=(uint8_t)(x+y);return (uint32_t)x|((uint32_t)y<<8);
 case 9:value=assemble(a,b,c);if(a&1u)alter(&value,b);else mutate(p,c);return value^read_four(p);
 }
 return 0u;
}
"#;
fn directory(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "temporary-copies-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&path).unwrap();
    path
}
fn execute(command: &mut Command) -> Vec<u8> {
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "{command:?}: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}
fn field(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|n| n.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
fn compilers() -> [String; 2] {
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14"]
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
        .expect("GNU GCC required alongside Clang");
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
    fn new(source: &str, optimized: bool, extra: &str) -> Self {
        let program = c99::compile(source, &[], &[], optimized).unwrap();
        let assembly = c99::backend::emit(&program).unwrap();
        Self::assembly(program, assembly, source, extra)
    }
    fn assembly(program: Program, mut assembly: String, source: &str, extra: &str) -> Self {
        let directory = directory("native");
        if let Some(f) = program
            .functions
            .iter()
            .find(|f| f.name == "temporary_probe")
        {
            let local = f.locals.iter().position(|l| l.name == "held").unwrap();
            assert!(f.locals[local].volatile);
            assert_eq!(f.locals[local].size, 4);
            assembly.push_str(&format!(
                "\n.export test_held\ntest_held = temporary_probe__local{local}\n"
            ));
        }
        if program
            .functions
            .iter()
            .any(|f| f.name == "addressed_value")
        {
            assembly
                .push_str("\n.export test_addressed\ntest_addressed = addressed_value__value0\n");
        }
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
        let origin = field(&manifest, "rom_origin");
        let code = field(&manifest, "code_bytes");
        let symbols = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let p: Vec<_> = line.split_whitespace().collect();
                (p.len() == 3 && p[0] == "al").then(|| {
                    (
                        p[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(p[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let image = fs::read(&binary).unwrap();
        assert!(origin + image.len() < BASE);
        let mut cpu = Cpu::new(&image, origin as u16);
        cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        cpu.memory[0x200..origin].fill(0);
        let data = fs::read(binary.with_extension("data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        cpu.allow_user_memory(BASE as u16, EXTENT).unwrap();
        fs::write(directory.join("source.c"), source).unwrap();
        Self {
            cpu,
            symbols,
            abi,
            directory,
            code,
        }
    }
    fn call_as(&mut self, entry: &str, name: &str, args: &[u32]) -> u32 {
        let abi = &self.abi[name];
        assert_eq!(args.len(), abi.args.len());
        for (i, (&value, &size)) in args.iter().zip(&abi.args).enumerate() {
            let at = usize::from(self.symbols[&format!("{name}__arg{i}")]);
            self.cpu.memory[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.symbols[entry], &[])
            .unwrap_or_else(|e| panic!("{entry}: {e}; {}", self.directory.display()));
        if abi.result == 0 {
            return 0;
        }
        let at = usize::from(self.symbols[&format!("{name}__result")]);
        let mut result = [0; 4];
        result[..abi.result].copy_from_slice(&self.cpu.memory[at..at + abi.result]);
        u32::from_le_bytes(result)
    }
    fn call(&mut self, name: &str, args: &[u32]) -> u32 {
        self.call_as(name, name, args)
    }
}
#[derive(Clone, Copy, Debug)]
struct Case {
    op: u8,
    a: u8,
    b: u8,
    c: u8,
    p: usize,
    q: usize,
}
fn cases() -> Vec<Case> {
    let mut out = Vec::new();
    for op in 0..10 {
        for a in 0..=255 {
            for b in [0, 1, 127, 255] {
                for (p, q) in [(0, 0), (0, 1), (254, 255), (255, 254), (256, 256)] {
                    out.push(Case {
                        op,
                        a,
                        b,
                        c: a.wrapping_mul(37) ^ b,
                        p,
                        q,
                    });
                }
            }
        }
    }
    out
}
fn initial(seed: u8) -> Vec<u8> {
    (0..EXTENT)
        .map(|i| (i as u8).wrapping_mul(17).wrapping_add(seed))
        .collect()
}
fn packed(a: u8, b: u8, c: u8) -> u32 {
    u32::from(a) | (u32::from(b) << 8) | (u32::from(c) << 16)
}
fn read_four(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}
fn expected(case: Case) -> (Vec<u8>, u32, Vec<MemoryAccess>) {
    let Case { op, a, b, c, p, q } = case;
    let mut data = initial(a);
    let mut trace = Vec::new();
    let read = |at: usize, value: u8| MemoryAccess::Read {
        address: (BASE + at) as u16,
        value,
    };
    let write = |at: usize, value: u8| MemoryAccess::Write {
        address: (BASE + at) as u16,
        value,
    };
    let alter = |v: u32, n: u8| {
        if n & 1 != 0 {
            v ^ 0x81234567
        } else {
            v.wrapping_add(0x01010101)
        }
    };
    let result = match op {
        0 => packed(a, b, c),
        1 => {
            let saved = read_four(&data, p);
            data[q] = c;
            saved ^ read_four(&data, p)
        }
        2 => {
            let (x, y, z) = (data[p], data[p + 1], data[p + 2]);
            trace.extend([read(p, x), read(p + 1, y), read(p + 2, z)]);
            data[p] = x ^ a;
            trace.push(write(p, data[p]));
            packed(x, y, z)
        }
        3 => {
            data[q] = u8::from(a <= b || c == 0);
            if data[q] == 0 {
                0x80ffffff
            } else {
                u32::from(a == 0)
            }
        }
        4 => {
            let v = packed(a, b, c);
            v ^ alter(v, a)
        }
        5 => {
            if c & 1 != 0 {
                data[p] ^= c
            } else {
                data[p + 1] = data[p + 1].wrapping_add(c)
            };
            packed(a, b, c) ^ packed(data[p], data[p + 1], data[p + 2])
        }
        6 => {
            let mut v = if a & 1 != 0 {
                packed(a, b, c)
            } else {
                packed(c, a, b)
            };
            for i in 0..usize::from(b & 7) {
                v = v.rotate_left(1);
                data[p + i] ^= v as u8;
            }
            v
        }
        7 => packed(a, b, c).wrapping_add(u32::from(c)),
        8 => {
            let x = data[p];
            trace.push(read(p, x));
            data[q] = c;
            trace.push(write(q, c));
            let y = data[p];
            trace.push(read(p, y));
            data[p + 1] = x.wrapping_add(y);
            trace.push(write(p + 1, data[p + 1]));
            u32::from(x) | (u32::from(y) << 8)
        }
        9 => {
            let mut v = packed(a, b, c);
            if a & 1 != 0 {
                v = alter(v, b)
            } else if c & 1 != 0 {
                data[p] ^= c
            } else {
                data[p + 1] = data[p + 1].wrapping_add(c)
            };
            v ^ read_four(&data, p)
        }
        _ => unreachable!(),
    };
    (data, result, trace)
}
#[test]
fn native_temporaries_preserve_snapshots_aliases_flags_calls_and_volatile_order() {
    let cases = cases();
    for optimized in [false, true] {
        let mut native = Native::new(SOURCE, optimized, "");
        for &case in &cases {
            let (data, result, trace) = expected(case);
            native.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&initial(case.a));
            native.cpu.trace_user_memory(matches!(case.op, 2 | 7 | 8));
            assert_eq!(
                native.call(
                    "temporary_probe",
                    &[
                        u32::from(case.op),
                        u32::from(case.a),
                        u32::from(case.b),
                        u32::from(case.c),
                        (BASE + case.p) as u32,
                        (BASE + case.q) as u32
                    ]
                ),
                result,
                "{case:?}, optimized={optimized}"
            );
            assert_eq!(
                &native.cpu.memory[BASE..BASE + EXTENT],
                data,
                "{case:?}, optimized={optimized}"
            );
            if matches!(case.op, 2 | 8) {
                let observed: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .filter(|a| match a {
                        MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. } => {
                            (BASE..BASE + EXTENT).contains(&usize::from(*address))
                        }
                    })
                    .cloned()
                    .collect();
                assert_eq!(observed, trace, "{case:?}, optimized={optimized}");
            }
            if case.op == 7 {
                let at = native.symbols["test_held"];
                let observed: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .filter(|a| match a {
                        MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. } => {
                            (*address >= at) && (*address < at + 4)
                        }
                    })
                    .cloned()
                    .collect();
                let before = packed(case.a, case.b, case.c);
                let after = before.wrapping_add(u32::from(case.c));
                let mut wanted = Vec::new();
                for (write, value) in [
                    (true, before),
                    (false, before),
                    (true, after),
                    (false, after),
                ] {
                    for (i, value) in value.to_le_bytes().into_iter().enumerate() {
                        wanted.push(if write {
                            MemoryAccess::Write {
                                address: at + i as u16,
                                value,
                            }
                        } else {
                            MemoryAccess::Read {
                                address: at + i as u16,
                                value,
                            }
                        })
                    }
                }
                assert_eq!(observed, wanted, "{case:?}, optimized={optimized}");
            }
        }
        eprintln!(
            "temporary native optimized={optimized}: {} cases, CODE {}, {}",
            cases.len(),
            native.code,
            native.directory.display()
        );
    }
}
#[test]
fn clang_and_gcc_match_independent_numeric_and_byte_state_stream() {
    let cases = cases();
    let dir = directory("host");
    let mut expected_stream = Vec::new();
    let mut inputs = Vec::new();
    for &case in &cases {
        let (data, value, _) = expected(case);
        expected_stream.extend(value.to_le_bytes());
        expected_stream.extend(data);
        inputs.extend([case.op, case.a, case.b, case.c]);
        inputs.extend((case.p as u16).to_le_bytes());
        inputs.extend((case.q as u16).to_le_bytes());
    }
    let source = format!(
        "{SOURCE}{}",
        r#"
#include <stdio.h>
#include <stdlib.h>
int main(void) {
 uint8_t *data=malloc(640u), row[8]; uint32_t result; unsigned i,p,q;
 if(data==NULL)return 2;
 while(fread(row,1u,8u,stdin)==8u) {
  for(i=0u;i<640u;++i)data[i]=(uint8_t)(i*17u+row[1]);
  p=(unsigned)row[4]|((unsigned)row[5]<<8);q=(unsigned)row[6]|((unsigned)row[7]<<8);
  result=temporary_probe(row[0],row[1],row[2],row[3],data+p,data+q);
  for(i=0u;i<4u;++i)putchar((int)((result>>(8u*i))&255u));
  fwrite(data,1u,640u,stdout);
 }
 free(data);return 0;
}

"#
    );
    let path = dir.join("host.c");
    let input = dir.join("cases.bin");
    fs::write(&path, source).unwrap();
    fs::write(&input, inputs).unwrap();
    for cc in compilers() {
        let binary = dir.join(cc.replace('/', "_"));
        execute(
            Command::new(&cc)
                .args([
                    "-std=c99",
                    "-O2",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-pedantic",
                ])
                .arg(&path)
                .arg("-o")
                .arg(&binary),
        );
        let observed = execute(Command::new(&binary).stdin(fs::File::open(&input).unwrap()));
        assert_eq!(observed, expected_stream, "{cc}");
    }
}
#[test]
fn address_taken_value_preserves_unused_volatile_reads_and_partial_alias_writes() {
    use c99::ir::{Address, Binary, Function, Inst, Local, ValueType};
    let byte = ValueType::BYTE;
    let word = ValueType::WORD;
    let wide = ValueType {
        size: 4,
        signed: false,
    };
    let original = Program {
        objects: vec![],
        roots: vec!["addressed_value".into()],
        functions: vec![Function {
            name: "addressed_value".into(),
            params: vec![0, 1],
            return_type: Some(byte),
            locals: vec![
                Local {
                    name: "input".into(),
                    size: 4,
                    alignment: 1,
                    volatile: false,
                },
                Local {
                    name: "replacement".into(),
                    size: 1,
                    alignment: 1,
                    volatile: false,
                },
            ],
            values: vec![wide, word, word, byte, word, word, word, wide, byte],
            instructions: vec![
                Inst::Address {
                    dst: 1,
                    address: Address::Local(0),
                },
                Inst::Load {
                    dst: 0,
                    address: 1,
                    volatile: false,
                },
                Inst::Address {
                    dst: 2,
                    address: Address::Value(0),
                },
                Inst::Address {
                    dst: 4,
                    address: Address::Local(1),
                },
                Inst::Load {
                    dst: 3,
                    address: 4,
                    volatile: false,
                },
                Inst::Const { dst: 5, value: 1 },
                Inst::Binary {
                    dst: 6,
                    op: Binary::Add,
                    lhs: 2,
                    rhs: 5,
                },
                Inst::Store {
                    address: 6,
                    src: 3,
                    volatile: true,
                },
                // The result is deliberately unused. Every volatile source
                // byte must still be read, although later LDAs replace A/N/Z.
                Inst::Load {
                    dst: 7,
                    address: 2,
                    volatile: true,
                },
                Inst::Const { dst: 8, value: 123 },
                Inst::Return(Some(8)),
            ],
        }],
    };
    for optimized in [false, true] {
        let mut program = original.clone();
        if optimized {
            c99::opt::optimize(&mut program).unwrap();
        }
        let assembly = c99::backend::emit(&program).unwrap();
        let mut native = Native::assembly(program, assembly, "direct addressed-value IR", "");
        let at = native.symbols["test_addressed"];
        for low in 0..=65535u32 {
            let input = low | ((low ^ 0xa55a) << 16);
            let replacement = (low.wrapping_mul(37) >> 8) as u8;
            native.cpu.trace_user_memory(true);
            assert_eq!(
                native.call("addressed_value", &[input, u32::from(replacement)]),
                123
            );
            let mut final_bytes = input.to_le_bytes();
            final_bytes[1] = replacement;
            assert_eq!(
                &native.cpu.memory[usize::from(at)..usize::from(at) + 4],
                final_bytes
            );
            let observed: Vec<_> = native
                .cpu
                .memory_accesses()
                .iter()
                .filter(|access| {
                    let address = match access {
                        MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. } => *address,
                    };
                    (at..at + 4).contains(&address)
                })
                .cloned()
                .collect();
            let mut expected = Vec::new();
            for (i, value) in input.to_le_bytes().into_iter().enumerate() {
                expected.push(MemoryAccess::Write {
                    address: at + i as u16,
                    value,
                });
            }
            expected.push(MemoryAccess::Write {
                address: at + 1,
                value: replacement,
            });
            for (i, value) in final_bytes.into_iter().enumerate() {
                expected.push(MemoryAccess::Read {
                    address: at + i as u16,
                    value,
                });
            }
            assert_eq!(
                observed, expected,
                "optimized={optimized}, input={input:#x}"
            );
        }
    }
}
#[test]
fn handwritten_kernels_share_abi_and_measure_baseline_and_current_costs() {
    let extra = include_str!("fixtures/temporary_copies_handwritten_6502.s");
    let mut native = Native::new(MEASURE, true, extra);
    let dir = native.directory.clone();
    let mut costs = String::from("variant,kernel,bytes,min_cycles,max_cycles\n");
    for (name, hand, end) in [
        ("pack_three", "hand_pack_three", "hand_pack_three_end"),
        (
            "boolean_store",
            "hand_boolean_store",
            "hand_boolean_store_end",
        ),
    ] {
        let size = usize::from(native.symbols[end] - native.symbols[hand]);
        let mut min = u64::MAX;
        let mut max = 0;
        for a in 0..=255u32 {
            let args = if name == "pack_three" {
                vec![a, 255 - a, a ^ 0xa5]
            } else {
                vec![a, BASE as u32]
            };
            let expected = if name == "pack_three" {
                packed(a as u8, (255 - a) as u8, (a ^ 0xa5) as u8)
            } else {
                0
            };
            assert_eq!(native.call_as(hand, name, &args), expected);
            if name == "boolean_store" {
                assert_eq!(native.cpu.memory[BASE], u8::from(a == 0));
            }
            min = min.min(native.cpu.last_cycles());
            max = max.max(native.cpu.last_cycles());
        }
        costs.push_str(&format!("hand,{name},{size},{min},{max}\n"));
    }
    let mut variants = vec![("current", native)];
    if let Ok(compiler) = std::env::var("CC8B_TEMPORARY_BASELINE") {
        let base = directory("baseline");
        let source = base.join("source.c");
        let asm = base.join("baseline.asm");
        fs::write(&source, MEASURE).unwrap();
        execute(
            Command::new(compiler)
                .args(["--whole-program", "--keep-all-functions"])
                .arg(&source)
                .arg(&asm),
        );
        let program = c99::compile(MEASURE, &[], &[], true).unwrap();
        variants.push((
            "baseline",
            Native::assembly(program, fs::read_to_string(asm).unwrap(), MEASURE, ""),
        ));
    }
    for (label, mut native) in variants {
        for (name, end) in [
            ("pack_three", "boolean_store"),
            ("boolean_store", "generated_end"),
        ] {
            let size = usize::from(native.symbols[end] - native.symbols[name]);
            let mut min = u64::MAX;
            let mut max = 0;
            for a in 0..=255u32 {
                for b in 0..=255u32 {
                    let c = (a.wrapping_mul(37) ^ b) & 255;
                    let args = if name == "pack_three" {
                        vec![a, b, c]
                    } else {
                        vec![a, BASE as u32]
                    };
                    let expected = if name == "pack_three" {
                        packed(a as u8, b as u8, c as u8)
                    } else {
                        0
                    };
                    assert_eq!(native.call(name, &args), expected, "{label} {name} {a}/{b}");
                    if name == "boolean_store" {
                        assert_eq!(native.cpu.memory[BASE], u8::from(a == 0));
                    }
                    min = min.min(native.cpu.last_cycles());
                    max = max.max(native.cpu.last_cycles());
                }
            }
            costs.push_str(&format!("{label},{name},{size},{min},{max}\n"));
        }
    }
    fs::write(dir.join("costs.csv"), &costs).unwrap();
    eprintln!("{costs}Costs: {}", dir.join("costs.csv").display());
}
