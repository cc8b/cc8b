//! Pointer/scratch reuse against independent byte-state expectations, ordinary
//! host C, guarded raw/optimized 6502 execution, and handwritten ABI kernels.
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
const EXTENT: usize = 1024;

const MEASURE: &str = r#"
#include <stdint.h>
void or_field(uint8_t *p) { p[32] |= 8u; }
uint16_t adjacent_fields(const uint8_t *p) { return (uint16_t)((uint16_t)p[4] + p[6]); }
"#;

const KERNELS: &str = r#"
#include <stdint.h>
static void mutate(uint8_t *p) { p[0]=(uint8_t)(p[0]+1u); p[1]=0x5au; }
static void relocate(uint8_t **slot, uint8_t *replacement) { *slot=replacement; }
typedef struct { uint8_t bytes[12]; } block_t;
static block_t transform(block_t b) { b.bytes[1] ^= 0x55u; return b; }
static block_t nested(block_t b) { return transform(b); }
uint16_t pointer_probe(uint8_t op, uint8_t *p, uint8_t *q, uint8_t n) {
    uint8_t a,b,i;
    uint8_t *saved;
    uint8_t **alias;
    uint8_t * volatile held;
    volatile uint8_t *vp;
    volatile uint8_t *vq;
    block_t block;
    switch (op) {
    case 0:
        a=p[1]; q[1]=p[2]; return (uint16_t)((uint16_t)a+p[1]);
    case 1:
        ++p; a=*p; p=q; *p ^= a; return (uint16_t)((uint16_t)p[0]+p[1]);
    case 2:
        a=p[4]; mutate(q); return (uint16_t)((uint16_t)a+p[6]);
    case 3:
        if ((n&1u)!=0u) { p=q; p[2]=3u; } else p[2]=7u;
        return (uint16_t)((uint16_t)p[0]+p[2]);
    case 4:
        while (n!=0u) { *p=(uint8_t)(*q+1u); ++p; ++q; --n; }
        return *p;
    case 5:
        vp=p; vq=q; a=vp[4]; vq[5]=(uint8_t)(a+1u);
        b=vp[4]; vp[4]=(uint8_t)(b|8u); return (uint16_t)((uint16_t)a+b);
    case 6:
        saved=p; relocate(&saved,q); saved[1]=0x9cu;
        return (uint16_t)((uint16_t)p[1]+saved[1]);
    case 7:
        p[255] ^= 3u; p[256]=(uint8_t)(p[256]+5u);
        return (uint16_t)((uint16_t)p[255] | ((uint16_t)p[256]<<8));
    case 8:
        *(uint16_t *)p=0x1234u; *q=0xabu; return *(uint16_t *)p;
    case 9:
        for (i=0u;i<12u;++i) block.bytes[i]=p[i];
        block=nested(block);
        for (i=0u;i<12u;++i) q[i]=block.bytes[i];
        return (uint16_t)((uint16_t)p[1]+q[1]);
    case 10:
        saved=p; alias=&saved; a=saved[0]; *alias=q;
        return (uint16_t)((uint16_t)a+saved[0]);
    case 11:
        held=p; a=held[3]; held=q; b=held[3];
        return (uint16_t)((uint16_t)a+b);
    }
    return 0u;
}
uint16_t read_word(const uint16_t *p) { return *p; }
void write_word(uint16_t *p, uint16_t value) { *p=value; }
"#;

