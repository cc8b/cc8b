//! Loaded values remain snapshots across aliasing writes, but disjoint ordinary
//! stores need not force a temporary. Hosts and handwritten native routines are
//! independent references for the generated machine code.
mod support;
use eightbit_c::c99::{self, ir::*};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
fn directory(tag: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "target/storage-snapshots-{}-{}-{tag}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&directory).unwrap();
    directory
}
fn execute(command: &mut Command) -> Vec<u8> {
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{command:?}: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}
fn field(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|v| v.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    program: Program,
    code: usize,
    directory: PathBuf,
}
impl Native {
    fn source(source: &str, optimized: bool, hand: &str) -> Self {
        let program = c99::compile(source, &[], &[], optimized).unwrap();
        Self::program(program, hand)
    }
    fn program(program: Program, hand: &str) -> Self {
        let directory = directory("native");
        let mut assembly = c99::backend::emit(&program).unwrap();
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(hand);
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let symbols: HashMap<_, _> = fs::read_to_string(binary.with_extension("lbl"))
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
        let mut cpu = Cpu::new(&fs::read(&binary).unwrap(), origin as u16);
        cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        cpu.memory[0x200..origin].fill(0);
        let initial = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + initial.len()].copy_from_slice(&initial);
        let code = usize::from(symbols["generated_end"]) - origin;
        Self {
            cpu,
            symbols,
            program,
            code,
            directory,
        }
    }
    fn call(&mut self, entry: &str, function: &str, args: &[u32]) -> u32 {
        let function_ir = self
            .program
            .functions
            .iter()
            .find(|f| f.name == function)
            .unwrap();
        assert_eq!(function_ir.params.len(), args.len());
        for (i, (&local, &value)) in function_ir.params.iter().zip(args).enumerate() {
            let address = usize::from(self.symbols[&format!("{function}__arg{i}")]);
            let size = usize::from(function_ir.locals[local].size);
            self.cpu.memory[address..address + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.symbols[entry], &[])
            .unwrap_or_else(|e| panic!("{entry}: {e}; {}", self.directory.display()));
        let size = function_ir.return_type.map_or(0, |t| usize::from(t.size));
        let address = usize::from(self.symbols[&format!("{function}__result")]);
        let mut result = [0u8; 4];
        result[..size].copy_from_slice(&self.cpu.memory[address..address + size]);
        u32::from_le_bytes(result)
    }
}
#[test]
fn private_fields_follow_only_an_unchanged_by_value_copy() {
    let source = r#"
#include <stdint.h>
typedef struct {uint8_t x,y;} Pair;
uint8_t same(Pair p) {
    Pair q = p;
    return (uint8_t)(q.x ^ q.y);
}
uint8_t changed(Pair p) {
    Pair q = p;
    p.y = (uint8_t)(p.y + 1u);
    return (uint8_t)(q.x ^ q.y ^ p.y);
}
uint8_t other(Pair p) {
    Pair q = p;
    q.x = (uint8_t)(q.x - 1u);
    return (uint8_t)(p.x ^ q.x ^ q.y);
}
uint8_t through_pointer(Pair p) {
    Pair q = p;
    Pair *a = (p.x & 1u) ? &p : &q;
    a->y = 73;
    return (uint8_t)(q.x ^ q.y);
}
uint8_t joined(Pair p) {
    Pair q = p;
    if (p.y & 1u) p.x = 32;
    return (uint8_t)(q.x ^ q.y ^ p.x);
}
"#;
    for optimized in [false, true] {
        let mut native = Native::source(source, optimized, "");
        if optimized {
            let same = native
                .program
                .functions
                .iter()
                .find(|f| f.name == "same")
                .unwrap();
            assert_eq!(same.locals.len(), 1, "{same:?}");
            assert!(!same
                .instructions
                .iter()
                .any(|i| matches!(i, Inst::Store { .. })));
        }
        for x in 0..=255u8 {
            for y in [0u8, 1, 73, 127, 128, 254, 255, x, x.wrapping_mul(97)] {
                let pair = u32::from(u16::from_le_bytes([x, y]));
                for (name, expected) in [
                    ("same", x ^ y),
                    ("changed", x ^ y ^ y.wrapping_add(1)),
                    ("other", x ^ x.wrapping_sub(1) ^ y),
                    ("through_pointer", x ^ if x & 1 != 0 { y } else { 73 }),
                    ("joined", x ^ y ^ if y & 1 != 0 { 32 } else { x }),
                ] {
                    assert_eq!(
                        native.call(name, name, &[pair]),
                        u32::from(expected),
                        "{name} {x} {y} optimized {optimized}"
                    );
                }
            }
        }
    }
}

