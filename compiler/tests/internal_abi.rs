//! Private A/AX return values retain public memory ABI, snapshots and effects.
mod support;
use eightbit_c::c99::{self, ir::*};
use std::collections::HashMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);

const SOURCE: &str = r#"
#include <stdint.h>
volatile uint8_t port[4];
typedef struct { uint8_t lo,hi; } Pair;
typedef struct { uint8_t a,b,c; } Triple;
static uint8_t branch_byte(uint8_t a,uint8_t b) {
    if((a&1u)!=0u)return (uint8_t)(a+b);
    return (uint8_t)(a-b);
}
static uint16_t nested_word(uint16_t a,uint16_t b) {
    uint8_t x=branch_byte((uint8_t)a,(uint8_t)b);
    if((a&0x8000u)!=0u)return (uint16_t)(a^b^x);
    return (uint16_t)(a+b+x);
}
static Pair pair_result(uint16_t a,uint16_t b) {
    Pair p;p.lo=(uint8_t)a;
    if((b&1u)!=0u)p.hi=(uint8_t)(a>>8);else p.hi=(uint8_t)b;
    return p;
}
static uint16_t volatile_result(uint16_t a) {
    uint8_t x=port[0],y=port[1];port[2]=(uint8_t)(x^y);
    if((a&1u)!=0u)return (uint16_t)((uint16_t)x|((uint16_t)y<<8));
    return (uint16_t)((uint16_t)y|((uint16_t)x<<8));
}
static int16_t signed_result(uint16_t a) {
    int16_t value=(int16_t)(a&0x7fffu);
    if((a&0x8000u)!=0u)return (int16_t)(value-16384);
    return (int16_t)(16383-value);
}
uint8_t external_byte(uint8_t a) {
    if((a&1u)!=0u)return (uint8_t)(a^0x5au);
    return (uint8_t)(a+3u);
}
uint16_t external_word(uint16_t a) {
    if((a&1u)!=0u)return (uint16_t)(a^0x3c5au);
    return (uint16_t)(a+257u);
}
static Triple triple_result(uint16_t a,uint16_t b) {
    Triple t;t.a=(uint8_t)a;t.b=(uint8_t)(a>>8);
    if((a&1u)!=0u)t.c=(uint8_t)b;else t.c=(uint8_t)(b>>8);
    return t;
}
static uint32_t long_result(uint16_t a,uint16_t b) {
    if((a&1u)!=0u)return ((uint32_t)a<<16)|b;
    return ((uint32_t)b<<16)|a;
}
static uint8_t discarded_result(uint8_t a,uint8_t b) {
    port[3]=(uint8_t)(port[3]+1u);
    if((a&1u)!=0u)return (uint8_t)(a+b);
    return (uint8_t)(a-b);
}
static uint16_t volatile_parameter(volatile uint16_t value) {
    if((value&1u)!=0u)return value;
    return (uint16_t)(value^0x100u);
}
static uint16_t multiply_three(uint16_t a) {
    if((a&1u)!=0u)return (uint16_t)(a*3u);
    return (uint16_t)((a*3u)^0x1234u);
}
static uint16_t multiply_five(uint16_t a) {
    if((a&2u)!=0u)return (uint16_t)(a*5u);
    return (uint16_t)((a*5u)^0x4321u);
}
static uint16_t record_argument(uint8_t tag,Pair p) {
    if((tag&1u)!=0u)return (uint16_t)((uint16_t)p.lo|((uint16_t)p.hi<<8));
    return (uint16_t)((uint16_t)p.hi|((uint16_t)p.lo<<8));
}
static void void_argument(uint8_t tag,uint16_t value) {
    if((tag&1u)!=0u){port[2]=(uint8_t)value;port[3]=(uint8_t)(value>>8);}
    else{port[0]=(uint8_t)value;port[1]=(uint8_t)(value>>8);}
}
uint32_t probe(uint8_t op,uint16_t a,uint16_t b) {
    Pair p;Triple t;uint16_t saved,first;
    switch(op) {
    case 0:return branch_byte((uint8_t)a,(uint8_t)b);
    case 1:return nested_word(a,b);
    case 2:p=pair_result(a,b);return (uint16_t)((uint16_t)p.lo|((uint16_t)p.hi<<8));
    case 3:return volatile_result(a);
    case 4:return (uint16_t)signed_result(a);
    case 5:return (uint32_t)external_word(a)|((uint32_t)external_byte((uint8_t)b)<<16);
    case 6:a=nested_word(a,b);b=branch_byte((uint8_t)a,(uint8_t)b);return (uint32_t)a|((uint32_t)b<<16);
    case 7:t=triple_result(a,b);return (uint32_t)t.a|((uint32_t)t.b<<8)|((uint32_t)t.c<<16);
    case 8:return long_result(a,b);
    case 9:(void)discarded_result((uint8_t)a,(uint8_t)b);return port[3];
    case 10:return (uint16_t)(external_word(a)+external_word(b));
    case 11:return volatile_parameter(a);
    case 12:return (uint32_t)multiply_three(a)|((uint32_t)multiply_five(b)<<16);
    case 13:first=volatile_parameter(a);return (uint32_t)first|((uint32_t)volatile_parameter(b)<<16);
    case 14:saved=a;first=nested_word(a,b);a=nested_word(b,a);return (uint32_t)first|((uint32_t)(a^saved)<<16);
    case 15:p.lo=(uint8_t)a;p.hi=(uint8_t)(a>>8);first=record_argument((uint8_t)a,p);p.lo=(uint8_t)b;p.hi=(uint8_t)(b>>8);return (uint32_t)first|((uint32_t)record_argument((uint8_t)b,p)<<16);
    case 16:void_argument(0u,a);void_argument(1u,b);first=port[0];return (uint8_t)(first^port[3]);
    }
    return 0;
}
"#;