#[derive(Clone)]
struct Abi {
    arguments: Vec<usize>,
    result: usize,
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    abi: HashMap<String, Abi>,
    directory: PathBuf,
}
fn number_field(manifest: &str, name: &str) -> usize {
    manifest
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|n| n.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
fn directory(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "pointer-reuse-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&path).unwrap();
    path
}
fn execute(command: &mut Command) -> Vec<u8> {
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{command:?}: {}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}
impl Native {
    fn new(source: &str, optimized: bool, extra: &str) -> Self {
        let program = c99::compile(source, &[], &[], optimized).unwrap();
        let assembly = c99::backend::emit(&program).unwrap();
        let native = Self::assembly(program, assembly, extra);
        fs::write(native.directory.join("source.c"), source).unwrap();
        native
    }
    fn assembly(program: Program, mut assembly: String, extra: &str) -> Self {
        let directory = directory("native");
        // Export the compiler-assigned local solely for an independent memory
        // trace. This does not change its address, storage, or generated code.
        if let Some(function) = program.functions.iter().find(|f| f.name == "pointer_probe") {
            let held = function
                .locals
                .iter()
                .position(|local| local.name == "held")
                .unwrap();
            assert_eq!(function.locals[held].size, 2);
            assembly.push_str(&format!(
                "\n.export test_volatile_held\ntest_volatile_held = pointer_probe__local{held}\n"
            ));
        }
        let abi = program
            .functions
            .iter()
            .map(|f| {
                (
                    f.name.clone(),
                    Abi {
                        arguments: f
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
        let origin = number_field(&manifest, "rom_origin");
        let symbols = fs::read_to_string(binary.with_extension("lbl"))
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
        let image = fs::read(&binary).unwrap();
        assert!(origin + image.len() < BASE);
        let mut cpu = Cpu::new(&image, origin as u16);
        cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        cpu.memory[0x200..origin].fill(0);
        let data = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        cpu.allow_user_memory(BASE as u16, EXTENT).unwrap();
        cpu.allow_user_memory(0xfffe, 2).unwrap();
        cpu.allow_user_memory(0, 2).unwrap();
        Self {
            cpu,
            symbols,
            abi,
            directory,
        }
    }
    fn call_as(&mut self, entry: &str, name: &str, args: &[u32]) -> u32 {
        let abi = &self.abi[name];
        assert_eq!(args.len(), abi.arguments.len());
        let mut snapshots = Vec::new();
        for (i, (&value, &size)) in args.iter().zip(&abi.arguments).enumerate() {
            let address = usize::from(self.symbols[&format!("{name}__arg{i}")]);
            let bytes = value.to_le_bytes()[..size].to_vec();
            self.cpu.memory[address..address + size].copy_from_slice(&bytes);
            snapshots.push((address, bytes));
        }
        self.cpu
            .call(self.symbols[entry], &[])
            .unwrap_or_else(|e| panic!("{entry}: {e}; {}", self.directory.display()));
        // C parameters themselves may change, so only handwritten routines
        // promise to preserve these ABI slots.
        if entry.starts_with("hand_") {
            for (address, bytes) in snapshots {
                assert_eq!(&self.cpu.memory[address..address + bytes.len()], bytes);
            }
        }
        if abi.result == 0 {
            return 0;
        }
        let address = usize::from(self.symbols[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..abi.result].copy_from_slice(&self.cpu.memory[address..address + abi.result]);
        u32::from_le_bytes(bytes)
    }
    fn call(&mut self, name: &str, args: &[u32]) -> u32 {
        self.call_as(name, name, args)
    }
}

#[derive(Clone, Copy, Debug)]
struct Case {
    op: u8,
    p: usize,
    q: usize,
    n: u8,
    seed: u8,
}
fn cases() -> Vec<Case> {
    let mut result = Vec::new();
    for op in 0..12 {
        for seed in [0, 1, 127, 255] {
            for (p, q) in [(0, 0), (0, 1), (2, 0), (254, 255), (255, 254), (256, 256)] {
                if op == 8 && p % 2 != 0 {
                    continue;
                }
                for n in [0, 1, 2, 7] {
                    result.push(Case { op, p, q, n, seed });
                }
            }
        }
    }
    result
}
fn initial(seed: u8) -> Vec<u8> {
    (0..EXTENT)
        .map(|i| (i as u8).wrapping_mul(37).wrapping_add(seed))
        .collect()
}
fn expected(case: Case) -> (Vec<u8>, u16, Vec<MemoryAccess>) {
    let Case { op, p, q, n, seed } = case;
    let mut data = initial(seed);
    let mut trace = Vec::new();
    let sum = |a: u8, b: u8| u16::from(a) + u16::from(b);
    let result = match op {
        0 => {
            let before = data[p + 1];
            data[q + 1] = data[p + 2];
            sum(before, data[p + 1])
        }
        1 => {
            let before = data[p + 1];
            data[q] ^= before;
            sum(data[q], data[q + 1])
        }
        2 => {
            let before = data[p + 4];
            data[q] = data[q].wrapping_add(1);
            data[q + 1] = 0x5a;
            sum(before, data[p + 6])
        }
        3 => {
            let at = if n & 1 != 0 { q } else { p };
            data[at + 2] = if n & 1 != 0 { 3 } else { 7 };
            sum(data[at], data[at + 2])
        }
        4 => {
            for i in 0..usize::from(n) {
                data[p + i] = data[q + i].wrapping_add(1);
            }
            u16::from(data[p + usize::from(n)])
        }
        5 => {
            let a = data[p + 4];
            trace.push(MemoryAccess::Read {
                address: (BASE + p + 4) as u16,
                value: a,
            });
            data[q + 5] = a.wrapping_add(1);
            trace.push(MemoryAccess::Write {
                address: (BASE + q + 5) as u16,
                value: data[q + 5],
            });
            let b = data[p + 4];
            trace.push(MemoryAccess::Read {
                address: (BASE + p + 4) as u16,
                value: b,
            });
            data[p + 4] = b | 8;
            trace.push(MemoryAccess::Write {
                address: (BASE + p + 4) as u16,
                value: data[p + 4],
            });
            sum(a, b)
        }
        6 => {
            data[q + 1] = 0x9c;
            sum(data[p + 1], data[q + 1])
        }
        7 => {
            data[p + 255] ^= 3;
            data[p + 256] = data[p + 256].wrapping_add(5);
            u16::from_le_bytes([data[p + 255], data[p + 256]])
        }
        8 => {
            data[p] = 0x34;
            data[p + 1] = 0x12;
            data[q] = 0xab;
            u16::from_le_bytes([data[p], data[p + 1]])
        }
        9 => {
            let mut block = data[p..p + 12].to_vec();
            block[1] ^= 0x55;
            data[q..q + 12].copy_from_slice(&block);
            sum(data[p + 1], data[q + 1])
        }
        10 => sum(data[p], data[q]),
        11 => sum(data[p + 3], data[q + 3]),
        _ => unreachable!(),
    };
    (data, result, trace)
}

#[test]
fn native_pointer_reuse_preserves_aliases_control_flow_calls_and_volatile_order() {
    let cases = cases();
    for optimized in [false, true] {
        let mut native = Native::new(KERNELS, optimized, "");
        for &case in &cases {
            let (data, result, trace) = expected(case);
            native.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&initial(case.seed));
            native.cpu.trace_user_memory(case.op == 5 || case.op == 11);
            assert_eq!(
                native.call(
                    "pointer_probe",
                    &[
                        u32::from(case.op),
                        (BASE + case.p) as u32,
                        (BASE + case.q) as u32,
                        u32::from(case.n)
                    ]
                ),
                u32::from(result),
                "optimized={optimized}, {case:?}"
            );
            assert_eq!(
                &native.cpu.memory[BASE..BASE + EXTENT],
                data,
                "optimized={optimized}, {case:?}"
            );
            if case.op == 5 {
                let accesses: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|a| {
                        let address = match a {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => *address,
                        };
                        (BASE..BASE + EXTENT).contains(&usize::from(address))
                    })
                    .collect();
                assert_eq!(accesses, trace, "optimized={optimized}, {case:?}");
            }
            if case.op == 11 {
                let held = native.symbols["test_volatile_held"];
                let accesses: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|access| {
                        let address = match access {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => *address,
                        };
                        address == held || address == held + 1
                    })
                    .collect();
                let mut wanted = Vec::new();
                for pointer in [(BASE + case.p) as u16, (BASE + case.q) as u16] {
                    let bytes = pointer.to_le_bytes();
                    for (byte, value) in bytes.into_iter().enumerate() {
                        wanted.push(MemoryAccess::Write {
                            address: held + byte as u16,
                            value,
                        });
                    }
                    for (byte, value) in bytes.into_iter().enumerate() {
                        wanted.push(MemoryAccess::Read {
                            address: held + byte as u16,
                            value,
                        });
                    }
                }
                assert_eq!(
                    accesses, wanted,
                    "volatile pointer source: optimized={optimized}, {case:?}"
                );
            }
        }
        eprintln!(
            "Pointer semantics: {} records, optimized={optimized}; {}",
            cases.len(),
            native.directory.display()
        );
    }
}

#[test]
fn native_words_wrap_at_page_and_address_space_edges() {
    for optimized in [false, true] {
        let mut native = Native::new(KERNELS, optimized, "");
        for pointer in [0x8000u16, 0x80ff, 0x81ff, 0xfffe, 0xffff] {
            let next = pointer.wrapping_add(1);
            for value in [0u16, 1, 0x00ff, 0x0100, 0x52b6, 0xffff] {
                native.cpu.memory[usize::from(pointer)] = value as u8;
                native.cpu.memory[usize::from(next)] = (value >> 8) as u8;
                assert_eq!(
                    native.call("read_word", &[u32::from(pointer)]),
                    u32::from(value)
                );
                native.call("write_word", &[u32::from(pointer), u32::from(!value)]);
                assert_eq!(native.cpu.memory[usize::from(pointer)], (!value) as u8);
                assert_eq!(native.cpu.memory[usize::from(next)], ((!value) >> 8) as u8);
            }
        }
    }
}

fn gnu_gcc() -> &'static str {
    ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|name| {
            Command::new(name).arg("--version").output().is_ok_and(|v| {
                v.status.success()
                    && !String::from_utf8_lossy(&v.stdout)
                        .to_lowercase()
                        .contains("clang")
            })
        })
        .expect("pointer comparison requires GNU GCC alongside Clang")
}

#[test]
fn ordinary_clang_and_gcc_match_independent_pointer_state_expectations() {
    let directory = directory("host");
    let source = directory.join("host.c");
    fs::write(
        &source,
        format!(
            r#"{KERNELS}
#include <stdio.h>
#include <stdlib.h>
int main(void) {{
    uint8_t *arena=malloc(1024u);
    uint8_t input[7],output[2],failed;
    uint16_t i,p,q,result;
    if(arena==NULL) return 3;
    while (fread(input,1u,7u,stdin)==7u) {{
        for(i=0u;i<1024u;++i) arena[i]=(uint8_t)(i*37u+input[6]);
        p=(uint16_t)((uint16_t)input[1]|((uint16_t)input[2]<<8));
        q=(uint16_t)((uint16_t)input[3]|((uint16_t)input[4]<<8));
        result=pointer_probe(input[0],&arena[p],&arena[q],input[5]);
        output[0]=(uint8_t)result;output[1]=(uint8_t)(result>>8);
        if(fwrite(output,1u,2u,stdout)!=2u||fwrite(arena,1u,1024u,stdout)!=1024u) {{
            free(arena); return 2;
        }}
    }}
    failed=ferror(stdin)!=0;
    free(arena);
    return failed;
}}
"#
        ),
    )
    .unwrap();
    let mut input = Vec::new();
    let mut wanted = Vec::new();
    let cases = cases();
    for &case in &cases {
        input.extend([
            case.op,
            case.p as u8,
            (case.p >> 8) as u8,
            case.q as u8,
            (case.q >> 8) as u8,
            case.n,
            case.seed,
        ]);
        let (bytes, result, _) = expected(case);
        wanted.extend(result.to_le_bytes());
        wanted.extend(bytes);
    }
    let input_path = directory.join("input.bin");
    fs::write(&input_path, input).unwrap();
    let gcc = gnu_gcc();
    let mut report = String::new();
    for compiler in ["clang", gcc] {
        report.push_str(&String::from_utf8_lossy(&execute(
            Command::new(compiler).arg("--version"),
        )));
        let binary = directory.join(compiler);
        execute(
            Command::new(compiler)
                .args([
                    "-std=c99",
                    "-O2",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-pedantic",
                ])
                .arg(&source)
                .arg("-o")
                .arg(&binary),
        );
        let actual = execute(Command::new(binary).stdin(fs::File::open(&input_path).unwrap()));
        assert_eq!(actual.len(), wanted.len());
        for (index, (a, b)) in actual
            .chunks_exact(EXTENT + 2)
            .zip(wanted.chunks_exact(EXTENT + 2))
            .enumerate()
        {
            assert_eq!(a, b, "{compiler}: {:?}", cases[index]);
        }
        report.push_str(&format!(
            "{compiler}: {} pointer records matched\n",
            cases.len()
        ));
    }
    fs::write(directory.join("host.log"), &report).unwrap();
    eprintln!("{report}Artifacts: {}", directory.display());
}

#[test]
fn handwritten_field_kernels_report_same_abi_size_and_cycle_costs() {
    let hand = include_str!("fixtures/pointer_reuse_handwritten_6502.s");
    let mut report = String::from("kernel,variant,pointer,code_bytes,cycles\n");
    for optimized in [false, true] {
        let mut native = Native::new(MEASURE, optimized, hand);
        let program = c99::compile(MEASURE, &[], &[], optimized).unwrap();
        let configured = std::env::var_os("EIGHTBIT_POINTER_BASELINE_COMPILER");
        let mut baseline = configured.map(|compiler| {
            let source = native.directory.join("baseline.c");
            let output = native.directory.join("baseline.s");
            fs::write(&source, MEASURE).unwrap();
            let mut command = Command::new(compiler);
            command.arg("--whole-program");
            if !optimized {
                command.arg("--no-opt");
            }
            execute(command.arg(&source).arg(&output));
            Native::assembly(program, fs::read_to_string(output).unwrap(), "")
        });
        for (name, hand_name, end, hand_size) in [
            ("or_field", "hand_or_field", "adjacent_fields", 19u16),
            (
                "adjacent_fields",
                "hand_adjacent_fields",
                "generated_end",
                30u16,
            ),
        ] {
            let size = native.symbols[end] - native.symbols[name];
            assert_eq!(
                native.symbols[&format!("{hand_name}_end")] - native.symbols[hand_name],
                hand_size
            );
            for pointer in [0x8000usize, 0x80df, 0x80fa, 0x80ff] {
                let mut wanted = initial(17);
                let offset = pointer - BASE;
                let result = if name == "or_field" {
                    wanted[offset + 32] |= 8;
                    0
                } else {
                    u32::from(wanted[offset + 4]) + u32::from(wanted[offset + 6])
                };
                let mut current_cycles = 0;
                for (entry, variant) in [
                    (name, if optimized { "optimized" } else { "raw" }),
                    (hand_name, "handwritten"),
                ] {
                    native.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&initial(17));
                    assert_eq!(native.call_as(entry, name, &[pointer as u32]), result);
                    assert_eq!(&native.cpu.memory[BASE..BASE + EXTENT], wanted);
                    if entry == name {
                        current_cycles = native.cpu.last_cycles();
                    }
                    let bytes = if entry == name { size } else { hand_size };
                    report.push_str(&format!(
                        "{name},{variant},{pointer:04x},{bytes},{}\n",
                        native.cpu.last_cycles()
                    ));
                }
                if let Some(old) = &mut baseline {
                    old.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&initial(17));
                    assert_eq!(old.call(name, &[pointer as u32]), result);
                    assert_eq!(&old.cpu.memory[BASE..BASE + EXTENT], wanted);
                    let bytes = old.symbols[end] - old.symbols[name];
                    assert!(size < bytes, "{name} must reduce baseline code size");
                    assert!(
                        current_cycles < old.cpu.last_cycles(),
                        "{name} must reduce baseline cycles"
                    );
                    let variant = if optimized {
                        "baseline_optimized"
                    } else {
                        "baseline_raw"
                    };
                    report.push_str(&format!(
                        "{name},{variant},{pointer:04x},{bytes},{}\n",
                        old.cpu.last_cycles()
                    ));
                }
            }
        }
    }
    let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/pointer-reuse-costs.csv");
    fs::write(&output, &report).unwrap();
    eprintln!("{report}Costs: {}", output.display());
}