const SOURCE: &str = r#"
#include <stdint.h>
typedef struct {uint32_t wide;uint16_t a,b;uint8_t bytes[8];} State;
State state;
uint16_t mirror;
volatile uint8_t device;
static void change_a(uint16_t value){state.a=value;}
static void change_b(uint16_t value){state.b=value;}
uint32_t probe(uint8_t op,uint16_t value){
    uint16_t old=state.a;
    uint32_t wide=state.wide;
    uint16_t local[2];
    switch(op){
    case 0:state.b=value;return old;
    case 1:state.a=value;return old;
    case 2:state.a=(uint16_t)((state.a&255u)|(uint16_t)(value<<8u));return old;
    case 3:change_b(value);return old;
    case 4:change_a(value);return old;
    case 5:if((value&1u)!=0u)state.a=value;else state.b=value;return old;
    case 6:state.b=value;state.a=value;return wide;
    case 7:device=(uint8_t)value;return (uint32_t)old+device;
    case 8:state.bytes[value&7u]=(uint8_t)value;return old;
    case 9:state.b=value;return (uint32_t)old+state.a;
    case 10:local[0]=state.a;local[1]=state.b;old=local[0];local[1]=value;return (uint32_t)old+local[1];
    case 11:mirror=value;return old;
    }
    return 0u;
}
"#;
fn cases() -> Vec<(u8, u16)> {
    let mut cases = vec![];
    for op in [0, 1, 2, 5] {
        for a in 0..=65535 {
            cases.push((op, a));
        }
    }
    for op in 0..12 {
        for a in 0..=255 {
            cases.push((op, a * 257));
        }
    }
    cases
}
fn value(a: u16) -> u16 {
    a.rotate_left(5) ^ 0x5a5a
}
fn initial(a: u16) -> Vec<u8> {
    let mut bytes = (0x80fe0000u32 | u32::from(a)).to_le_bytes().to_vec();
    bytes.extend(a.to_le_bytes());
    bytes.extend((!a).to_le_bytes());
    bytes.extend((0..8u8).map(|i| (a as u8).wrapping_add(i.wrapping_mul(37))));
    bytes.extend(0x9876u16.to_le_bytes());
    bytes.push(a as u8);
    bytes
}
fn expected(op: u8, a: u16) -> Vec<u8> {
    let mut bytes = initial(a);
    let v = value(a);
    let result = match op {
        0 | 3 => {
            bytes[6..8].copy_from_slice(&v.to_le_bytes());
            u32::from(a)
        }
        1 | 4 => {
            bytes[4..6].copy_from_slice(&v.to_le_bytes());
            u32::from(a)
        }
        2 => {
            bytes[5] = v as u8;
            u32::from(a)
        }
        5 => {
            let offset = if v & 1 != 0 { 4 } else { 6 };
            bytes[offset..offset + 2].copy_from_slice(&v.to_le_bytes());
            u32::from(a)
        }
        6 => {
            bytes[4..6].copy_from_slice(&v.to_le_bytes());
            bytes[6..8].copy_from_slice(&v.to_le_bytes());
            0x80fe0000 | u32::from(a)
        }
        7 => {
            bytes[18] = v as u8;
            u32::from(a) + u32::from(v as u8)
        }
        8 => {
            bytes[8 + usize::from(v & 7)] = v as u8;
            u32::from(a)
        }
        9 => {
            bytes[6..8].copy_from_slice(&v.to_le_bytes());
            u32::from(a) * 2
        }
        10 => u32::from(a) + u32::from(v),
        11 => {
            bytes[16..18].copy_from_slice(&v.to_le_bytes());
            u32::from(a)
        }
        _ => unreachable!(),
    };
    bytes.extend(result.to_le_bytes());
    bytes
}
#[test]
fn loop_snapshots_keep_one_volatile_read_before_each_conditional_write() {
    let source = r#"
        #include <stdint.h>
        volatile uint8_t port;
        uint8_t samples[8];
        static uint16_t capture_samples(uint8_t mask) {
            uint16_t sum = 0;
            for (uint8_t i = 0; i < 8; ++i) {
                uint8_t before = port;
                uint8_t old = samples[i];
                if (mask & 1u) port = old;
                else port = mask;
                samples[i] = before;
                sum += old;
                mask >>= 1;
            }
            return sum;
        }
        uint16_t scan(uint8_t mask) { return capture_samples(mask); }
    "#;
    let program = c99::compile(source, &[], &["scan".into()], true).unwrap();
    let mut native = Native::program(program, "");
    let address = native.symbols["port"];
    let base = usize::from(native.symbols["samples"]);
    for mask in 0..=255u8 {
        let mut bytes: [u8; 8] = std::array::from_fn(|i| mask.wrapping_add((37 * i) as u8));
        let sum = bytes.iter().map(|&v| u32::from(v)).sum::<u32>();
        native.cpu.memory[base..base + 8].copy_from_slice(&bytes);
        let mut value = !mask;
        native.cpu.memory[usize::from(address)] = value;
        let mut expected = Vec::new();
        for (i, byte) in bytes.iter_mut().enumerate() {
            expected.push(MemoryAccess::Read { address, value });
            let old = std::mem::replace(byte, value);
            value = if mask >> i & 1 != 0 { old } else { mask >> i };
            expected.push(MemoryAccess::Write { address, value });
        }
        native.cpu.trace_user_memory(true);
        assert_eq!(native.call("scan", "scan", &[u32::from(mask)]), sum);
        assert_eq!(native.cpu.memory[base..base + 8], bytes);
        let trace: Vec<_> = native
            .cpu
            .memory_accesses()
            .iter()
            .copied()
            .filter(|access| match access {
                MemoryAccess::Read { address: a, .. } | MemoryAccess::Write { address: a, .. } => {
                    *a == address
                }
            })
            .collect();
        assert_eq!(trace, expected, "mask {mask}");
    }
}