fn directory(tag: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "target/internal-abi-{}-{}-{tag}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&p).unwrap();
    p
}
fn execute(c: &mut Command) -> Vec<u8> {
    let o = c.output().unwrap();
    assert!(
        o.status.success(),
        "{c:?}: {}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    o.stdout
}
fn field(s: &str, n: &str) -> usize {
    s.lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix(&format!("\"{n}\": "))
                .map(|v| v.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    program: Program,
    directory: PathBuf,
    code: usize,
    assembly: String,
}
impl Native {
    fn source(source: &str, roots: &[String], optimized: bool, extra: &str) -> Self {
        Self::program(c99::compile(source, &[], roots, optimized).unwrap(), extra)
    }
    fn program(program: Program, extra: &str) -> Self {
        let asm = c99::backend::emit(&program).unwrap();
        Self::assembly(program, asm, extra)
    }
    fn assembly(program: Program, mut assembly: String, extra: &str) -> Self {
        let directory = directory("native");
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(extra);
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let symbols: HashMap<_, _> = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|l| {
                let p: Vec<_> = l.split_whitespace().collect();
                (p.len() == 3 && p[0] == "al").then(|| {
                    (
                        p[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(p[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let mut cpu = Cpu::new(&fs::read(&binary).unwrap(), origin as u16);
        // A flat image with its entire frame in zero page can have no BSS.
        if origin > 0x200 {
            cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        }
        cpu.memory[0x200..origin].fill(0);
        let initial = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + initial.len()].copy_from_slice(&initial);
        let code = usize::from(symbols["generated_end"]) - origin;
        Self {
            cpu,
            symbols,
            program,
            directory,
            code,
            assembly,
        }
    }
    fn call(&mut self, entry: &str, function: &str, args: &[u32]) -> u32 {
        let f = self
            .program
            .functions
            .iter()
            .find(|f| f.name == function)
            .unwrap();
        assert_eq!(f.params.len(), args.len());
        for (i, (&p, &v)) in f.params.iter().zip(args).enumerate() {
            let address = usize::from(self.symbols[&format!("{function}__arg{i}")]);
            let size = usize::from(f.locals[p].size);
            self.cpu.memory[address..address + size].copy_from_slice(&v.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.symbols[entry], &[])
            .unwrap_or_else(|e| panic!("{entry}: {e}; {}", self.directory.display()));
        let size = f.return_type.map_or(0, |t| usize::from(t.size));
        let address = usize::from(self.symbols[&format!("{function}__result")]);
        let mut r = [0; 4];
        r[..size].copy_from_slice(&self.cpu.memory[address..address + size]);
        u32::from_le_bytes(r)
    }
}
fn cases() -> Vec<(u8, u16, u16)> {
    let mut out = vec![];
    for op in 0..17 {
        for a in (0..=65535u16).step_by(257) {
            for b in [0u16, 1, 0x80ff, 0xffff] {
                out.push((op, a, b));
            }
        }
    }
    for a in 0..=65535u16 {
        out.push((4, a, 0));
    }
    for a in 0..=65535u16 {
        out.push((12, a, a.rotate_left(7)));
    }
    for a in 0..=255u16 {
        for b in 0..=255u16 {
            out.push((0, a, b));
        }
    }
    out
}
fn expected(op: u8, a: u16, b: u16) -> (u32, [u8; 4]) {
    fn byte(a: u8, b: u8) -> u8 {
        if a & 1 != 0 {
            a.wrapping_add(b)
        } else {
            a.wrapping_sub(b)
        }
    }
    fn word(a: u16, b: u16) -> u16 {
        let x = u16::from(byte(a as u8, b as u8));
        if a & 0x8000 != 0 {
            a ^ b ^ x
        } else {
            a.wrapping_add(b).wrapping_add(x)
        }
    }
    fn ext(a: u16) -> u16 {
        if a & 1 != 0 {
            a ^ 0x3c5a
        } else {
            a.wrapping_add(257)
        }
    }
    let mut port = [a as u8, (a >> 8) as u8, b as u8, (b >> 8) as u8];
    let result = match op {
        0 => u32::from(byte(a as u8, b as u8)),
        1 => u32::from(word(a, b)),
        2 => {
            u32::from(a & 255)
                | ((if b & 1 != 0 {
                    u32::from(a >> 8)
                } else {
                    u32::from(b & 255)
                }) << 8)
        }
        3 => {
            port[2] = port[0] ^ port[1];
            if a & 1 != 0 {
                u32::from(a)
            } else {
                u32::from(a.rotate_left(8))
            }
        }
        4 => {
            let v = i32::from(a & 0x7fff);
            u32::from(if a & 0x8000 != 0 {
                (v - 16384) as u16
            } else {
                (16383 - v) as u16
            })
        }
        5 => {
            u32::from(ext(a))
                | ((if b & 1 != 0 {
                    u32::from((b as u8) ^ 0x5a)
                } else {
                    u32::from((b as u8).wrapping_add(3))
                }) << 16)
        }
        6 => {
            let v = word(a, b);
            u32::from(v) | (u32::from(byte(v as u8, b as u8)) << 16)
        }
        7 => {
            u32::from(a)
                | ((if a & 1 != 0 {
                    u32::from(b & 255)
                } else {
                    u32::from(b >> 8)
                }) << 16)
        }
        8 => {
            if a & 1 != 0 {
                (u32::from(a) << 16) | u32::from(b)
            } else {
                (u32::from(b) << 16) | u32::from(a)
            }
        }
        9 => {
            port[3] = port[3].wrapping_add(1);
            u32::from(port[3])
        }
        10 => u32::from(ext(a).wrapping_add(ext(b))),
        11 => u32::from(if a & 1 != 0 { a } else { a ^ 0x100 }),
        12 => {
            u32::from(a.wrapping_mul(3) ^ if a & 1 != 0 { 0 } else { 0x1234 })
                | (u32::from(b.wrapping_mul(5) ^ if b & 2 != 0 { 0 } else { 0x4321 }) << 16)
        }
        13 => {
            u32::from(if a & 1 != 0 { a } else { a ^ 0x100 })
                | (u32::from(if b & 1 != 0 { b } else { b ^ 0x100 }) << 16)
        }
        14 => u32::from(word(a, b)) | (u32::from(word(b, a) ^ a) << 16),
        15 => {
            u32::from(if a & 1 != 0 { a } else { a.rotate_left(8) })
                | (u32::from(if b & 1 != 0 { b } else { b.rotate_left(8) }) << 16)
        }
        16 => u32::from(port[0] ^ port[3]),
        _ => unreachable!(),
    };
    (result, port)
}
#[test]
fn native_nested_returns_preserve_public_abi_aggregates_signed_values_and_volatile_order() {
    let roots = ["probe", "external_byte", "external_word"].map(str::to_owned);
    for optimized in [false, true] {
        let mut n = Native::source(SOURCE, &roots, optimized, "");
        let port = n.symbols["port"];
        for name in [
            "branch_byte",
            "nested_word",
            "long_result",
            "multiply_three",
            "multiply_five",
        ] {
            assert!(
                n.program.functions.iter().any(|f| f.name == name),
                "exercise retained callee {name}"
            );
        }
        for (op, a, b) in cases() {
            let initial = [a as u8, (a >> 8) as u8, b as u8, (b >> 8) as u8];
            n.cpu.memory[usize::from(port)..usize::from(port) + 4].copy_from_slice(&initial);
            n.cpu
                .trace_user_memory(matches!(op, 1 | 3 | 6 | 9 | 11 | 13 | 14 | 16));
            let value = n.call("probe", "probe", &[op.into(), a.into(), b.into()]);
            let (want, ports) = expected(op, a, b);
            assert_eq!(value, want, "op{op} a{a} b{b} optimized{optimized}");
            assert_eq!(
                &n.cpu.memory[usize::from(port)..usize::from(port) + 4],
                &ports
            );
            if matches!(op, 3 | 9 | 16) {
                let trace: Vec<_> = n
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|x| {
                        let a = match x {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => *address,
                        };
                        (port..port + 4).contains(&a)
                    })
                    .collect();
                let expected = if op == 3 {
                    vec![
                        MemoryAccess::Read {
                            address: port,
                            value: initial[0],
                        },
                        MemoryAccess::Read {
                            address: port + 1,
                            value: initial[1],
                        },
                        MemoryAccess::Write {
                            address: port + 2,
                            value: initial[0] ^ initial[1],
                        },
                    ]
                } else if op == 9 {
                    vec![
                        MemoryAccess::Read {
                            address: port + 3,
                            value: initial[3],
                        },
                        MemoryAccess::Write {
                            address: port + 3,
                            value: ports[3],
                        },
                        MemoryAccess::Read {
                            address: port + 3,
                            value: ports[3],
                        },
                    ]
                } else {
                    vec![
                        MemoryAccess::Write {
                            address: port,
                            value: initial[0],
                        },
                        MemoryAccess::Write {
                            address: port + 1,
                            value: initial[1],
                        },
                        MemoryAccess::Write {
                            address: port + 2,
                            value: initial[2],
                        },
                        MemoryAccess::Write {
                            address: port + 3,
                            value: initial[3],
                        },
                        MemoryAccess::Read {
                            address: port,
                            value: initial[0],
                        },
                        MemoryAccess::Read {
                            address: port + 3,
                            value: initial[3],
                        },
                    ]
                };
                assert_eq!(trace, expected);
            }
            if matches!(op, 11 | 13) {
                let address = n.symbols["volatile_parameter__arg0"];
                let trace: Vec<_> = n
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|x| {
                        let a = match x {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => *address,
                        };
                        a == address || a == address + 1
                    })
                    .collect();
                let mut expected = vec![];
                for value in if op == 11 { vec![a] } else { vec![a, b] } {
                    let bytes = value.to_le_bytes();
                    expected.extend([
                        MemoryAccess::Write {
                            address,
                            value: bytes[0],
                        },
                        MemoryAccess::Write {
                            address: address + 1,
                            value: bytes[1],
                        },
                    ]);
                    for _ in 0..2 {
                        expected.push(MemoryAccess::Read {
                            address,
                            value: bytes[0],
                        });
                        expected.push(MemoryAccess::Read {
                            address: address + 1,
                            value: bytes[1],
                        });
                    }
                }
                assert_eq!(
                    trace, expected,
                    "volatile parameter {a} optimized{optimized}"
                );
            }
            if matches!(op, 1 | 6 | 14) {
                let first = n.symbols["nested_word__arg0"];
                let second = n.symbols["nested_word__arg1"];
                let writes: Vec<_> = n
                    .cpu
                    .memory_accesses()
                    .iter()
                    .filter_map(|access| match access {
                        MemoryAccess::Write { address, value }
                            if [first, first + 1, second, second + 1].contains(address) =>
                        {
                            Some((*address, *value))
                        }
                        _ => None,
                    })
                    .collect();
                let mut expected = vec![
                    (first, a as u8),
                    (first + 1, (a >> 8) as u8),
                    (second, b as u8),
                    (second + 1, (b >> 8) as u8),
                ];
                if op == 14 {
                    expected.extend([
                        (first, b as u8),
                        (first + 1, (b >> 8) as u8),
                        (second, a as u8),
                        (second + 1, (a >> 8) as u8),
                    ]);
                }
                assert_eq!(writes, expected, "argument initialization op{op} a{a} b{b}");
            }
        }
        for a in 0..=255u32 {
            assert_eq!(
                n.call("external_byte", "external_byte", &[a]),
                if a & 1 != 0 { a ^ 0x5a } else { (a + 3) & 255 }
            );
        }
        for a in 0..=65535u32 {
            assert_eq!(
                n.call("external_word", "external_word", &[a]),
                if a & 1 != 0 {
                    a ^ 0x3c5a
                } else {
                    (a + 257) & 65535
                }
            );
        }
        println!("raw/optimized {optimized}: {}", n.directory.display());
    }
}
#[test]
fn clang_and_gcc_match_independent_return_value_streams() {
    let d = directory("host");
    let mut input = vec![];
    let mut wanted = vec![];
    for (op, a, b) in cases() {
        input.push(op);
        input.extend(a.to_le_bytes());
        input.extend(b.to_le_bytes());
        let (r, p) = expected(op, a, b);
        wanted.extend(r.to_le_bytes());
        wanted.extend(p);
    }
    let infile = d.join("input.bin");
    fs::write(&infile, input).unwrap();
    let source = format!(
        r#"{SOURCE}
#include <stdio.h>
int main(void){{uint8_t in[5];while(fread(in,1,5,stdin)==5){{uint16_t a=(uint16_t)((uint16_t)in[1]|((uint16_t)in[2]<<8));uint16_t b=(uint16_t)((uint16_t)in[3]|((uint16_t)in[4]<<8));uint32_t r;uint8_t i;port[0]=(uint8_t)a;port[1]=(uint8_t)(a>>8);port[2]=(uint8_t)b;port[3]=(uint8_t)(b>>8);r=probe(in[0],a,b);for(i=0;i<4u;++i)putchar((int)((r>>(8u*i))&255u));for(i=0;i<4u;++i)putchar(port[i]);}}return ferror(stdin)||ferror(stdout);}}
"#
    );
    let file = d.join("source.c");
    fs::write(&file, source).unwrap();
    let gcc = ["gcc-16", "gcc-15", "gcc-14", "gcc"]
        .into_iter()
        .find(|c| {
            Command::new(c).arg("--version").output().is_ok_and(|o| {
                o.status.success() && !String::from_utf8_lossy(&o.stdout).contains("clang")
            })
        })
        .expect("GNU GCC required");
    for compiler in ["clang", gcc] {
        for opt in ["-O0", "-O2"] {
            let exe = d.join(format!("{compiler}{opt}"));
            execute(
                Command::new(compiler)
                    .args(["-std=c99", opt, "-Wall", "-Wextra", "-Werror"])
                    .arg(&file)
                    .arg("-o")
                    .arg(&exe),
            );
            assert_eq!(
                execute(Command::new(exe).stdin(Stdio::from(File::open(&infile).unwrap()))),
                wanted,
                "{compiler} {opt}"
            );
        }
    }
}

const KERNEL:&str="#include <stdint.h>\nstatic uint16_t adjust(uint16_t value){if((value&0x8000u)!=0u)return (uint16_t)(value^0x55aau);return (uint16_t)(value+1u);}\nuint16_t invoke(uint16_t value){return adjust(value);}\n";
fn snapshot_program(inplace: bool, escape: u8) -> Program {
    let word = ValueType::WORD;
    let long = ValueType {
        size: 4,
        signed: false,
    };
    let mut entry = vec![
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
    ];
    if escape == 1 {
        entry.extend([
            Inst::Address {
                dst: 10,
                address: Address::Global("leaf".into()),
            },
            Inst::Address {
                dst: 11,
                address: Address::Global("published".into()),
            },
            Inst::Store {
                address: 11,
                src: 10,
                volatile: false,
            },
        ]);
    }
    if escape == 2 {
        entry.extend([
            Inst::Address {
                dst: 11,
                address: Address::Global("published".into()),
            },
            Inst::Load {
                dst: 10,
                address: 11,
                volatile: true,
            },
        ]);
    }
    let result = if inplace { 0 } else { 3 };
    entry.extend([
        Inst::Call {
            dst: Some(result),
            function: "leaf".into(),
            args: vec![0, 2],
        },
        Inst::Call {
            dst: Some(result),
            function: "leaf".into(),
            args: vec![result, 2],
        },
        Inst::Load {
            dst: 4,
            address: 2,
            volatile: true,
        },
        Inst::Cast {
            dst: 5,
            src: result,
            boolean: false,
        },
        Inst::Cast {
            dst: 6,
            src: 4,
            boolean: false,
        },
        Inst::Const { dst: 9, value: 16 },
        Inst::Binary {
            dst: 7,
            op: Binary::Shl,
            lhs: 6,
            rhs: 9,
        },
        Inst::Binary {
            dst: 8,
            op: Binary::Or,
            lhs: 5,
            rhs: 7,
        },
        Inst::Return(Some(8)),
    ]);
    let local = |name: &str| Local {
        name: name.into(),
        size: 2,
        alignment: 1,
        volatile: false,
    };
    Program {
        roots: vec!["entry".into()],
        objects: vec![Object {
            placement: Default::default(),
            name: "published".into(),
            data: vec![0; 2],
            alignment: 1,
            read_only: false,
            relocations: if escape == 2 {
                vec![Relocation {
                    offset: 0,
                    symbol: "leaf".into(),
                    addend: 0,
                }]
            } else {
                vec![]
            },
        }],
        functions: vec![
            Function {
                name: "entry".into(),
                params: vec![0],
                return_type: Some(long),
                locals: vec![local("input")],
                values: vec![
                    word, word, word, word, word, long, long, long, long, long, word, word,
                ],
                instructions: entry,
            },
            Function {
                name: "leaf".into(),
                params: vec![0, 1],
                return_type: Some(word),
                locals: vec![local("snapshot"), local("address")],
                values: vec![word; 6],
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
                    Inst::Address {
                        dst: 2,
                        address: Address::Local(1),
                    },
                    Inst::Load {
                        dst: 3,
                        address: 2,
                        volatile: false,
                    },
                    Inst::Const {
                        dst: 4,
                        value: 0xabcd,
                    },
                    Inst::Store {
                        address: 3,
                        src: 4,
                        volatile: true,
                    },
                    Inst::Branch {
                        condition: 1,
                        yes: 1,
                        no: 2,
                    },
                    Inst::Label(1),
                    Inst::Return(Some(1)),
                    Inst::Label(2),
                    Inst::Const {
                        dst: 5,
                        value: 0x55aa,
                    },
                    Inst::Return(Some(5)),
                ],
            },
        ],
    }
}
#[test]
fn mutable_call_results_and_address_taken_arguments_keep_snapshots_and_escape_abi() {
    let mut calls = 0;
    for optimized in [false, true] {
        for inplace in [false, true] {
            for escape in 0..3 {
                let mut p = snapshot_program(inplace, escape);
                c99::verify::verify(&p).unwrap();
                if optimized {
                    c99::opt::optimize(&mut p).unwrap();
                }
                if escape == 2 {
                    assert!(p
                        .objects
                        .iter()
                        .any(|o| o.relocations.iter().any(|r| r.symbol == "leaf")));
                }
                let mut n = Native::program(p, "");
                assert!(
                    n.assembly.contains("jsr __eb_fn_leaf"),
                    "exercise an actual internal call"
                );
                let slot = usize::from(n.symbols["leaf__result"]);
                for input in 0..=65535u32 {
                    n.cpu.memory[slot..slot + 2].copy_from_slice(&0xa55au16.to_le_bytes());
                    let result = if input == 0 { 0x55aa } else { input };
                    let upper = if inplace { result } else { 0xabcd };
                    assert_eq!(
                        n.call("entry", "entry", &[input]),
                        result | (upper << 16),
                        "inplace{inplace} escape{escape} optimized{optimized} input{input}"
                    );
                    assert_eq!(
                        u16::from_le_bytes(n.cpu.memory[slot..slot + 2].try_into().unwrap()),
                        if escape == 0 { 0xa55a } else { result as u16 },
                        "memory-result convention escape{escape}"
                    );
                    calls += 1;
                }
                if escape != 0 {
                    let address = n.symbols["published"];
                    for input in [0u32, 1, 255, 256, 65535] {
                        assert_eq!(
                            n.call("leaf", "leaf", &[input, u32::from(address)]),
                            if input == 0 { 0x55aa } else { input }
                        );
                        calls += 1;
                    }
                }
            }
        }
    }
    println!("{calls} native mutable-ID/addressed-snapshot/escaped-function calls");
}
fn special_program(kind: u8) -> Program {
    let word = ValueType::WORD;
    let input = if kind == 1 { ValueType::BYTE } else { word };
    let local = |name: &str| Local {
        name: name.into(),
        size: input.size,
        alignment: 1,
        volatile: false,
    };
    let operation = match kind {
        0 => Inst::Rotate {
            dst: 4,
            src: 1,
            left: 3,
        },
        1 => Inst::WideningMul {
            dst: 4,
            lhs: 1,
            rhs: 3,
        },
        2 => Inst::BcdAdd {
            dst: 4,
            lhs: 1,
            rhs: 3,
            bytes: 2,
        },
        _ => unreachable!(),
    };
    Program {
        roots: vec!["entry".into()],
        objects: vec![],
        functions: vec![
            Function {
                name: "entry".into(),
                params: vec![0, 1],
                return_type: Some(word),
                locals: vec![local("a"), local("b")],
                values: vec![word, input, word, input, word],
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
                    Inst::Address {
                        dst: 2,
                        address: Address::Local(1),
                    },
                    Inst::Load {
                        dst: 3,
                        address: 2,
                        volatile: false,
                    },
                    Inst::Call {
                        dst: Some(4),
                        function: "special".into(),
                        args: vec![1, 3],
                    },
                    Inst::Return(Some(4)),
                ],
            },
            Function {
                name: "special".into(),
                params: vec![0, 1],
                return_type: Some(word),
                locals: vec![local("a"), local("b")],
                values: vec![word, input, word, input, word, word],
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
                    Inst::Address {
                        dst: 2,
                        address: Address::Local(1),
                    },
                    Inst::Load {
                        dst: 3,
                        address: 2,
                        volatile: false,
                    },
                    Inst::Branch {
                        condition: 1,
                        yes: 1,
                        no: 2,
                    },
                    Inst::Label(1),
                    operation,
                    Inst::Return(Some(4)),
                    Inst::Label(2),
                    Inst::Const {
                        dst: 5,
                        value: 0x1357,
                    },
                    Inst::Return(Some(5)),
                ],
            },
        ],
    }
}
#[test]
fn special_return_fusions_respect_register_results_in_both_modes() {
    fn bcd(n: u32) -> u32 {
        ((n / 1000) << 12) | (((n / 100) % 10) << 8) | (((n / 10) % 10) << 4) | (n % 10)
    }
    let mut calls = 0;
    for optimized in [false, true] {
        for kind in 0..3 {
            let mut p = special_program(kind);
            c99::verify::verify(&p).unwrap();
            if optimized {
                c99::opt::optimize(&mut p).unwrap();
            }
            // The flat linker owns the stack. A single site may borrow
            // its continuation, whereas an adapter keeps the original ABI.
            let adapter = Native::program(p.clone(), "");
            assert!(adapter.assembly.contains("jsr __eb_fn_special"));
            let flat = |p: Program| {
                let asm = c99::backend::emit_flat_with_profile(
                    &p,
                    Default::default(),
                    &Default::default(),
                )
                .unwrap();
                Native::assembly(p, asm, "")
            };
            let one = flat(p.clone());
            assert!(!one.assembly.contains("jsr __eb_fn_special"));
            let mut second = p.functions[0].clone();
            second.name = "alternate".into();
            p.roots.push(second.name.clone());
            p.functions.push(second);
            c99::verify::verify(&p).unwrap();
            let shared = flat(p);
            assert_eq!(shared.assembly.matches("jsr __eb_fn_special").count(), 2);
            for mut n in [adapter, one, shared] {
                match kind {
                    0 => {
                        for a in 0..=65535u32 {
                            assert_eq!(
                                n.call("entry", "entry", &[a, 0]),
                                if a == 0 {
                                    0x1357
                                } else {
                                    u32::from((a as u16).rotate_left(3))
                                }
                            );
                            calls += 1;
                        }
                    }
                    1 => {
                        for a in 0..=255u32 {
                            for b in 0..=255u32 {
                                assert_eq!(
                                    n.call("entry", "entry", &[a, b]),
                                    if a == 0 { 0x1357 } else { a * b }
                                );
                                calls += 1;
                            }
                        }
                    }
                    2 => {
                        for a in 0..10000u32 {
                            for b in [0, 1, 99, 9999] {
                                assert_eq!(
                                    n.call("entry", "entry", &[bcd(a), bcd(b)]),
                                    if a == 0 { 0x1357 } else { bcd((a + b) % 10000) }
                                );
                                calls += 1;
                            }
                        }
                    }
                    _ => unreachable!(),
                }
            }
        }
    }
    println!("{calls} rotate/widening/BCD native internal-return cases");
}
#[test]
fn private_return_matches_handwritten_identical_public_abi_and_saved_compiler() {
    let roots = ["invoke".into()];
    let p = c99::compile(KERNEL, &[], &roots, true).unwrap();
    let mut current = Native::program(
        p.clone(),
        include_str!("fixtures/internal_abi_handwritten_6502.s"),
    );
    assert!(current.program.functions.iter().any(|f| f.name == "adjust"));
    let mut baseline = std::env::var_os("CC8B_INTERNAL_ABI_BASELINE").map(|compiler| {
        let d = directory("baseline");
        let c = d.join("source.c");
        let asm = d.join("source.asm");
        fs::write(&c, KERNEL).unwrap();
        execute(
            Command::new(compiler)
                .args(["--whole-program", "--entry", "invoke"])
                .arg(c)
                .arg(&asm),
        );
        Native::assembly(p.clone(), fs::read_to_string(asm).unwrap(), "")
    });
    let hand_size = usize::from(current.symbols["hand_end"] - current.symbols["hand"]);
    let mut costs = [(u64::MAX, 0u64); 3];
    for value in 0..=65535u32 {
        let want = if value & 0x8000 != 0 {
            value ^ 0x55aa
        } else {
            (value + 1) & 65535
        };
        for (i, entry) in ["invoke", "hand"].iter().enumerate() {
            assert_eq!(current.call(entry, "invoke", &[value]), want);
            costs[i].0 = costs[i].0.min(current.cpu.last_cycles());
            costs[i].1 = costs[i].1.max(current.cpu.last_cycles());
        }
        if let Some(n) = &mut baseline {
            assert_eq!(n.call("invoke", "invoke", &[value]), want);
            costs[2].0 = costs[2].0.min(n.cpu.last_cycles());
            costs[2].1 = costs[2].1.max(n.cpu.last_cycles());
        }
    }
    if let Some(n) = &baseline {
        assert!(
            current.code < n.code,
            "actual code must improve: {} vs{}",
            current.code,
            n.code
        );
    }
    let mut csv = format!(
        "variant,bytes,min_cycles,max_cycles\ncurrent,{},{},{}\nhand,{hand_size},{},{}\n",
        current.code, costs[0].0, costs[0].1, costs[1].0, costs[1].1
    );
    if let Some(n) = &baseline {
        csv.push_str(&format!(
            "baseline,{},{},{}\n",
            n.code, costs[2].0, costs[2].1
        ));
    }
    fs::write(current.directory.join("costs.csv"), &csv).unwrap();
    println!("{csv}{}", current.directory.display());
}

#[test]
fn profitable_last_argument_matches_handwritten_and_pinned_abi_stages() {
    let source="#include <stdint.h>\nstatic uint8_t combine_byte(uint8_t a,uint8_t b){if((a&1u)!=0u)return (uint8_t)(a+b);return (uint8_t)(a^b);}\nuint16_t arg_invoke(uint8_t a,uint8_t b){uint8_t lo=combine_byte(a,b),hi=combine_byte(b,a);return (uint16_t)((uint16_t)lo|((uint16_t)hi<<8));}\n";
    let p = c99::compile(source, &[], &["arg_invoke".into()], true).unwrap();
    let mut current = Native::program(
        p.clone(),
        include_str!("fixtures/internal_abi_arguments_handwritten_6502.s"),
    );
    assert!(current
        .program
        .functions
        .iter()
        .any(|f| f.name == "combine_byte"));
    let mut stages = vec![];
    for (name, variable) in [
        ("baseline", "CC8B_INTERNAL_ABI_BASELINE"),
        ("return_only", "CC8B_INTERNAL_ABI_RETURN_ONLY"),
        ("abi_isolated", "CC8B_INTERNAL_ABI_ISOLATED"),
    ] {
        if let Some(compiler) = std::env::var_os(variable) {
            let d = directory(name);
            let c = d.join("source.c");
            let asm = d.join("source.asm");
            fs::write(&c, source).unwrap();
            execute(
                Command::new(compiler)
                    .args(["--whole-program", "--entry", "arg_invoke"])
                    .arg(c)
                    .arg(&asm),
            );
            stages.push((
                name,
                Native::assembly(p.clone(), fs::read_to_string(asm).unwrap(), ""),
            ));
        }
    }
    let mut ranges = vec![(u64::MAX, 0u64); stages.len() + 2];
    for a in 0..=255u32 {
        for b in 0..=255u32 {
            let lo = if a & 1 != 0 { (a + b) & 255 } else { a ^ b };
            let hi = if b & 1 != 0 { (a + b) & 255 } else { a ^ b };
            let expected = lo | (hi << 8);
            for (i, entry) in ["arg_invoke", "hand"].iter().enumerate() {
                assert_eq!(current.call(entry, "arg_invoke", &[a, b]), expected);
                ranges[i].0 = ranges[i].0.min(current.cpu.last_cycles());
                ranges[i].1 = ranges[i].1.max(current.cpu.last_cycles());
            }
            for (i, (_, stage)) in stages.iter_mut().enumerate() {
                assert_eq!(stage.call("arg_invoke", "arg_invoke", &[a, b]), expected);
                ranges[i + 2].0 = ranges[i + 2].0.min(stage.cpu.last_cycles());
                ranges[i + 2].1 = ranges[i + 2].1.max(stage.cpu.last_cycles());
            }
        }
    }
    let hand = usize::from(current.symbols["hand_end"] - current.symbols["hand"]);
    let mut costs = format!(
        "variant,bytes,min_cycles,max_cycles\ncurrent,{},{},{}\nhand,{hand},{},{}\n",
        current.code, ranges[0].0, ranges[0].1, ranges[1].0, ranges[1].1
    );
    for (i, (name, stage)) in stages.iter().enumerate() {
        costs.push_str(&format!(
            "{name},{},{},{}\n",
            stage.code,
            ranges[i + 2].0,
            ranges[i + 2].1
        ));
    }
    if let (Some((_, before)), Some((_, after))) = (
        stages.iter().find(|(name, _)| *name == "return_only"),
        stages.iter().find(|(name, _)| *name == "abi_isolated"),
    ) {
        assert!(
            after.code < before.code,
            "argument convention is profitable for this two-site callee"
        );
    }
    fs::write(current.directory.join("argument-costs.csv"), &costs).unwrap();
    println!("{costs}{}", current.directory.display());
}