const GLOBAL_FIELDS: &str = r#"
#include <cc8b.h>
uint8_t field_data[512], field_other[512];
static void global_fields(uint8_t *p, uint8_t value) {
    if(value == 0u) return;
    p[0]=value; p[1]=value; p[2]=value; p[3]=value;
    p[4]=value; p[5]=value; p[6]=value; p[7]=value;
}
void field_a(uint8_t value) { global_fields(field_data+248u,value); }
void field_b(uint8_t value) { global_fields(field_other+255u,value); }
static void global_mix(uint8_t *p,uint8_t *q,uint8_t value) {
    if(value == 0u) return;
    p[0]=value; q[0]=(uint8_t)(value+3u);
    p[1]=(uint8_t)(p[0]+q[0]); q[1]=(uint8_t)(p[0]^q[0]);
    p[2]=(uint8_t)(p[1]+q[1]);
}
void field_mix(uint8_t mode,uint8_t value) {
    switch(mode) {
    case 0u: global_mix(field_data+248u,field_data+248u,value);break;
    case 1u: global_mix(field_data+248u,field_data+249u,value);break;
    case 2u: global_mix(field_data+255u,field_data+254u,value);break;
    default:global_mix(field_data+255u,field_other+255u,value);break;
    }
}
"#;

#[test]
fn bounded_global_pointer_reuse_matches_handwritten_and_aliasing_hosts() {
    let hand = include_str!("fixtures/global_pointer_handwritten_6502.s");
    let mut costs = String::from("variant,code_bytes,value,pointer,cycles_including_thunk\n");
    let mut host_expected = Vec::new();
    let roots = ["field_a".into(), "field_b".into(), "field_mix".into()];
    for optimized in [false, true] {
        let program = c99::compile(GLOBAL_FIELDS, &[], &roots, optimized).unwrap();
        let assembly = c99::backend::emit(&program).unwrap();
        let mut native = Native::assembly(program, assembly, hand);
        let data = usize::from(native.symbols["field_data"]);
        let other = usize::from(native.symbols["field_other"]);
        let bytes = native.symbols["field_a"] - native.symbols["global_fields"];
        let hand_bytes =
            native.symbols["hand_global_fields_end"] - native.symbols["hand_global_fields"];
        assert_eq!(hand_bytes, 40);
        let mut baseline =
            std::env::var_os("EIGHTBIT_GLOBAL_POINTER_BASELINE_COMPILER").map(|compiler| {
                let source = native.directory.join("global-fields.c");
                let asm = native.directory.join("global-fields-before.s");
                fs::write(&source, GLOBAL_FIELDS).unwrap();
                let mut cmd = Command::new(compiler);
                cmd.arg("--whole-program");
                for root in &roots {
                    cmd.arg("--entry").arg(root);
                }
                if !optimized {
                    cmd.arg("--no-opt");
                }
                execute(cmd.arg(&source).arg(&asm));
                let program = c99::compile(GLOBAL_FIELDS, &[], &roots, optimized).unwrap();
                Native::assembly(program, fs::read_to_string(asm).unwrap(), hand)
            });
        for (pointer_index, pointer) in [data + 248, other + 255].into_iter().enumerate() {
            for value in 0..=255u32 {
                let mut cycles = 0;
                for (entry, variant) in [
                    ("test_global_fields", "generated"),
                    ("test_hand_global_fields", "handwritten"),
                ] {
                    native.cpu.memory[data..data + 512].fill(0x5a);
                    native.cpu.memory[other..other + 512].fill(0x5a);
                    native.cpu.trace_user_memory(true);
                    native.call_as(entry, "global_fields", &[pointer as u32, value]);
                    let mut wanted = vec![0x5a; 1024];
                    let offset = if pointer_index == 0 { 248 } else { 512 + 255 };
                    if value != 0 {
                        wanted[offset..offset + 8].fill(value as u8);
                    }
                    assert_eq!(&native.cpu.memory[data..data + 512], &wanted[..512]);
                    assert_eq!(&native.cpu.memory[other..other + 512], &wanted[512..]);
                    let writes: Vec<_> = native
                        .cpu
                        .memory_accesses()
                        .iter()
                        .filter_map(|access| {
                            if let MemoryAccess::Write { address, value } = access {
                                let a = usize::from(*address);
                                ((data..data + 512).contains(&a)
                                    || (other..other + 512).contains(&a))
                                .then_some((*address, *value))
                            } else {
                                None
                            }
                        })
                        .collect();
                    let expected: Vec<_> = if value == 0 {
                        vec![]
                    } else {
                        (0..8)
                            .map(|i| ((pointer + i) as u16, value as u8))
                            .collect()
                    };
                    assert_eq!(writes, expected);
                    if entry == "test_global_fields" {
                        cycles = native.cpu.last_cycles();
                    }
                    if value <= 1 {
                        costs += &format!(
                            "{variant}_{optimized},{},{value},{pointer:04x},{}\n",
                            if entry == "test_global_fields" {
                                bytes
                            } else {
                                hand_bytes
                            },
                            native.cpu.last_cycles()
                        );
                    }
                }
                if let Some(old) = &mut baseline {
                    let old_data = usize::from(
                        old.symbols[if pointer_index == 0 {
                            "field_data"
                        } else {
                            "field_other"
                        }],
                    );
                    let old_pointer = old_data + if pointer_index == 0 { 248 } else { 255 };
                    old.call_as(
                        "test_global_fields",
                        "global_fields",
                        &[old_pointer as u32, value],
                    );
                    if value != 0 {
                        assert_eq!(
                            &old.cpu.memory[old_pointer..old_pointer + 8],
                            &[value as u8; 8]
                        );
                        if optimized {
                            assert!(
                                cycles < old.cpu.last_cycles(),
                                "bounded writes must reduce native cycles"
                            );
                            assert!(bytes < old.symbols["field_a"] - old.symbols["global_fields"]);
                        }
                    }
                    if value <= 1 {
                        costs += &format!(
                            "baseline_{optimized},{},{value},{old_pointer:04x},{}\n",
                            old.symbols["field_a"] - old.symbols["global_fields"],
                            old.cpu.last_cycles()
                        );
                    }
                }
            }
        }
        for mode in 0..4u32 {
            for value in 0..=255u32 {
                native.cpu.memory[data..data + 512].fill(0x5a);
                native.cpu.memory[other..other + 512].fill(0x5a);
                let mut wanted = vec![0x5a; 1024];
                let (p, q) = match mode {
                    0 => (248, 248),
                    1 => (248, 249),
                    2 => (255, 254),
                    _ => (255, 767),
                };
                if value != 0 {
                    wanted[p] = value as u8;
                    wanted[q] = (value as u8).wrapping_add(3);
                    wanted[p + 1] = wanted[p].wrapping_add(wanted[q]);
                    wanted[q + 1] = wanted[p] ^ wanted[q];
                    wanted[p + 2] = wanted[p + 1].wrapping_add(wanted[q + 1]);
                }
                native.call("field_mix", &[mode, value]);
                assert_eq!(&native.cpu.memory[data..data + 512], &wanted[..512]);
                assert_eq!(&native.cpu.memory[other..other + 512], &wanted[512..]);
                if optimized {
                    host_expected.extend_from_slice(&wanted);
                }
            }
        }
        if optimized {
            let source = native.directory.join("host-global-fields.c");
            fs::write(
                &source,
                format!(
                    r#"{GLOBAL_FIELDS}
#include <stdio.h>
int main(void) {{
    for(uint16_t mode=0;mode<4;++mode) {{
        for(uint16_t value=0;value<256;++value) {{
            for(uint16_t i=0;i<512;++i){{field_data[i]=0x5a;field_other[i]=0x5a;}}
            field_mix((uint8_t)mode,(uint8_t)value);
            for(uint16_t i=0;i<512;++i)putchar(field_data[i]);
            for(uint16_t i=0;i<512;++i)putchar(field_other[i]);
        }}
    }}
    return 0;
}}
"#
                ),
            )
            .unwrap();
            for compiler in ["clang", gnu_gcc()] {
                let output = native.directory.join(compiler);
                execute(
                    Command::new(compiler)
                        .args([
                            "-std=c99",
                            "-O2",
                            "-Wall",
                            "-Wextra",
                            "-Werror",
                            "-pedantic",
                            "-I",
                        ])
                        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
                        .arg(&source)
                        .arg("-o")
                        .arg(&output),
                );
                assert_eq!(
                    execute(&mut Command::new(output)),
                    host_expected,
                    "{compiler}"
                );
            }
        }
    }
    fs::write(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/global-pointer-costs.csv"),
        &costs,
    )
    .unwrap();
    eprintln!("{costs}");
}