#[test]
fn native_snapshots_match_full_word_domains_and_effect_boundaries() {
    for optimized in [false, true] {
        let mut native = Native::source(SOURCE, optimized, "");
        let state = usize::from(native.symbols["state"]);
        let mirror = usize::from(native.symbols["mirror"]);
        let device = usize::from(native.symbols["device"]);
        for (op, a) in cases() {
            let start = initial(a);
            native.cpu.memory[state..state + 16].copy_from_slice(&start[..16]);
            native.cpu.memory[mirror..mirror + 2].copy_from_slice(&start[16..18]);
            native.cpu.memory[device] = start[18];
            native.cpu.trace_user_memory(op == 7);
            let result = native.call("probe", "probe", &[u32::from(op), u32::from(value(a))]);
            let mut actual = native.cpu.memory[state..state + 16].to_vec();
            actual.extend(&native.cpu.memory[mirror..mirror + 2]);
            actual.push(native.cpu.memory[device]);
            actual.extend(result.to_le_bytes());
            assert_eq!(actual, expected(op, a), "op{op} a{a} optimized{optimized}");
            if op == 7 {
                let address = device as u16;
                let value = value(a) as u8;
                let trace: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|event| match event {
                        MemoryAccess::Read { address: a, .. }
                        | MemoryAccess::Write { address: a, .. } => *a == address,
                    })
                    .collect();
                assert_eq!(
                    trace,
                    vec![
                        MemoryAccess::Write { address, value },
                        MemoryAccess::Read { address, value }
                    ]
                );
            }
        }
    }
}
#[test]
fn clang_and_gcc_match_the_independent_snapshot_results() {
    let directory = directory("host");
    let driver = r#"
#include <stdio.h>
static void word(uint16_t x){putchar(x&255u);putchar(x>>8);}
static void run(uint8_t op,uint16_t a){uint8_t i;uint32_t result;uint16_t value=(uint16_t)((uint16_t)(a<<5)|(a>>11))^0x5a5au;
state.wide=0x80fe0000ul|a;state.a=a;state.b=(uint16_t)~a;
for(i=0;i<8u;++i)state.bytes[i]=(uint8_t)(a+i*37u);
mirror=0x9876u;device=(uint8_t)a;result=probe(op,value);
word((uint16_t)state.wide);word((uint16_t)(state.wide>>16));word(state.a);word(state.b);
for(i=0;i<8u;++i)putchar(state.bytes[i]);
word(mirror);putchar(device);word((uint16_t)result);word((uint16_t)(result>>16));}
int main(void){uint32_t a;uint8_t op,i;const uint8_t full[4]={0,1,2,5};
for(i=0;i<4u;++i){for(a=0;a<65536ul;++a)run(full[i],(uint16_t)a);}
for(op=0;op<12u;++op){for(a=0;a<256ul;++a)run(op,(uint16_t)(a*257u));}
return ferror(stdout)!=0;}
"#;
    let source = directory.join("source.c");
    fs::write(&source, format!("{SOURCE}\n{driver}")).unwrap();
    let wanted: Vec<u8> = cases()
        .into_iter()
        .flat_map(|(op, a)| expected(op, a))
        .collect();
    let gcc = ["gcc-16", "gcc-15", "gcc-14", "gcc"]
        .into_iter()
        .find(|cc| {
            Command::new(cc).arg("--version").output().is_ok_and(|r| {
                r.status.success() && !String::from_utf8_lossy(&r.stdout).contains("clang")
            })
        })
        .expect("GNU GCC required");
    for compiler in ["clang", gcc] {
        for opt in ["-O0", "-O2"] {
            let executable = directory.join(format!("{compiler}{opt}"));
            execute(
                Command::new(compiler)
                    .args(["-std=c99", opt, "-Wall", "-Wextra", "-Werror"])
                    .arg(&source)
                    .arg("-o")
                    .arg(&executable),
            );
            assert_eq!(
                execute(&mut Command::new(executable)),
                wanted,
                "{compiler} {opt}"
            );
        }
    }
}

