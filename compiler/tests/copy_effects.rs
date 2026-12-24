//! Private copy snapshots across effects, with independent host/native checks,
//! Clang/GCC, guarded raw/optimized 6502 and handwritten same-ABI kernels.
mod support;
use eightbit_c::c99::{
    self,
    ir::{Address, Function, Inst, Object, Program, ValueType},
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
            "copy-effects-{}-{}-{kind}",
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
        .expect("independent copy tests require GNU GCC alongside Clang");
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

fn object(name: &str, width: u16) -> Object {
    Object {
        placement: Default::default(),
        name: name.into(),
        data: vec![0; usize::from(width)],
        relocations: vec![],
        read_only: false,
        alignment: 1,
    }
}
fn probe(width: u16, variant: u8) -> Program {
    let t = ty(width);
    let mut f = Function {
        name: "probe".into(),
        params: vec![],
        return_type: Some(t),
        locals: vec![],
        values: vec![
            ValueType::WORD,
            t,
            t,
            t,
            ValueType::WORD,
            t,
            ValueType::BYTE,
            ValueType::WORD,
            t,
            ValueType::WORD,
        ],
        instructions: vec![
            Inst::Address {
                dst: 0,
                address: Address::Global("source".into()),
            },
            Inst::Load {
                dst: 1,
                address: 0,
                volatile: false,
            },
            Inst::Copy { dst: 2, src: 1 },
            Inst::Cast {
                dst: 3,
                src: 2,
                boolean: false,
            },
            Inst::Address {
                dst: 4,
                address: Address::Global("side".into()),
            },
            Inst::Const {
                dst: 5,
                value: 0xa55a81f3,
            },
        ],
    };
    let effect = match variant {
        0 => vec![Inst::Store {
            address: 4,
            src: 5,
            volatile: false,
        }],
        1 => vec![Inst::Store {
            address: 0,
            src: 5,
            volatile: false,
        }],
        2 => vec![
            Inst::Const {
                dst: 6,
                value: 0x5a,
            },
            Inst::Const {
                dst: 7,
                value: u32::from(width),
            },
            Inst::Fill {
                address: 0,
                value: 6,
                count: 7,
            },
        ],
        3 => vec![Inst::Call {
            dst: None,
            function: "effect".into(),
            args: vec![],
        }],
        4 => vec![Inst::Load {
            dst: 8,
            address: 0,
            volatile: true,
        }],
        5 => vec![Inst::Call {
            dst: Some(1),
            function: "effect".into(),
            args: vec![],
        }],
        6 => vec![Inst::Const {
            dst: 1,
            value: 0xa55a81f3,
        }],
        7 => vec![Inst::Copy { dst: 2, src: 5 }],
        8 => vec![
            Inst::Address {
                dst: 9,
                address: Address::Value(1),
            },
            Inst::Store {
                address: 9,
                src: 5,
                volatile: false,
            },
        ],
        9 => vec![
            Inst::Address {
                dst: 9,
                address: Address::Value(3),
            },
            Inst::Store {
                address: 9,
                src: 5,
                volatile: false,
            },
        ],
        _ => vec![
            Inst::Jump(1),
            Inst::Label(1),
            Inst::Const {
                dst: 1,
                value: 0xa55a81f3,
            },
        ],
    };
    f.instructions.extend(effect);
    f.instructions.push(Inst::Return(Some(3)));
    let helper = Function {
        name: "effect".into(),
        params: vec![],
        return_type: Some(t),
        locals: vec![],
        values: vec![ValueType::WORD, t],
        instructions: vec![
            Inst::Address {
                dst: 0,
                address: Address::Global("source".into()),
            },
            Inst::Const {
                dst: 1,
                value: 0xa55a81f3,
            },
            Inst::Store {
                address: 0,
                src: 1,
                volatile: false,
            },
            Inst::Return(Some(1)),
        ],
    };
    Program {
        objects: vec![object("source", width), object("side", width)],
        functions: vec![f, helper],
        roots: vec!["probe".into()],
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
fn chained_private_copies_keep_snapshots_across_each_effect_and_redefinition() {
    let mut calls = 0;
    for width in [1, 2, 4] {
        for variant in 0..11 {
            for optimized in [false, true] {
                let mut n = native_program(probe(width, variant), optimized);
                let source = usize::from(n.symbols["source"]);
                let side = n.symbols.get("side").copied().map(usize::from);
                for seed in 0..=if width == 1 { 255u32 } else { 65535 } {
                    let value = mask(seed.wrapping_mul(0x10001), width);
                    n.cpu.memory[source..source + usize::from(width)]
                        .copy_from_slice(&value.to_le_bytes()[..usize::from(width)]);
                    if let Some(side) = side {
                        n.cpu.memory[side..side + usize::from(width)].fill(0x3c);
                    }
                    assert_eq!(
                        n.call("probe", "probe", &[]),
                        if variant == 9 {
                            mask(0xa55a81f3, width)
                        } else {
                            value
                        },
                        "width{width} variant{variant} seed{seed} opt{optimized}"
                    );
                    let after = match variant {
                        1 | 3 | 5 => mask(0xa55a81f3, width),
                        2 => mask(0x5a5a5a5a, width),
                        _ => value,
                    };
                    assert_eq!(
                        &n.cpu.memory[source..source + usize::from(width)],
                        &after.to_le_bytes()[..usize::from(width)]
                    );
                    if let Some(side) = side {
                        let expected = if variant == 0 {
                            mask(0xa55a81f3, width)
                        } else {
                            mask(0x3c3c3c3c, width)
                        };
                        assert_eq!(
                            &n.cpu.memory[side..side + usize::from(width)],
                            &expected.to_le_bytes()[..usize::from(width)]
                        );
                    }
                    calls += 1;
                }
            }
        }
    }
    println!("{calls} private-copy effect, escape and redefinition calls");
}

const SOURCE: &str = r#"
#include <stdint.h>
static void change(uint16_t *p,uint8_t n){uint8_t i;for(i=0;i<(uint8_t)(n&7u);++i)*p=(uint16_t)(*p+0x1234u);}
uint32_t check(uint8_t op,uint16_t *p,uint16_t *q,uint8_t n){uint16_t a=*p,b=a,c=b;uint8_t i;volatile uint16_t *v=p;
 switch(op){
 case 0:*q=0xa55a;return ((uint32_t)c<<16)|*p;
 case 1:change(p,n);return ((uint32_t)c<<16)|*p;
 case 2:v[0]=(uint16_t)(v[0]+n);return ((uint32_t)c<<16)|v[0];
 case 3:a=(uint16_t)(a+7u);*q=n;return ((uint32_t)c<<16)|a;
 case 4:b=(uint16_t)(b^0x55aa);*q=n;return ((uint32_t)c<<16)|b;
 case 5:for(i=0;i<(n&7u);++i){a=(uint16_t)(a+i);*q=a;}return ((uint32_t)c<<16)|a;
 case 6:if(n&1u)a=(uint16_t)(a+3);else a=(uint16_t)(a-7);*q=n;return ((uint32_t)c<<16)|a;
 case 7:change(&a,n);*q=n;return ((uint32_t)c<<16)|a;
 case 8:change(&c,n);*q=n;return ((uint32_t)c<<16)|a;
 }
 return 0;
}
"#;
fn expected(op: u32, value: u16, alias: bool, n: u8) -> (u32, u16, u16) {
    let mut memory = value;
    let mut q = 0x8765u16;
    let mut a = value;
    let mut b = value;
    let mut c = value;
    match op {
        0 => {
            q = 0xa55a;
            if alias {
                memory = q;
            }
            a = memory;
        }
        1 => {
            memory = memory.wrapping_add(0x1234u16.wrapping_mul(u16::from(n & 7)));
            a = memory;
        }
        2 => {
            memory = memory.wrapping_add(u16::from(n));
            a = memory;
        }
        3 => {
            a = a.wrapping_add(7);
            q = u16::from(n);
            if alias {
                memory = q;
            }
        }
        4 => {
            b ^= 0x55aa;
            a = b;
            q = u16::from(n);
            if alias {
                memory = q;
            }
        }
        5 => {
            for i in 0..n & 7 {
                a = a.wrapping_add(u16::from(i));
                q = a;
                if alias {
                    memory = q;
                }
            }
        }
        6 => {
            a = if n & 1 != 0 {
                a.wrapping_add(3)
            } else {
                a.wrapping_sub(7)
            };
            q = u16::from(n);
            if alias {
                memory = q;
            }
        }
        7 => {
            a = a.wrapping_add(0x1234u16.wrapping_mul(u16::from(n & 7)));
            q = u16::from(n);
            if alias {
                memory = q;
            }
        }
        8 => {
            c = c.wrapping_add(0x1234u16.wrapping_mul(u16::from(n & 7)));
            q = u16::from(n);
            if alias {
                memory = q;
            }
        }
        _ => unreachable!(),
    }
    if alias {
        q = memory;
    }
    (u32::from(c) << 16 | u32::from(a), memory, q)
}
#[test]
fn c_memory_aliases_calls_loops_and_volatile_order_match_numeric_reference() {
    let mut calls = 0;
    for optimized in [false, true] {
        let mut n = Native::new(SOURCE, &["check".into()], optimized, "");
        for op in 0..9 {
            for alias in [false, true] {
                for seed in 0..4096u32 {
                    let value = (seed.wrapping_mul(251) ^ 0x81ff) as u16;
                    let count = seed as u8;
                    n.cpu.memory[BASE..BASE + 2].copy_from_slice(&value.to_le_bytes());
                    n.cpu.memory[BASE + 2..BASE + 4].copy_from_slice(&0x8765u16.to_le_bytes());
                    n.cpu.trace_user_memory(op == 2);
                    let q = if alias { BASE } else { BASE + 2 };
                    let (result, after, other) = expected(op, value, alias, count);
                    assert_eq!(
                        n.call(
                            "check",
                            "check",
                            &[op, BASE as u32, q as u32, u32::from(count)]
                        ),
                        result
                    );
                    assert_eq!(&n.cpu.memory[BASE..BASE + 2], &after.to_le_bytes());
                    assert_eq!(&n.cpu.memory[q..q + 2], &other.to_le_bytes());
                    if op == 2 {
                        let reads: Vec<_> = n
                            .cpu
                            .memory_accesses()
                            .iter()
                            .copied()
                            .filter(|access| match access {
                                MemoryAccess::Read { address, .. }
                                | MemoryAccess::Write { address, .. } => {
                                    (BASE..BASE + EXTENT).contains(&usize::from(*address))
                                }
                            })
                            .collect();
                        let pair = |v: u16, write: bool| {
                            [0, 1].map(|b| {
                                if write {
                                    MemoryAccess::Write {
                                        address: BASE as u16 + b,
                                        value: (v >> (b * 8)) as u8,
                                    }
                                } else {
                                    MemoryAccess::Read {
                                        address: BASE as u16 + b,
                                        value: (v >> (b * 8)) as u8,
                                    }
                                }
                            })
                        };
                        let trace: Vec<_> = pair(value, false)
                            .into_iter()
                            .chain(pair(value, false))
                            .chain(pair(after, true))
                            .chain(pair(after, false))
                            .collect();
                        assert_eq!(reads, trace);
                    }
                    calls += 1;
                }
            }
        }
    }
    println!("{calls} C alias/call/loop cases with exact volatile traces");
}

#[test]
fn clang_and_gcc_match_the_same_snapshot_stream() {
    let d = directory("host");
    let file = d.join("source.c");
    let mut source = String::from(SOURCE);
    source.push_str("#include <stdio.h>\nstatic void emit(uint32_t n,unsigned k){while(k--){putchar((int)(n&255u));n>>=8;}}\nint main(void){unsigned op,alias,seed;for(op=0;op<9;++op)for(alias=0;alias<2;++alias)for(seed=0;seed<4096;++seed){uint16_t v=(uint16_t)((seed*251u)^0x81ffu),q=0x8765;uint32_t r=check((uint8_t)op,&v,alias?&v:&q,(uint8_t)seed);emit(r,4);emit(v,2);emit(alias?v:q,2);}return 0;}\n");
    fs::write(&file, source).unwrap();
    let mut bytes = vec![];
    for op in 0..9 {
        for alias in [false, true] {
            for seed in 0..4096u32 {
                let (r, p, q) = expected(
                    op,
                    (seed.wrapping_mul(251) ^ 0x81ff) as u16,
                    alias,
                    seed as u8,
                );
                bytes.extend(r.to_le_bytes());
                bytes.extend(p.to_le_bytes());
                bytes.extend(q.to_le_bytes());
            }
        }
    }
    for (i, cc) in compilers().iter().enumerate() {
        for opt in ["-O0", "-O2"] {
            let out = d.join(format!("host-{i}{opt}"));
            execute(
                Command::new(cc)
                    .args(["-std=c99", opt, "-Wall", "-Wextra", "-Werror"])
                    .arg(&file)
                    .arg("-o")
                    .arg(&out),
            );
            assert_eq!(execute(&mut Command::new(out)), bytes);
        }
    }
    println!(
        "Clang/GCC O0/O2 each match {} snapshot result bytes",
        bytes.len()
    );
}

#[test]
fn handwritten_same_abi_field_stores_measure_the_removed_snapshot() {
    let source="#include <stdint.h>\nuint16_t output;void fields(uint8_t x){uint8_t saved=x;((uint8_t*)&output)[0]=(uint8_t)(x-3u);((uint8_t*)&output)[1]=(uint8_t)(saved-4u);}\n";
    let mut n = Native::new(
        source,
        &["fields".into()],
        true,
        include_str!("fixtures/copy_effects_handwritten_6502.s"),
    );
    assert_eq!(n.code, 19);
    assert_eq!(n.symbols["hand_end"] - n.symbols["hand"], 19);
    let at = usize::from(n.symbols["output"]);
    for target in ["fields", "hand"] {
        for value in 0..256u32 {
            n.call(target, "fields", &[value]);
            assert_eq!(
                &n.cpu.memory[at..at + 2],
                &[(value as u8).wrapping_sub(3), (value as u8).wrapping_sub(4)]
            );
            assert_eq!(n.cpu.last_cycles(), 30);
        }
    }
    println!("Field-store kernel: generated and handwritten 19B/30C");
    if let Some(path) = std::env::var_os("EIGHTBIT_COPY_EFFECTS_BASELINE_COMPILER") {
        let file = n.directory.join("baseline.c");
        let asm = n.directory.join("baseline.s");
        fs::write(&file, source).unwrap();
        execute(
            Command::new(path)
                .args(["--whole-program", "--entry", "fields"])
                .arg(file)
                .arg(&asm),
        );
        let p = c99::compile(source, &[], &["fields".into()], true).unwrap();
        let mut baseline = Native::assembly(p, fs::read_to_string(asm).unwrap(), "");
        let out = usize::from(baseline.symbols["output"]);
        assert_eq!(baseline.code, 25);
        for value in 0..256u32 {
            baseline.call("fields", "fields", &[value]);
            assert_eq!(
                &baseline.cpu.memory[out..out + 2],
                &[(value as u8).wrapping_sub(3), (value as u8).wrapping_sub(4)]
            );
            assert_eq!(baseline.cpu.last_cycles(), 38);
        }
        println!("Pinned storage-only baseline kernel: 25B/38C");
    }
}

const SNAPSHOT_C: &str = r#"
#include <stdint.h>
typedef struct {uint8_t low,high;} pair_t;
pair_t snapshot_output[4];
void word_snapshot(const pair_t *p){snapshot_output[1]=*p;}
"#;

#[test]
fn word_snapshot_fusion_matches_handwritten_and_preserves_overlapping_reads() {
    let mut calls = 0;
    for optimized in [false, true] {
        let mut n = Native::new(
            SNAPSHOT_C,
            &["word_snapshot".into()],
            optimized,
            include_str!("fixtures/snapshot_store_handwritten_6502.s"),
        );
        let out = usize::from(n.symbols["snapshot_output"]);
        assert_eq!(
            n.symbols["hand_snapshot_end"] - n.symbols["hand_snapshot"],
            25
        );
        if optimized {
            assert_eq!(n.code, 25);
        }
        // IR loads denote complete snapshots. Test exact/shifted overlap,
        // a page crossing, and the whole word input domain. The partial
        // overlaps intentionally test the native IR contract, not host C's
        // narrower direct aggregate-assignment overlap rules.
        for target in ["word_snapshot", "hand_snapshot"] {
            for source in [out + 1, out + 2, out + 3, BASE] {
                for value in 0..=if source == BASE { 65535u32 } else { 1023 } {
                    n.cpu.memory[out..out + 8].fill(0x3c);
                    n.cpu.memory[source..source + 2].copy_from_slice(&(value as u16).to_le_bytes());
                    let before = n.cpu.memory[out..out + 8].to_vec();
                    n.cpu.trace_user_memory(true);
                    n.call(target, "word_snapshot", &[source as u32]);
                    let mut expected = before;
                    expected[2..4].copy_from_slice(&(value as u16).to_le_bytes());
                    assert_eq!(&n.cpu.memory[out..out + 8], expected);
                    let accesses: Vec<_> = n
                        .cpu
                        .memory_accesses()
                        .iter()
                        .copied()
                        .filter(|access| {
                            let address = match access {
                                MemoryAccess::Read { address, .. }
                                | MemoryAccess::Write { address, .. } => usize::from(*address),
                            };
                            (source..source + 2).contains(&address)
                                || (out + 2..out + 4).contains(&address)
                        })
                        .collect();
                    assert_eq!(
                        &accesses[..2],
                        &[
                            MemoryAccess::Read {
                                address: source as u16,
                                value: value as u8
                            },
                            MemoryAccess::Read {
                                address: (source + 1) as u16,
                                value: (value >> 8) as u8
                            }
                        ]
                    );
                    assert_eq!(accesses.len(), 4);
                    if optimized || target == "hand_snapshot" {
                        assert_eq!(n.cpu.last_cycles(), 44);
                    }
                    calls += 1;
                }
            }
            n.cpu.allow_user_memory(0x90ff, 2).unwrap();
            n.cpu.memory[0x90ff..0x9101].copy_from_slice(&[0x80, 0xff]);
            n.call(target, "word_snapshot", &[0x90ff]);
            assert_eq!(&n.cpu.memory[out + 2..out + 4], &[0x80, 0xff]);
            if optimized || target == "hand_snapshot" {
                assert_eq!(n.cpu.last_cycles(), 45);
            }
        }
    }
    println!("{calls} word snapshots: generated and handwritten 25B/44C, 45C at page crossing");
    if let Some(compiler) = std::env::var_os("EIGHTBIT_SNAPSHOT_BASELINE_COMPILER") {
        let directory = directory("snapshot-baseline");
        let source = directory.join("snapshot.c");
        let assembly = directory.join("snapshot.s");
        fs::write(&source, SNAPSHOT_C).unwrap();
        execute(
            Command::new(compiler)
                .args(["--whole-program", "--entry", "word_snapshot"])
                .arg(source)
                .arg(&assembly),
        );
        let program = c99::compile(SNAPSHOT_C, &[], &["word_snapshot".into()], true).unwrap();
        let mut baseline = Native::assembly(program, fs::read_to_string(assembly).unwrap(), "");
        assert_eq!(baseline.code, 36);
        let out = usize::from(baseline.symbols["snapshot_output"]);
        for value in 0..=65535u16 {
            baseline.cpu.memory[BASE..BASE + 2].copy_from_slice(&value.to_le_bytes());
            baseline.call("word_snapshot", "word_snapshot", &[BASE as u32]);
            assert_eq!(&baseline.cpu.memory[out + 2..out + 4], &value.to_le_bytes());
            assert_eq!(baseline.cpu.last_cycles(), 58);
        }
        println!("Pinned word-snapshot baseline 36B/58C; generated and handwritten 25B/44C");
    }
}

#[test]
fn word_snapshot_indexed_and_offset_255_keep_page_and_address_wrap_semantics() {
    let source=format!("{SNAPSHOT_C}\n pair_t snapshot_source[130];\nvoid indexed(uint8_t index){{snapshot_output[1]=*(const pair_t*)((const uint8_t*)snapshot_source+index);}}\nvoid offset(const uint8_t *p){{snapshot_output[1]=*(const pair_t*)(p+255u);}}\n");
    for optimized in [false, true] {
        let mut n = Native::new(&source, &["indexed".into(), "offset".into()], optimized, "");
        let out = usize::from(n.symbols["snapshot_output"]);
        let input = usize::from(n.symbols["snapshot_source"]);
        n.cpu.allow_user_memory(BASE as u16, 512).unwrap();
        n.cpu.allow_user_memory(0xffff, 1).unwrap();
        n.cpu.allow_user_memory(0, 1).unwrap();
        for index in 0..=255u32 {
            for value in [0u16, 1, 255, 256, 0x80ff, 0xff80, 0xaaaa, 0x5555, 65535] {
                n.cpu.memory[input + index as usize..input + index as usize + 2]
                    .copy_from_slice(&value.to_le_bytes());
                n.call("indexed", "indexed", &[index]);
                assert_eq!(
                    &n.cpu.memory[out + 2..out + 4],
                    &value.to_le_bytes(),
                    "indexed {index} opt{optimized}"
                );
            }
        }
        for pointer in [BASE as u16, BASE as u16 + 1, BASE as u16 + 255, 0xff00] {
            let input = pointer.wrapping_add(255);
            for value in [0u16, 1, 255, 256, 0x80ff, 0xff80, 0xaaaa, 0x5555, 65535] {
                n.cpu.memory[usize::from(input)] = value as u8;
                n.cpu.memory[usize::from(input.wrapping_add(1))] = (value >> 8) as u8;
                n.call("offset", "offset", &[u32::from(pointer)]);
                assert_eq!(
                    &n.cpu.memory[out + 2..out + 4],
                    &value.to_le_bytes(),
                    "offset {pointer:04x} opt{optimized}"
                );
            }
        }
        if optimized {
            let assembly = fs::read_to_string(n.directory.join("program.asm")).unwrap();
            assert!(
                assembly.contains("    stx __eb_obj_snapshot_output+2"),
                "{assembly}"
            );
            assert!(
                assembly.contains("    lda __eb_obj_snapshot_source+0,y"),
                "{assembly}"
            );
        }
    }
}

#[test]
fn word_snapshot_c_matches_clang_and_gcc_for_disjoint_and_exact_alias() {
    let directory = directory("snapshot-host");
    let source = directory.join("snapshot.c");
    fs::write(
        &source,
        format!(
            r#"{SNAPSHOT_C}
#include <stdio.h>
int main(void){{uint16_t n;pair_t input;uint8_t alias,i;
for(alias=0;alias<2;++alias){{for(n=0;n<4096;++n){{
 for(i=0;i<4;++i){{snapshot_output[i].low=0x3c;snapshot_output[i].high=0xa5;}}
 input.low=(uint8_t)n;input.high=(uint8_t)(n>>4);
 if(alias) snapshot_output[1]=input;
 word_snapshot(alias?&snapshot_output[1]:&input);
 if(fwrite(snapshot_output,1,sizeof snapshot_output,stdout)!=sizeof snapshot_output)return 1;
}}}}
return 0;}}
"#
        ),
    )
    .unwrap();
    let mut expected = Vec::new();
    for _alias in 0..2 {
        for value in 0..4096u16 {
            expected.extend_from_slice(&[
                0x3c,
                0xa5,
                value as u8,
                (value >> 4) as u8,
                0x3c,
                0xa5,
                0x3c,
                0xa5,
            ]);
        }
    }
    for compiler in compilers() {
        let binary = directory.join(&compiler);
        execute(
            Command::new(&compiler)
                .args([
                    "-std=c99",
                    "-pedantic-errors",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-O2",
                ])
                .arg(&source)
                .arg("-o")
                .arg(&binary),
        );
        assert_eq!(execute(&mut Command::new(binary)), expected);
    }
    for optimized in [false, true] {
        let mut n = Native::new(SNAPSHOT_C, &["word_snapshot".into()], optimized, "");
        let out = usize::from(n.symbols["snapshot_output"]);
        let mut actual = Vec::new();
        for alias in [false, true] {
            for value in 0..4096u16 {
                n.cpu.memory[out..out + 8]
                    .copy_from_slice(&[0x3c, 0xa5, 0x3c, 0xa5, 0x3c, 0xa5, 0x3c, 0xa5]);
                let source = if alias { out + 2 } else { BASE };
                n.cpu.memory[source..source + 2]
                    .copy_from_slice(&[value as u8, (value >> 4) as u8]);
                n.call("word_snapshot", "word_snapshot", &[source as u32]);
                actual.extend_from_slice(&n.cpu.memory[out..out + 8]);
            }
        }
        assert_eq!(actual, expected);
    }
}

// The fused path writes the last byte first and uses X for the first byte.
// Normal register allocation may keep the *last* byte in X. Check the exact
// destination and the actual bus order, including indirect destinations.
fn check_unfused_snapshot(program: Program, output: &str, width: usize) {
    let assembly = c99::backend::emit(&program).unwrap();
    let first = format!("stx __eb_obj_{output}+{width}");
    let first_plus_zero = format!("{first}+0");
    assert!(
        !assembly
            .lines()
            .map(str::trim)
            .any(|line| line == first || line == first_plus_zero),
        "{assembly}"
    );

    let name = program.roots[0].clone();
    let nargs = program.functions[0].params.len();
    let mut n = Native::assembly(program, assembly, "");
    let dst = if nargs == 2 {
        BASE + width
    } else {
        usize::from(n.symbols[output]) + width
    };
    let bytes = &[0x81, 0x42, 0x23, 0x14][..width];
    for src in [BASE, dst] {
        n.cpu.memory[dst..dst + width].fill(0);
        n.cpu.memory[src..src + width].copy_from_slice(bytes);
        n.cpu.trace_user_memory(true);
        n.call(&name, &name, &[src as u32, dst as u32][..nargs]);
        let observed: Vec<_> =
            n.cpu
                .memory_accesses()
                .iter()
                .copied()
                .filter(|event| {
                    let address = usize::from(match *event {
                        MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. } => address,
                    });
                    (src..src + width).contains(&address) || (dst..dst + width).contains(&address)
                })
                .collect();
        let expected: Vec<_> = bytes
            .iter()
            .enumerate()
            .map(|(i, &value)| MemoryAccess::Read {
                address: (src + i) as u16,
                value,
            })
            .chain(
                bytes
                    .iter()
                    .enumerate()
                    .map(|(i, &value)| MemoryAccess::Write {
                        address: (dst + i) as u16,
                        value,
                    }),
            )
            .collect();
        assert_eq!(observed, expected, "{name} src={src:#x} dst={dst:#x}");
    }
}

#[test]
fn word_snapshot_rejects_volatile_unknown_destinations_and_escaped_values() {
    for source in [
        "void word_snapshot(const volatile pair_t *p){snapshot_output[1]=*p;}",
        "void word_snapshot(const pair_t *p){((volatile pair_t*)snapshot_output)[1]=*p;}",
        "void word_snapshot(const pair_t *p,pair_t *q){*q=*p;}",
    ] {
        let source=format!("#include <stdint.h>\ntypedef struct {{uint8_t low,high;}} pair_t;pair_t snapshot_output[4];{source}");
        let p = c99::compile(&source, &[], &["word_snapshot".into()], true).unwrap();
        check_unfused_snapshot(p, "snapshot_output", 2);
    }
    let mut p = c99::compile(SNAPSHOT_C, &[], &["word_snapshot".into()], true).unwrap();
    let mut nonadjacent = p.clone();
    let f = &mut nonadjacent.functions[0];
    let store = f.instructions.windows(2).position(|pair| matches!((&pair[0], &pair[1]), (Inst::Load {dst,..}, Inst::Store {src,..}) if dst==src)).unwrap() + 1;
    f.instructions
        .splice(store..store, [Inst::Jump(999), Inst::Label(999)]);
    check_unfused_snapshot(nonadjacent, "snapshot_output", 2);
    let f = &mut p.functions[0];
    let (at, value) = f
        .instructions
        .windows(2)
        .enumerate()
        .find_map(|(at, pair)| match (&pair[0], &pair[1]) {
            (Inst::Load { dst, .. }, Inst::Store { src, .. }) if dst == src => Some((at, *dst)),
            _ => None,
        })
        .unwrap();
    let pointer = f.values.len();
    f.values.push(ValueType::WORD);
    f.instructions.insert(
        at,
        Inst::Address {
            dst: pointer,
            address: Address::Value(value),
        },
    );
    check_unfused_snapshot(p, "snapshot_output", 2);
}

const DWORD_SNAPSHOT_C: &str = r#"
#include <stdint.h>
typedef struct {uint8_t a,b,c,d;} quad_t;
quad_t dword_output[4];
void dword_snapshot(const quad_t *p){dword_output[1]=*p;}
"#;

#[test]
fn dword_snapshot_matches_handwritten_and_captures_every_overlap() {
    let mut calls = 0;
    for optimized in [false, true] {
        let mut n = Native::new(
            DWORD_SNAPSHOT_C,
            &["dword_snapshot".into()],
            optimized,
            include_str!("fixtures/dword_snapshot_handwritten_6502.s"),
        );
        let out = usize::from(n.symbols["dword_output"]);
        assert_eq!(
            n.symbols["hand_dword_snapshot_end"] - n.symbols["hand_dword_snapshot"],
            49
        );
        if optimized {
            assert_eq!(n.code, 49);
        }
        n.cpu.allow_user_memory(0x90fd, 6).unwrap();
        for entry in ["dword_snapshot", "hand_dword_snapshot"] {
            // Full 16-bit seed domain exercises every bit of all four bytes.
            // Shifted overlaps exercise the native IR snapshot contract;
            // only disjoint/exact aggregate overlap is also tested as host C.
            for source in [
                BASE,
                out + 1,
                out + 2,
                out + 3,
                out + 4,
                out + 5,
                out + 6,
                out + 7,
                0x90fd,
                0x90fe,
                0x90ff,
            ] {
                for seed in 0..=if source == BASE { 65535u32 } else { 1023 } {
                    let value = seed | (u32::from((seed as u16).rotate_left(7) ^ 0xa55a) << 16);
                    let bytes = value.to_le_bytes();
                    n.cpu.memory[out..out + 16].fill(0x3c);
                    n.cpu.memory[source..source + 4].copy_from_slice(&bytes);
                    let mut expected = n.cpu.memory[out..out + 16].to_vec();
                    expected[4..8].copy_from_slice(&bytes);
                    n.cpu.trace_user_memory(true);
                    n.call(entry, "dword_snapshot", &[source as u32]);
                    assert_eq!(&n.cpu.memory[out..out + 16], expected);
                    let accesses: Vec<_> = n
                        .cpu
                        .memory_accesses()
                        .iter()
                        .copied()
                        .filter(|event| {
                            let address = usize::from(match event {
                                MemoryAccess::Read { address, .. }
                                | MemoryAccess::Write { address, .. } => *address,
                            });
                            (source..source + 4).contains(&address)
                                || (out + 4..out + 8).contains(&address)
                        })
                        .collect();
                    let reads: Vec<_> = bytes
                        .iter()
                        .enumerate()
                        .map(|(b, &value)| MemoryAccess::Read {
                            address: (source + b) as u16,
                            value,
                        })
                        .collect();
                    assert_eq!(&accesses[..4], &reads);
                    assert_eq!(accesses.len(), 8);
                    if optimized || entry == "hand_dword_snapshot" {
                        let crossings = (0..4).filter(|&b| (source & 255) + b > 255).count() as u64;
                        assert_eq!(n.cpu.last_cycles(), 82 + crossings);
                    }
                    calls += 1;
                }
            }
        }
    }
    println!(
        "{calls} dword snapshots: generated and handwritten49B/82C plus actual page crossings"
    );
    if let Some(compiler) = std::env::var_os("EIGHTBIT_DWORD_BASELINE_COMPILER") {
        let directory = directory("dword-baseline");
        let source = directory.join("snapshot.c");
        let asm = directory.join("snapshot.s");
        fs::write(&source, DWORD_SNAPSHOT_C).unwrap();
        execute(
            Command::new(compiler)
                .args(["--whole-program", "--entry", "dword_snapshot"])
                .arg(source)
                .arg(&asm),
        );
        let p = c99::compile(DWORD_SNAPSHOT_C, &[], &["dword_snapshot".into()], true).unwrap();
        let mut n = Native::assembly(p, fs::read_to_string(asm).unwrap(), "");
        let out = usize::from(n.symbols["dword_output"]);
        assert_eq!(n.code, 60);
        for seed in 0..=65535u32 {
            let value = seed | (u32::from((seed as u16).rotate_left(7) ^ 0xa55a) << 16);
            n.cpu.memory[BASE..BASE + 4].copy_from_slice(&value.to_le_bytes());
            n.call("dword_snapshot", "dword_snapshot", &[BASE as u32]);
            assert_eq!(&n.cpu.memory[out + 4..out + 8], &value.to_le_bytes());
            assert_eq!(n.cpu.last_cycles(), 96);
        }
        println!("Pinned dword snapshot baseline60B/96C");
    }
}

#[test]
fn dword_snapshot_indexed_offsets_locals_and_pointer_wrap_keep_all_bytes() {
    let source=format!("{DWORD_SNAPSHOT_C}\nquad_t dword_source[66];\nvoid indexed(uint8_t index){{dword_output[1]=*(const quad_t*)((const uint8_t*)dword_source+index);}}\nvoid offset(const uint8_t *p){{dword_output[1]=*(const quad_t*)(p+253u);}}\nuint32_t local(const quad_t *p){{quad_t q=*p;return (uint32_t)q.a|((uint32_t)q.b<<8)|((uint32_t)q.c<<16)|((uint32_t)q.d<<24);}}\n");
    for optimized in [false, true] {
        let mut n = Native::new(
            &source,
            &["indexed".into(), "offset".into(), "local".into()],
            optimized,
            "",
        );
        let out = usize::from(n.symbols["dword_output"]);
        let input = usize::from(n.symbols["dword_source"]);
        n.cpu.allow_user_memory(BASE as u16, 768).unwrap();
        n.cpu.allow_user_memory(0xfffd, 3).unwrap();
        n.cpu.allow_user_memory(0, 3).unwrap();
        let patterns = [
            0u32,
            1,
            255,
            256,
            65535,
            65536,
            0x01000000,
            0xff80fe81,
            0x12345678,
            0xaaaa5555,
            u32::MAX,
        ];
        for index in 0..=255u32 {
            for value in patterns {
                n.cpu.memory[input + index as usize..input + index as usize + 4]
                    .copy_from_slice(&value.to_le_bytes());
                n.call("indexed", "indexed", &[index]);
                assert_eq!(&n.cpu.memory[out + 4..out + 8], &value.to_le_bytes());
                assert_eq!(
                    n.call("local", "local", &[(input + index as usize) as u32]),
                    value
                );
            }
        }
        for pointer in [
            BASE as u16,
            BASE as u16 + 1,
            BASE as u16 + 255,
            0xff00,
            0xff01,
            0xff02,
        ] {
            let input = pointer.wrapping_add(253);
            for value in patterns {
                for (b, v) in value.to_le_bytes().into_iter().enumerate() {
                    n.cpu.memory[usize::from(input.wrapping_add(b as u16))] = v;
                }
                n.call("offset", "offset", &[u32::from(pointer)]);
                assert_eq!(
                    &n.cpu.memory[out + 4..out + 8],
                    &value.to_le_bytes(),
                    "offset{pointer:04x} opt{optimized}"
                );
                assert_eq!(n.call("local", "local", &[u32::from(input)]), value);
            }
        }
    }
}

#[test]
fn dword_snapshot_disjoint_and_exact_alias_agree_with_hosts() {
    let directory = directory("dword-host");
    let source = directory.join("snapshot.c");
    fs::write(&source,format!(r#"{DWORD_SNAPSHOT_C}
#include <stdio.h>
int main(void){{uint16_t n;uint8_t alias,i;quad_t input;
for(alias=0;alias<2;++alias)for(n=0;n<4096;++n){{
 for(i=0;i<4;++i){{dword_output[i].a=0x3c;dword_output[i].b=0xa5;dword_output[i].c=0x5a;dword_output[i].d=0xc3;}}
 input.a=(uint8_t)n;input.b=(uint8_t)(n>>4);input.c=(uint8_t)(n^0x81u);input.d=(uint8_t)(n>>3);
 if(alias)dword_output[1]=input;
 dword_snapshot(alias?&dword_output[1]:&input);
 if(fwrite(dword_output,1,sizeof dword_output,stdout)!=sizeof dword_output)return 1;
}}
return 0;
}}
"#)).unwrap();
    let mut expected = Vec::new();
    for _alias in 0..2 {
        for n in 0..4096u16 {
            expected.extend_from_slice(&[
                0x3c,
                0xa5,
                0x5a,
                0xc3,
                n as u8,
                (n >> 4) as u8,
                (n ^ 0x81) as u8,
                (n >> 3) as u8,
                0x3c,
                0xa5,
                0x5a,
                0xc3,
                0x3c,
                0xa5,
                0x5a,
                0xc3,
            ]);
        }
    }
    for compiler in compilers() {
        let binary = directory.join(&compiler);
        execute(
            Command::new(compiler)
                .args([
                    "-std=c99",
                    "-pedantic-errors",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-O2",
                ])
                .arg(&source)
                .arg("-o")
                .arg(&binary),
        );
        assert_eq!(execute(&mut Command::new(binary)), expected);
    }
    for optimized in [false, true] {
        let mut n = Native::new(DWORD_SNAPSHOT_C, &["dword_snapshot".into()], optimized, "");
        let out = usize::from(n.symbols["dword_output"]);
        let mut actual = Vec::new();
        for alias in [false, true] {
            for value in 0..4096u16 {
                n.cpu.memory[out..out + 16].copy_from_slice(&[0x3c, 0xa5, 0x5a, 0xc3].repeat(4));
                let source = if alias { out + 4 } else { BASE };
                n.cpu.memory[source..source + 4].copy_from_slice(&[
                    value as u8,
                    (value >> 4) as u8,
                    (value ^ 0x81) as u8,
                    (value >> 3) as u8,
                ]);
                n.call("dword_snapshot", "dword_snapshot", &[source as u32]);
                actual.extend_from_slice(&n.cpu.memory[out..out + 16]);
            }
        }
        assert_eq!(actual, expected);
    }
}

#[test]
fn dword_snapshot_rejects_volatile_unknown_destinations_and_escaped_values() {
    for body in [
        "void dword_snapshot(const volatile quad_t *p){dword_output[1]=*p;}",
        "void dword_snapshot(const quad_t *p){((volatile quad_t*)dword_output)[1]=*p;}",
        "void dword_snapshot(const quad_t *p,quad_t *q){*q=*p;}",
    ] {
        let source=format!("#include <stdint.h>\ntypedef struct {{uint8_t a,b,c,d;}} quad_t;quad_t dword_output[4];{body}");
        let p = c99::compile(&source, &[], &["dword_snapshot".into()], true).unwrap();
        check_unfused_snapshot(p, "dword_output", 4);
    }
    let mut p = c99::compile(DWORD_SNAPSHOT_C, &[], &["dword_snapshot".into()], true).unwrap();
    let mut split = p.clone();
    let f = &mut split.functions[0];
    let at=f.instructions.windows(2).position(|pair|matches!((&pair[0],&pair[1]),(Inst::Load{dst,..},Inst::Store{src,..})if dst==src)).unwrap()+1;
    f.instructions
        .splice(at..at, [Inst::Jump(999), Inst::Label(999)]);
    check_unfused_snapshot(split, "dword_output", 4);
    let f = &mut p.functions[0];
    let (at, value) = f
        .instructions
        .windows(2)
        .enumerate()
        .find_map(|(at, pair)| match (&pair[0], &pair[1]) {
            (Inst::Load { dst, .. }, Inst::Store { src, .. }) if dst == src => Some((at, *dst)),
            _ => None,
        })
        .unwrap();
    let pointer = f.values.len();
    f.values.push(ValueType::WORD);
    f.instructions.insert(
        at,
        Inst::Address {
            dst: pointer,
            address: Address::Value(value),
        },
    );
    check_unfused_snapshot(p, "dword_output", 4);
}

fn block_copy_source(size: usize) -> String {
    format!("#include <stdint.h>\ntypedef struct{{uint8_t data[{size}];}} block_t;block_t block_output[3];void block_copy(const block_t *p){{block_output[1]=*p;}}\n")
}

#[test]
fn only_hot_copy_sites_pay_for_indexing_in_size_builds() {
    let program = c99::compile(&block_copy_source(16), &[], &["block_copy".into()], true).unwrap();
    let options = c99::backend::EmitOptions {
        outline: true,
        ..Default::default()
    };
    for (selected, indexed) in [("block_copy", true), ("unrelated", false)] {
        let profile = eightbit_c::profile::Profile::train([(selected, 1)]);
        let text = c99::backend::emit_with_profile(&program, options, &profile).unwrap();
        assert_eq!(text.contains("__eb_copy_small_indexed:"), indexed);
    }
}

#[test]
fn small_constant_copy_helpers_match_handwritten_forward_bus_order_and_wrap() {
    for (size, compact) in [9usize, 12, 14, 16, 255]
        .into_iter()
        .flat_map(|size| [(size, false), (size, true)])
    {
        let extra=format!("{}\n.export __eb_src,__eb_dst,__eb_copy_small,generated_copy_probe,hand_copy_probe\ngenerated_copy_probe:\n    ldx #{size}\n    jmp __eb_copy_small\nhand_copy_probe:\n    ldx #{size}\n    jmp hand_small_copy\n",include_str!("fixtures/small_copy_handwritten_6502.s"));
        let program =
            c99::compile(&block_copy_source(size), &[], &["block_copy".into()], true).unwrap();
        let options = c99::backend::EmitOptions {
            outline: compact,
            ..Default::default()
        };
        if !compact {
            // Only a flat speed build owns the hardware stack. Its second
            // snapshot pass can fall directly through to the helper.
            let flat = c99::backend::emit_flat_with_profile(&program, options, &Default::default())
                .unwrap();
            assert_eq!(flat.matches("jsr __eb_copy_small").count(), 1);
            assert!(flat.contains(&format!("ldx #{size}\n__eb_copy_small:")));
        }
        let assembly = c99::backend::emit_with_options(&program, options).unwrap();
        let mut n = Native::assembly(program, assembly, &extra);
        let helper_bytes = if compact { 22 } else { 44 };
        assert_eq!(
            n.symbols["generated_end"] - n.symbols["__eb_copy_small"],
            helper_bytes
        );
        assert_eq!(
            n.symbols["hand_small_copy_end"] - n.symbols["hand_small_copy"],
            22
        );
        assert!(n.code <= 45 + usize::from(helper_bytes), "{}", n.code);
        let assembly = fs::read_to_string(n.directory.join("program.asm")).unwrap();
        if !compact {
            assert_eq!(n.code, 89);
            assert_eq!(assembly.matches("jsr __eb_copy_small").count(), 2);
        }
        assert!(!assembly.contains("__eb_copy:\n"));
        assert!(!assembly.contains("    sta __eb_len"));
        n.cpu.allow_user_memory(BASE as u16, 1024).unwrap();
        n.cpu.allow_user_memory(0xff00, 256).unwrap();
        n.cpu.allow_user_memory(0, 16).unwrap();
        let wrapping = (0x1_0008usize - size) as u16;
        let last = (256 - size) as u16;
        for (src, dst) in [
            (BASE as u16, BASE as u16 + 512),
            (BASE as u16 + last, BASE as u16 + 512 + last),
            (BASE as u16 + last + 1, BASE as u16 + 512),
            (BASE as u16, BASE as u16 + 512 + last + 1),
            (BASE as u16 + 253, BASE as u16 + 513),
            (BASE as u16 + 1, BASE as u16 + 1),
            (BASE as u16, BASE as u16 + 1),
            (BASE as u16 + 1, BASE as u16),
            (wrapping, BASE as u16 + 512),
            (BASE as u16, wrapping),
        ] {
            for seed in 0..16u8 {
                for entry in ["generated_copy_probe", "hand_copy_probe"] {
                    n.cpu.memory[BASE..BASE + 1024].fill(0x69);
                    n.cpu.memory[0xff00..].fill(0x96);
                    n.cpu.memory[..16].fill(0x96);
                    for byte in 0..size {
                        n.cpu.memory[usize::from(src.wrapping_add(byte as u16))] =
                            seed.wrapping_add((byte as u8).wrapping_mul(37));
                    }
                    let mut expected = n.cpu.memory.clone();
                    let mut trace = Vec::new();
                    for byte in 0..size {
                        let source = src.wrapping_add(byte as u16);
                        let target = dst.wrapping_add(byte as u16);
                        let value = expected[usize::from(source)];
                        expected[usize::from(target)] = value;
                        trace.push(MemoryAccess::Read {
                            address: source,
                            value,
                        });
                        trace.push(MemoryAccess::Write {
                            address: target,
                            value,
                        });
                    }
                    for (name, value) in [("__eb_src", src), ("__eb_dst", dst)] {
                        let address = usize::from(n.symbols[name]);
                        n.cpu.memory[address..address + 2].copy_from_slice(&value.to_le_bytes());
                    }
                    n.cpu.trace_user_memory(true);
                    n.call(entry, "block_copy", &[0]);
                    let access: Vec<_> = n
                        .cpu
                        .memory_accesses()
                        .iter()
                        .copied()
                        .filter(|event| {
                            let at = match event {
                                MemoryAccess::Read { address, .. }
                                | MemoryAccess::Write { address, .. } => usize::from(*address),
                            };
                            (BASE..BASE + 1024).contains(&at) || !(16..0xff00).contains(&at)
                        })
                        .collect();
                    assert_eq!(
                        access, trace,
                        "size{size} src{src:04x} dst{dst:04x} {entry}"
                    );
                    assert_eq!(
                        &n.cpu.memory[BASE..BASE + 1024],
                        &expected[BASE..BASE + 1024]
                    );
                    assert_eq!(&n.cpu.memory[0xff00..], &expected[0xff00..]);
                    assert_eq!(&n.cpu.memory[..16], &expected[..16]);
                    let wraps = ((usize::from(src & 255) + size) / 256)
                        + ((usize::from(dst & 255) + size) / 256);
                    // The compact and hand loops advance both pointers. The
                    // speed variant first tests each last accessed byte,
                    // then leaves both scratch words unchanged on success.
                    let fits = |p: u16| usize::from(p & 255) + size <= 256;
                    let checked = !compact && entry == "generated_copy_probe";
                    let indexed = checked && fits(src) && fits(dst);
                    let pointer_cycles = 32 * size as u64 + 12 + 4 * wraps as u64;
                    let expected_cycles = if indexed {
                        18 * size as u64 + 30
                    } else if checked {
                        pointer_cycles + if fits(src) { 19 } else { 14 }
                    } else {
                        pointer_cycles
                    };
                    assert_eq!(
                        n.cpu.last_cycles(),
                        expected_cycles,
                        "{size} {entry} compact {compact}"
                    );
                    let advance = if indexed { 0 } else { size as u16 };
                    for (name, start) in [("__eb_src", src), ("__eb_dst", dst)] {
                        let address = usize::from(n.symbols[name]);
                        assert_eq!(
                            &n.cpu.memory[address..address + 2],
                            start.wrapping_add(advance).to_le_bytes()
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn small_constant_copy_assignments_preserve_full_snapshots_and_host_results() {
    for size in [9usize, 12, 14, 16, 255] {
        let source = block_copy_source(size);
        let mut expected_host = Vec::new();
        for optimized in [false, true] {
            let mut n = Native::new(&source, &["block_copy".into()], optimized, "");
            let out = usize::from(n.symbols["block_output"]);
            let target = out + size;
            n.cpu.allow_user_memory(BASE as u16, 512).unwrap();
            for delta in [-8isize, -3, -1, 0, 1, 3, 8] {
                let input = (target as isize + delta) as usize;
                for seed in 0..32u8 {
                    n.cpu.memory[out..out + size * 3].fill(0x69);
                    for b in 0..size {
                        n.cpu.memory[input + b] = seed.wrapping_add((b as u8).wrapping_mul(37));
                    }
                    let mut expected = n.cpu.memory[out..out + size * 3].to_vec();
                    let snapshot = n.cpu.memory[input..input + size].to_vec();
                    expected[size..size * 2].copy_from_slice(&snapshot);
                    n.cpu.trace_user_memory(true);
                    n.call("block_copy", "block_copy", &[input as u32]);
                    assert_eq!(&n.cpu.memory[out..out + size * 3], expected);
                    let observed: Vec<_> = n
                        .cpu
                        .memory_accesses()
                        .iter()
                        .filter(|event| match event {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => {
                                (out..out + size * 3).contains(&usize::from(*address))
                            }
                        })
                        .collect();
                    assert_eq!(observed.len(), size * 2);
                    assert!(observed[..size]
                        .iter()
                        .all(|e| matches!(e, MemoryAccess::Read { .. })));
                    assert!(observed[size..]
                        .iter()
                        .all(|e| matches!(e, MemoryAccess::Write { .. })));
                }
            }
            let mut output = Vec::new();
            for alias in [false, true] {
                for seed in 0..32u8 {
                    n.cpu.memory[out..out + size * 3].fill(0x69);
                    let input = if alias { target } else { BASE };
                    for b in 0..size {
                        n.cpu.memory[input + b] = seed.wrapping_add((b as u8).wrapping_mul(37));
                    }
                    n.call("block_copy", "block_copy", &[input as u32]);
                    output.extend_from_slice(&n.cpu.memory[out..out + size * 3]);
                }
            }
            if !optimized {
                expected_host = output;
            } else {
                assert_eq!(output, expected_host);
            }
        }
        let directory = directory("small-copy-host");
        let file = directory.join("copy.c");
        fs::write(
            &file,
            format!(
                r#"{source}
#include <stdio.h>
int main(void){{uint8_t alias,seed;uint16_t i;block_t input;
for(alias=0;alias<2;++alias){{for(seed=0;seed<32;++seed){{
 for(i=0;i<sizeof block_output;++i)((uint8_t*)block_output)[i]=0x69;
 for(i=0;i<{size};++i)input.data[i]=(uint8_t)(seed+(uint8_t)(i*37u));
 if(alias)block_output[1]=input;
 block_copy(alias?&block_output[1]:&input);
 if(fwrite(block_output,1,sizeof block_output,stdout)!=sizeof block_output)return 1;
}}}}
return 0;
}}
"#
            ),
        )
        .unwrap();
        for compiler in compilers() {
            let binary = directory.join(&compiler);
            execute(
                Command::new(compiler)
                    .args([
                        "-std=c99",
                        "-pedantic-errors",
                        "-Wall",
                        "-Wextra",
                        "-Werror",
                        "-O2",
                    ])
                    .arg(&file)
                    .arg("-o")
                    .arg(&binary),
            );
            assert_eq!(execute(&mut Command::new(binary)), expected_host);
        }
    }
    for size in [256, 257] {
        let mut n = Native::new(&block_copy_source(size), &["block_copy".into()], true, "");
        let assembly = fs::read_to_string(n.directory.join("program.asm")).unwrap();
        assert!(assembly.contains("__eb_copy:\n"));
        assert!(!assembly.contains("__eb_copy_small"));
        n.cpu.allow_user_memory(BASE as u16, size).unwrap();
        let target = usize::from(n.symbols["block_output"]) + size;
        for seed in 0..16u8 {
            let expected: Vec<_> = (0..size)
                .map(|b| seed.wrapping_add((b as u8).wrapping_mul(37)))
                .collect();
            n.cpu.memory[BASE..BASE + size].copy_from_slice(&expected);
            n.call("block_copy", "block_copy", &[BASE as u32]);
            assert_eq!(&n.cpu.memory[target..target + size], expected);
        }
    }
}

#[test]
fn small_constant_copy_calls_return_aggregates_and_preserve_register_arguments() {
    let source = format!(
        r#"{}
static block_t relay(block_t input,uint16_t tag){{
    uint8_t i;
    for(i=0;i<14u;++i)input.data[i]=(uint8_t)(input.data[i]+(uint8_t)tag+(uint8_t)(tag>>8));
    return input;
}}
void call_blocks(const block_t *p,uint16_t tag){{
    block_output[0]=relay(*p,tag);
    block_output[1]=relay(*p,(uint16_t)(tag^0x81ffu));
}}
void zero_block(void){{block_t empty={{{{0}}}};block_output[2]=empty;}}
volatile block_t block_io[2];
void volatile_block(void){{block_io[1]=block_io[0];}}
"#,
        block_copy_source(14)
    );
    for optimized in [false, true] {
        let mut n = Native::new(
            &source,
            &[
                "call_blocks".into(),
                "zero_block".into(),
                "volatile_block".into(),
            ],
            optimized,
            "",
        );
        n.cpu.allow_user_memory(BASE as u16, 14).unwrap();
        let out = usize::from(n.symbols["block_output"]);
        let io = usize::from(n.symbols["block_io"]);
        let asm = fs::read_to_string(n.directory.join("program.asm")).unwrap();
        assert!(
            asm.contains("    stx relay__local1+1"),
            "word register argument must be received after copies\n{asm}"
        );
        for seed in 0..32u8 {
            let input: Vec<_> = (0..14).map(|b| seed.wrapping_add(b * 17)).collect();
            n.cpu.memory[BASE..BASE + 14].copy_from_slice(&input);
            for tag in [0u16, 1, 255, 256, 0x81ff, 65535] {
                n.cpu.memory[out..out + 42].fill(0x69);
                n.call("call_blocks", "call_blocks", &[BASE as u32, u32::from(tag)]);
                for (block, tag) in [tag, tag ^ 0x81ff].into_iter().enumerate() {
                    let expected: Vec<_> = input
                        .iter()
                        .map(|&b| b.wrapping_add(tag as u8).wrapping_add((tag >> 8) as u8))
                        .collect();
                    assert_eq!(
                        &n.cpu.memory[out + block * 14..out + (block + 1) * 14],
                        expected
                    );
                }
                n.call("zero_block", "zero_block", &[]);
                assert_eq!(&n.cpu.memory[out + 28..out + 42], &[0u8; 14]);
            }
            n.cpu.memory[io..io + 14].copy_from_slice(&input);
            n.cpu.memory[io + 14..io + 28].fill(0x69);
            n.cpu.trace_user_memory(true);
            n.call("volatile_block", "volatile_block", &[]);
            assert_eq!(&n.cpu.memory[io + 14..io + 28], input);
            let trace: Vec<_> = n
                .cpu
                .memory_accesses()
                .iter()
                .copied()
                .filter(|event| match event {
                    MemoryAccess::Read { address, .. } | MemoryAccess::Write { address, .. } => {
                        (io..io + 28).contains(&usize::from(*address))
                    }
                })
                .collect();
            let expected: Vec<_> = input
                .iter()
                .enumerate()
                .map(|(b, &value)| MemoryAccess::Read {
                    address: (io + b) as u16,
                    value,
                })
                .chain(
                    input
                        .iter()
                        .enumerate()
                        .map(|(b, &value)| MemoryAccess::Write {
                            address: (io + 14 + b) as u16,
                            value,
                        }),
                )
                .collect();
            assert_eq!(trace, expected);
        }
    }
}