#[test]
fn bounded_global_stores_preserve_multiwidth_captures_and_mutation_snapshots() {
    const SOURCE: &str = include_str!("fixtures/global_capture.c");
    let mut host_expected = Vec::new();
    for optimized in [false, true] {
        let program = c99::compile(SOURCE, &[], &["capture_entry".into()], optimized).unwrap();
        let assembly = c99::backend::emit(&program).unwrap();
        let mut native = Native::assembly(program, assembly, "");
        let bytes = usize::from(native.symbols["captured_bytes"]);
        let global = usize::from(native.symbols["captured_global"]);
        for family in 0..3 {
            for n in 0..=255u32 {
                let value = match family {
                    0 => n * 0x01010101,
                    1 => 0xffff0000 | n,
                    _ => 0x7fffff00 | n,
                };
                for mode in 0..6 {
                    native.cpu.memory[bytes..bytes + 16].fill(0x5a);
                    let mut wanted = [0x5a; 16];
                    let mut wanted_global = value;
                    let expected = match mode {
                        0 => {
                            wanted[3] = value as u8;
                            wanted[4] = (value as u8).wrapping_add(1);
                            value & 255
                        }
                        1 => {
                            wanted[3..5].copy_from_slice(&(value as u16).to_le_bytes());
                            wanted[5] = (value as u8).wrapping_add(1);
                            value & 65535
                        }
                        2 => {
                            wanted[3..7].copy_from_slice(&value.to_le_bytes());
                            value
                        }
                        3 | 4 => {
                            let changed = if mode == 3 {
                                value.wrapping_add(0x00010101)
                            } else {
                                value ^ 0x81fe7f01
                            };
                            wanted[3] = value as u8;
                            wanted[4] = changed as u8;
                            value ^ changed
                        }
                        _ => {
                            wanted_global = (value & 0xffffff00) | 0x96;
                            wanted_global ^= 0x5a00;
                            value ^ wanted_global
                        }
                    };
                    assert_eq!(
                        native.call("capture_entry", &[mode, value]),
                        expected,
                        "optimized={optimized}, mode={mode}, value={value:08x}"
                    );
                    assert_eq!(&native.cpu.memory[bytes..bytes + 16], &wanted);
                    assert_eq!(
                        &native.cpu.memory[global..global + 4],
                        &wanted_global.to_le_bytes()
                    );
                    if optimized {
                        host_expected.extend_from_slice(&expected.to_le_bytes());
                        host_expected.extend_from_slice(&wanted);
                        host_expected.extend_from_slice(&wanted_global.to_le_bytes());
                    }
                }
            }
        }
        if optimized {
            let source = native.directory.join("host-capture.c");
            fs::write(
                &source,
                format!(
                    r#"{SOURCE}
#include <stdio.h>
int main(void) {{
    for(uint8_t family=0u;family<3u;++family) {{
        for(uint16_t n=0u;n<256u;++n) {{
            uint32_t value=family==0u ? (uint32_t)n*0x01010101u :
                           (family==1u ? 0xffff0000u : 0x7fffff00u) | n;
            for(uint8_t mode=0u;mode<6u;++mode) {{
                for(uint8_t i=0u;i<16u;++i) captured_bytes[i]=0x5au;
                uint32_t result=capture_entry(mode,value);
                for(uint8_t i=0u;i<4u;++i) putchar((uint8_t)(result>>(i*8u)));
                for(uint8_t i=0u;i<16u;++i) putchar(captured_bytes[i]);
                for(uint8_t i=0u;i<4u;++i) putchar((uint8_t)(captured_global>>(i*8u)));
            }}
        }}
    }}
    return 0;
}}
"#
                ),
            )
            .unwrap();
            for compiler in ["clang", gnu_gcc()] {
                let output = native.directory.join(format!("capture-{compiler}"));
                execute(
                    Command::new(compiler)
                        .args([
                            "-std=c99",
                            "-O2",
                            "-Wall",
                            "-Wextra",
                            "-Werror",
                            "-pedantic",
                            "-I",
                        ])
                        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
                        .arg(&source)
                        .arg("-o")
                        .arg(&output),
                );
                assert_eq!(
                    execute(&mut Command::new(output)),
                    host_expected,
                    "{compiler}"
                );
            }
        }
    }
}