fn transfer(
    width: u16,
    source_offset: i32,
    target_offset: i32,
    source_other: bool,
    target_other: bool,
    return_snapshot: bool,
    volatile_store: bool,
) -> Program {
    let word = ValueType::WORD;
    let value = ValueType {
        size: width,
        signed: false,
    };
    let mut instructions = vec![
        Inst::Address {
            dst: 0,
            address: Address::Global(if source_other { "other" } else { "window" }.into()),
        },
        Inst::Const {
            dst: 1,
            value: source_offset as u32,
        },
        Inst::Binary {
            dst: 2,
            op: Binary::Add,
            lhs: 0,
            rhs: 1,
        },
        Inst::Load {
            dst: 3,
            address: 2,
            volatile: false,
        },
        Inst::Address {
            dst: 4,
            address: Address::Global(if target_other { "other" } else { "window" }.into()),
        },
        Inst::Const {
            dst: 5,
            value: target_offset as u32,
        },
        Inst::Binary {
            dst: 6,
            op: Binary::Add,
            lhs: 4,
            rhs: 5,
        },
        Inst::Const {
            dst: 7,
            value: 0x87654321,
        },
        Inst::Store {
            address: 6,
            src: if return_snapshot { 7 } else { 3 },
            volatile: volatile_store,
        },
        Inst::Return(return_snapshot.then_some(3)),
    ];
    // Negative offsets remain signed symbolic addends in backend facts; the
    // target arithmetic itself is still the ordinary 16-bit wrapping add.
    if source_offset < 0 {
        instructions[1] = Inst::Const {
            dst: 1,
            value: source_offset.unsigned_abs(),
        };
        instructions[2] = Inst::Binary {
            dst: 2,
            op: Binary::Sub,
            lhs: 0,
            rhs: 1,
        };
    }
    Program {
        objects: vec![
            Object {
                placement: Default::default(),
                name: "window".into(),
                data: vec![0; 16],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            },
            Object {
                placement: Default::default(),
                name: "other".into(),
                data: vec![0; 16],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            },
        ],
        functions: vec![Function {
            name: "transfer".into(),
            params: vec![],
            return_type: return_snapshot.then_some(value),
            locals: vec![],
            values: vec![word, word, word, value, word, word, word, value],
            instructions,
        }],
        roots: vec!["transfer".into()],
    }
}
#[test]
fn direct_ir_overlapping_copies_and_disjoint_writes_keep_old_values() {
    for optimized in [false, true] {
        for width in [1, 2, 4u16] {
            for return_snapshot in [false, true] {
                for target in 0..=12 {
                    let mut program =
                        transfer(width, 4, target, false, false, return_snapshot, false);
                    c99::verify::verify(&program).unwrap();
                    if optimized {
                        c99::opt::optimize(&mut program).unwrap();
                    }
                    let mut native = Native::program(program, "");
                    let base = usize::from(native.symbols["window"]);
                    for seed in 0..=255u8 {
                        let mut wanted: Vec<u8> = (0..16u8)
                            .map(|i| seed.wrapping_add(i.wrapping_mul(37)))
                            .collect();
                        native.cpu.memory[base..base + 16].copy_from_slice(&wanted);
                        let mut saved = [0u8; 4];
                        saved[..usize::from(width)]
                            .copy_from_slice(&wanted[4..4 + usize::from(width)]);
                        let written = if return_snapshot {
                            0x87654321u32.to_le_bytes()
                        } else {
                            saved
                        };
                        wanted[target as usize..target as usize + usize::from(width)]
                            .copy_from_slice(&written[..usize::from(width)]);
                        let actual = native.call("transfer", "transfer", &[]);
                        if return_snapshot {
                            assert_eq!(actual, u32::from_le_bytes(saved));
                        }
                        assert_eq!(&native.cpu.memory[base..base+16],wanted,"width{width} target{target} return{return_snapshot} seed{seed} optimized{optimized}");
                    }
                }
            }
        }
    }
}
#[test]
fn out_of_object_and_negative_addends_cannot_claim_disjoint_objects() {
    for optimized in [false, true] {
        for (source_offset, target_offset, source_other, target_other) in
            [(16, 0, false, true), (-2, 14, true, false)]
        {
            let mut program = transfer(
                2,
                source_offset,
                target_offset,
                source_other,
                target_other,
                true,
                false,
            );
            if optimized {
                c99::opt::optimize(&mut program).unwrap();
            }
            let mut native = Native::program(program, "");
            let source = usize::try_from(
                i32::from(native.symbols[if source_other { "other" } else { "window" }])
                    + source_offset,
            )
            .unwrap();
            let target = usize::from(native.symbols[if target_other { "other" } else { "window" }])
                + target_offset as usize;
            assert_eq!(source, target);
            for value in 0..=65535u32 {
                native.cpu.memory[source..source + 2]
                    .copy_from_slice(&(value as u16).to_le_bytes());
                assert_eq!(native.call("transfer", "transfer", &[]), value);
                assert_eq!(&native.cpu.memory[target..target + 2], &[0x21, 0x43]);
            }
        }
    }
}
#[test]
fn volatile_store_preserves_order_even_for_disjoint_fields() {
    for optimized in [false, true] {
        for width in [1, 2, 4u16] {
            let mut program = transfer(width, 0, 8, false, false, true, true);
            if optimized {
                c99::opt::optimize(&mut program).unwrap();
            }
            let mut native = Native::program(program, "");
            let base = usize::from(native.symbols["window"]);
            native.cpu.memory[base..base + 16].fill(0x5a);
            native.cpu.trace_user_memory(true);
            native.call("transfer", "transfer", &[]);
            let accesses: Vec<_> = native
                .cpu
                .memory_accesses()
                .iter()
                .copied()
                .filter(|event| {
                    let address = match event {
                        MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. } => usize::from(*address),
                    };
                    (base..base + 16).contains(&address)
                })
                .collect();
            let mut expected = vec![];
            for byte in 0..width {
                expected.push(MemoryAccess::Read {
                    address: (base + usize::from(byte)) as u16,
                    value: 0x5a,
                });
            }
            for byte in 0..width {
                expected.push(MemoryAccess::Write {
                    address: (base + 8 + usize::from(byte)) as u16,
                    value: 0x87654321u32.to_le_bytes()[usize::from(byte)],
                });
            }
            assert_eq!(accesses, expected);
        }
    }
}
#[test]
fn disjoint_word_copy_matches_independent_handwritten_same_abi() {
    let hand="\n.export hand,hand_end\nhand:\n lda window\n sta other\n lda window+1\n sta other+1\n rts\nhand_end:\n";
    let program = transfer(2, 0, 0, false, true, false, false);
    let mut native = Native::program(program, hand);
    assert_eq!(native.code, 13);
    assert_eq!(native.symbols["hand_end"] - native.symbols["hand"], 13);
    let source = usize::from(native.symbols["window"]);
    let target = usize::from(native.symbols["other"]);
    for value in 0..=65535u16 {
        native.cpu.memory[source..source + 2].copy_from_slice(&value.to_le_bytes());
        native.cpu.memory[target..target + 2].fill(0xa5);
        native.call("transfer", "transfer", &[]);
        assert_eq!(&native.cpu.memory[target..target + 2], &value.to_le_bytes());
        assert_eq!(native.cpu.last_cycles(), 22);
        native.cpu.memory[target..target + 2].fill(0xa5);
        native.call("hand", "transfer", &[]);
        assert_eq!(&native.cpu.memory[target..target + 2], &value.to_le_bytes());
        assert_eq!(native.cpu.last_cycles(), 22);
    }
    println!(
        "disjoint word copy: generated13B/22cycles = handwritten; {}",
        native.directory.display()
    );
}