#[test]
fn contextual_global_calls_match_aliasing_hand_code_and_host_snapshots() {
    const SOURCE: &str = include_str!("fixtures/global_calls.c");
    // This fixture enters a private function directly. Its contiguous
    // slots use either a full p or an offset into call_data. The second
    // pointer can target two objects and must always stay a word.
    fn image(program: Program, assembly: String) -> Native {
        let hand = include_str!("fixtures/global_calls_handwritten_6502.s");
        let mut native = Native::assembly(program, assembly, hand);
        let layout = &native.symbols;
        let width = layout["call_middle__arg1"] - layout["call_middle__arg0"];
        assert!(matches!(width, 1 | 2));
        assert_eq!(layout["call_middle__arg2"] - layout["call_middle__arg1"], 2);
        native.abi.get_mut("call_middle").unwrap().arguments[0] = usize::from(width);
        let hand_bytes = layout["hand_call_middle_end"] - layout["hand_call_middle"];
        assert_eq!(hand_bytes, if width == 1 { 74 } else { 70 });
        native
    }

    fn invoke(native: &mut Native, entry: &str, p: usize, q: usize, value: u32) {
        let first = if native.abi["call_middle"].arguments[0] == 1 {
            let offset = p - usize::from(native.symbols["call_data"]) - 248;
            u8::try_from(offset).unwrap().into()
        } else {
            p as u32
        };
        native.call_as(entry, "call_middle", &[first, q as u32, value]);
    }

    let roots = ["call_entry".into(), "call_adversarial".into()];
    let mut costs = String::from(
        "variant,optimized,complete_call_subtree_bytes,value,alias,cycles_including_thunk\n",
    );
    for optimized in [false, true] {
        let program = c99::compile(SOURCE, &[], &roots, optimized).unwrap();
        assert!(program.functions.iter().any(|f| f.name == "call_middle"));
        assert!(program.functions.iter().any(|f| f.name == "call_leaf"));
        let assembly = c99::backend::emit(&program).unwrap();
        let mut native = image(program, assembly);
        let data = usize::from(native.symbols["call_data"]);
        let other = usize::from(native.symbols["call_other"]);
        let wide = usize::from(native.symbols["call_wide"]);
        let latch = usize::from(native.symbols["call_latch"]);
        let bytes = native.symbols["call_entry"] - native.symbols["call_leaf"];
        let hand_bytes =
            native.symbols["hand_call_middle_end"] - native.symbols["hand_call_middle"];
        let mut baseline =
            std::env::var_os("EIGHTBIT_CALL_POINTER_BASELINE_COMPILER").map(|compiler| {
                let source = native.directory.join("calls.c");
                let asm = native.directory.join("calls-before.s");
                fs::write(&source, SOURCE).unwrap();
                let mut cmd = Command::new(compiler);
                cmd.arg("--whole-program");
                for root in &roots {
                    cmd.arg("--entry").arg(root);
                }
                if !optimized {
                    cmd.arg("--no-opt");
                }
                execute(cmd.arg(&source).arg(&asm));
                let program = c99::compile(SOURCE, &[], &roots, optimized).unwrap();
                image(program, fs::read_to_string(asm).unwrap())
            });
        for seed in [0, 1, 127, 255] {
            for mode in 0..4u32 {
                let (p, q) = match mode {
                    0 => (248, 248),
                    1 => (248, 249),
                    2 => (255, 254),
                    _ => (255, 767),
                };
                let pointer = |offset: usize| {
                    if offset < 512 {
                        data + offset
                    } else {
                        other + offset - 512
                    }
                };
                for value in 0..=255u32 {
                    let before = initial(seed);
                    let mut wanted = before.clone();
                    let mut writes = Vec::new();
                    if value != 0 {
                        let mut put = |offset: usize, v: u8| {
                            wanted[offset] = v;
                            writes.push((pointer(offset) as u16, v));
                        };
                        put(p, value as u8);
                        put(p + 1, value as u8);
                        put(q + 2, (value as u8).wrapping_add(1));
                        let sum = wanted[p + 1].wrapping_add(wanted[q + 2]);
                        wanted[p + 3] = sum;
                        writes.push((pointer(p + 3) as u16, sum));
                        wanted[p + 4] = (value as u8) ^ 0x81;
                        writes.push((pointer(p + 4) as u16, wanted[p + 4]));
                        wanted[p + 5] = wanted[p].wrapping_add(wanted[p + 3]);
                        writes.push((pointer(p + 5) as u16, wanted[p + 5]));
                    }
                    let mut generated_cycles = 0;
                    for entry in ["test_call_middle", "test_hand_call_middle", "call_entry"] {
                        native.cpu.memory[data..data + 512].copy_from_slice(&before[..512]);
                        native.cpu.memory[other..other + 512].copy_from_slice(&before[512..]);
                        native.cpu.trace_user_memory(true);
                        if entry == "call_entry" {
                            native.call(entry, &[mode, value]);
                        } else {
                            invoke(&mut native, entry, pointer(p), pointer(q), value);
                        }
                        assert_eq!(
                            &native.cpu.memory[data..data + 512],
                            &wanted[..512],
                            "{optimized}/{entry}/{mode}/{value}"
                        );
                        assert_eq!(&native.cpu.memory[other..other + 512], &wanted[512..]);
                        let actual: Vec<_> = native
                            .cpu
                            .memory_accesses()
                            .iter()
                            .filter_map(|a| {
                                if let MemoryAccess::Write { address, value } = a {
                                    let address = usize::from(*address);
                                    ((data..data + 512).contains(&address)
                                        || (other..other + 512).contains(&address))
                                    .then_some((address as u16, *value))
                                } else {
                                    None
                                }
                            })
                            .collect();
                        assert_eq!(
                            actual, writes,
                            "ordered writes {optimized}/{entry}/{mode}/{value}"
                        );
                        if entry == "test_call_middle" {
                            generated_cycles = native.cpu.last_cycles();
                        }
                        if seed == 0 && value <= 1 && entry != "call_entry" {
                            costs += &format!(
                                "{entry},{optimized},{},{value},{mode},{}\n",
                                if entry == "test_call_middle" {
                                    bytes
                                } else {
                                    hand_bytes
                                },
                                native.cpu.last_cycles()
                            );
                        }
                    }
                    if let Some(old) = &mut baseline {
                        let old_data = usize::from(old.symbols["call_data"]);
                        let old_other = usize::from(old.symbols["call_other"]);
                        let old_pointer = |offset: usize| {
                            if offset < 512 {
                                old_data + offset
                            } else {
                                old_other + offset - 512
                            }
                        };
                        old.cpu.memory[old_data..old_data + 512].copy_from_slice(&before[..512]);
                        old.cpu.memory[old_other..old_other + 512].copy_from_slice(&before[512..]);
                        invoke(
                            old,
                            "test_call_middle",
                            old_pointer(p),
                            old_pointer(q),
                            value,
                        );
                        assert_eq!(&old.cpu.memory[old_data..old_data + 512], &wanted[..512]);
                        assert_eq!(&old.cpu.memory[old_other..old_other + 512], &wanted[512..]);
                        let old_bytes = old.symbols["call_entry"] - old.symbols["call_leaf"];
                        if optimized && value != 0 {
                            assert!(bytes < old_bytes, "call-summary kernel must shrink");
                            assert!(
                                generated_cycles < old.cpu.last_cycles(),
                                "call-summary kernel must run faster"
                            );
                        }
                        if seed == 0 && value <= 1 {
                            costs += &format!(
                                "baseline,{optimized},{old_bytes},{value},{mode},{}\n",
                                old.cpu.last_cycles()
                            );
                        }
                    }
                }
            }
        }
        let host_source = native.directory.join("host-calls.c");
        fs::write(&host_source,format!(r#"{SOURCE}
#include <stdio.h>
int main(void) {{
    for(uint8_t family=0u;family<3u;++family) for(uint16_t n=0u;n<256u;++n) {{
        uint32_t value=family==0u ? (uint32_t)n*0x01010101u :
                       (family==1u ? 0xffff0000u : 0x7fffff00u)|n;
        for(uint8_t mode=0u;mode<5u;++mode) {{
            for(uint16_t i=0u;i<512u;++i) {{call_data[i]=(uint8_t)(i*37u+0x5au);call_other[i]=call_data[i];}}
            call_wide=0x11223344u;call_latch=(uint8_t)(value^0x5au);
            uint32_t result=call_adversarial(mode,value);
            for(uint8_t i=0u;i<4u;++i) putchar((uint8_t)(result>>(i*8u)));
            for(uint16_t i=0u;i<512u;++i) putchar(call_data[i]);
            for(uint16_t i=0u;i<512u;++i) putchar(call_other[i]);
            for(uint8_t i=0u;i<4u;++i) putchar((uint8_t)(call_wide>>(i*8u)));
            putchar(call_latch);
        }}
    }}
    return 0;
}}
"#)).unwrap();
        let mut hosts = Vec::new();
        for compiler in ["clang", gnu_gcc()] {
            let output = native.directory.join(format!("calls-{compiler}"));
            execute(
                Command::new(compiler)
                    .args([
                        "-std=c99",
                        "-O2",
                        "-Wall",
                        "-Wextra",
                        "-Werror",
                        "-pedantic",
                        "-I",
                    ])
                    .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
                    .arg(&host_source)
                    .arg("-o")
                    .arg(&output),
            );
            hosts.push(execute(&mut Command::new(output)));
        }
        assert_eq!(hosts[0], hosts[1], "independent host compilers");
        let mut actual = Vec::new();
        let before = initial(0x5a);
        for family in 0..3 {
            for n in 0..=255u32 {
                let value = match family {
                    0 => n * 0x01010101,
                    1 => 0xffff0000 | n,
                    _ => 0x7fffff00 | n,
                };
                for mode in 0..5 {
                    native.cpu.memory[data..data + 512].copy_from_slice(&before[..512]);
                    native.cpu.memory[other..other + 512].copy_from_slice(&before[512..]);
                    native.cpu.memory[wide..wide + 4].copy_from_slice(&0x11223344u32.to_le_bytes());
                    let initial_latch = (value as u8) ^ 0x5a;
                    native.cpu.memory[latch] = initial_latch;
                    native.cpu.trace_user_memory(true);
                    let result = native.call("call_adversarial", &[mode, value]);
                    actual.extend_from_slice(&result.to_le_bytes());
                    actual.extend_from_slice(&native.cpu.memory[data..data + 512]);
                    actual.extend_from_slice(&native.cpu.memory[other..other + 512]);
                    actual.extend_from_slice(&native.cpu.memory[wide..wide + 4]);
                    actual.push(native.cpu.memory[latch]);
                    if mode == 4 {
                        let changed = if value as u8 == 0 { 255 } else { value as u8 };
                        let address = latch as u16;
                        let accesses: Vec<_> = native
                            .cpu
                            .memory_accesses()
                            .iter()
                            .filter(|a| match a {
                                MemoryAccess::Read { address, .. }
                                | MemoryAccess::Write { address, .. } => {
                                    usize::from(*address) == latch
                                }
                            })
                            .cloned()
                            .collect();
                        assert_eq!(
                            accesses,
                            vec![
                                MemoryAccess::Read {
                                    address,
                                    value: initial_latch
                                },
                                MemoryAccess::Write {
                                    address,
                                    value: changed
                                },
                                MemoryAccess::Read {
                                    address,
                                    value: changed
                                },
                                MemoryAccess::Write {
                                    address,
                                    value: initial_latch ^ changed
                                },
                            ]
                        );
                    }
                }
            }
        }
        assert_eq!(
            actual, hosts[0],
            "all byte/word/dword results, globals and escaped locals; optimized={optimized}"
        );
    }
    fs::write(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/global-call-costs.csv"),
        &costs,
    )
    .unwrap();
    eprintln!("{costs}");
}