#[test]
fn snapshot_across_disjoint_store_matches_handwritten_same_abi() {
    let hand="\n.export hand,hand_end\nhand:\n lda #$21\n sta window+2\n lda #$43\n sta window+3\n lda window\n sta transfer__result\n lda window+1\n sta transfer__result+1\n rts\nhand_end:\n";
    let mut native = Native::program(transfer(2, 0, 2, false, false, true, false), hand);
    let base = usize::from(native.symbols["window"]);
    assert_eq!(native.code, 23);
    assert_eq!(native.symbols["hand_end"] - native.symbols["hand"], 23);
    for value in 0..=65535u16 {
        native.cpu.memory[base..base + 2].copy_from_slice(&value.to_le_bytes());
        assert_eq!(native.call("transfer", "transfer", &[]), u32::from(value));
        assert_eq!(native.cpu.last_cycles(), 34);
        assert_eq!(native.call("hand", "transfer", &[]), u32::from(value));
        assert_eq!(native.cpu.last_cycles(), 34);
    }
}
#[test]
fn mutable_pointer_ids_escaped_values_and_numeric_stores_preserve_snapshots() {
    for optimized in [false, true] {
        for width in [1, 2, 4u16] {
            for variant in 0..4 {
                let mut program = transfer(width, 0, 0, false, false, true, false);
                let f = &mut program.functions[0];
                match variant {
                    0 => {
                        // Reassign the pointer ID after the load; its last definition
                        // is not an immutable fact about its earlier value.
                        f.instructions.insert(
                            8,
                            Inst::Address {
                                dst: 2,
                                address: Address::Global("window".into()),
                            },
                        );
                        f.instructions[9] = Inst::Store {
                            address: 2,
                            src: 7,
                            volatile: false,
                        };
                    }
                    1 => {
                        // Taking the loaded value's address makes it a mutable object.
                        f.instructions.insert(
                            8,
                            Inst::Address {
                                dst: 6,
                                address: Address::Value(3),
                            },
                        );
                    }
                    2 => {
                        f.instructions[6] = Inst::Const {
                            dst: 6,
                            value: 0x0200,
                        }
                    }
                    3 => {
                        f.instructions[2] = Inst::Const {
                            dst: 2,
                            value: 0x0200,
                        }
                    }
                    _ => unreachable!(),
                }
                c99::verify::verify(&program).unwrap();
                if optimized {
                    c99::opt::optimize(&mut program).unwrap();
                }
                let mut native = Native::program(program, "");
                let base = usize::from(native.symbols["window"]);
                assert_eq!(base, 0x200);
                for seed in 0..=255u8 {
                    let bytes: Vec<u8> = (0..16u8)
                        .map(|i| seed.wrapping_add(i.wrapping_mul(37)))
                        .collect();
                    native.cpu.memory[base..base + 16].copy_from_slice(&bytes);
                    let mut old = [0u8; 4];
                    old[..usize::from(width)].copy_from_slice(&bytes[..usize::from(width)]);
                    let mask = if width == 4 {
                        u32::MAX
                    } else {
                        (1u32 << (width * 8)) - 1
                    };
                    let expected = if variant == 1 {
                        0x87654321 & mask
                    } else {
                        u32::from_le_bytes(old)
                    };
                    assert_eq!(
                        native.call("transfer", "transfer", &[]),
                        expected,
                        "variant{variant} width{width} seed{seed} opt{optimized}"
                    );
                }
            }
        }
    }
}
