//! Register allocation is checked independently against unchanged optimized IR,
//! ordinary host C, and hand-written 6502 code. Native accesses remain guarded;
//! memory snapshots and volatile access order are part of the result.
mod support;

use eightbit_c::c99::{
    self,
    backend::EmitOptions,
    ir::{Address, Binary, Function, Inst, Object, Program, ValueType},
};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const BASE: usize = 0x9000;
const EXTENT: usize = 1024;
const HAND: &str = include_str!("fixtures/register_allocation_handwritten_6502.s");
const SELECT_HAND: &str = include_str!("fixtures/register_selection_handwritten_6502.s");
const KERNELS: &str = r#"
#include <stdint.h>
uint8_t mix(uint8_t a, uint8_t b) {
    return (uint8_t)((uint8_t)(a ^ 0x81u) + (uint8_t)(b ^ 0x42u));
}
uint8_t pressure(uint8_t a, uint8_t b, uint8_t c) {
    return (uint8_t)((uint8_t)(a ^ 0x81u) +
                    (uint8_t)((uint8_t)(b ^ 0x42u) + (uint8_t)(c ^ 0x24u)));
}
uint16_t word_mix(uint16_t a, uint16_t b) {
    return (uint16_t)((uint16_t)(a ^ 0x0081u) + (uint16_t)(b ^ 0x4200u));
}
uint8_t indexed(const uint8_t *p, uint8_t i, uint8_t a) {
    return (uint8_t)((uint8_t)(a ^ 0x81u) + p[i]);
}
static uint8_t byte_callee(uint8_t a) {
    if ((a & 1u) != 0u) return (uint8_t)(a ^ 0xa5u);
    return (uint8_t)(a + 3u);
}
uint8_t byte_probe(uint8_t a) {
    return byte_callee(a);
}
static uint16_t word_callee(uint16_t a, uint8_t b) {
    if ((b & 0x80u) != 0u) return (uint16_t)(a + 0x80ffu);
    return (uint16_t)(a - b);
}
uint16_t call_probe(uint8_t a, uint8_t b) {
    uint8_t x = byte_callee(a);
    return (uint16_t)(word_callee((uint16_t)(0xfe80u + x), b) +
                      (uint8_t)(a ^ 0x81u));
}
static uint8_t byte_tuple(uint8_t a, uint8_t b, uint8_t c) {
    if ((c & 1u) != 0u) return (uint8_t)((uint8_t)(a + b) ^ c);
    return (uint8_t)((uint8_t)(a ^ b) + c);
}
static uint16_t word_tuple(uint16_t a, uint8_t b) {
    if ((b & 1u) != 0u) return (uint16_t)(a + 0x80ffu);
    return (uint16_t)(a ^ ((uint16_t)b << 8));
}
uint16_t abi_probe(uint8_t a, uint8_t b, uint8_t c, uint16_t word) {
    uint16_t total = byte_tuple(a, b, c);
    total = (uint16_t)(total + byte_tuple((uint8_t)(a+1u), b, c));
    total = (uint16_t)(total + byte_tuple(a, (uint8_t)(b+1u), c));
    total = (uint16_t)(total + byte_tuple(a, b, (uint8_t)(c+1u)));
    total = (uint16_t)(total + word_tuple(word, a));
    total = (uint16_t)(total + word_tuple((uint16_t)(word+1u), b));
    total = (uint16_t)(total + word_tuple((uint16_t)(word+0xffu), c));
    return (uint16_t)(total + word_tuple((uint16_t)(word^0x8000u), (uint8_t)(a+b)));
}
uint16_t control(uint8_t op, uint8_t a, uint8_t b, uint8_t n) {
    uint16_t total = (uint8_t)(a ^ 0x81u);
    switch (op & 3u) {
    case 0:
        if (b == 0u) total = (uint16_t)(total + 0x100u);
        else total = (uint16_t)(total - b);
        break;
    case 1:
        while (n != 0u) {
            total = (uint16_t)(total + (uint8_t)(b ^ n));
            --n;
        }
        break;
    case 2:
        total = (uint16_t)(total + (n != 0u ? (uint8_t)(b + 1u) : a));
        break;
    default:
        if ((int8_t)b < 0) total = (uint16_t)(total ^ 0x8001u);
        else total = (uint16_t)(total + b);
        break;
    }
    return (uint16_t)(total + b);
}
uint16_t alias_probe(uint8_t *p, uint8_t *q, uint8_t a) {
    uint8_t snapshot = *p;
    *q = (uint8_t)(a ^ 0x42u);
    return (uint16_t)((uint16_t)(uint8_t)(snapshot ^ 0x81u) + *p);
}
uint16_t volatile_probe(volatile uint8_t *p, volatile uint8_t *q, uint8_t a) {
    uint8_t snapshot = *p;
    *q = (uint8_t)(a ^ 0x42u);
    return (uint16_t)((uint16_t)(uint8_t)(snapshot ^ 0x81u) + *p);
}
static void mutate(uint8_t *p, uint8_t b) {
    if (b != 0u) *p ^= b;
    else *p = 0u;
}
uint8_t escaped(uint8_t a, uint8_t b) {
    uint8_t held = (uint8_t)(a ^ 0x81u);
    mutate(&held, b);
    return (uint8_t)(held + a);
}
"#;
const ROOTS: &[&str] = &[
    "mix",
    "pressure",
    "word_mix",
    "indexed",
    "call_probe",
    "abi_probe",
    "control",
    "alias_probe",
    "volatile_probe",
    "escaped",
];

const SELECT_KERNELS: &str = r#"
#include <stdint.h>
uint8_t select_add(uint8_t a, uint8_t b) {
    return (uint8_t)((uint8_t)(a ^ 0x81u) + (uint8_t)(b ^ 0x42u));
}
uint8_t select_and(uint8_t a, uint8_t b) {
    return (uint8_t)((uint8_t)(a ^ 0x81u) & (uint8_t)(b ^ 0x42u));
}
uint8_t select_or(uint8_t a, uint8_t b) {
    return (uint8_t)((uint8_t)(a ^ 0x81u) | (uint8_t)(b ^ 0x42u));
}
uint8_t select_xor(uint8_t a, uint8_t b) {
    return (uint8_t)((uint8_t)(a ^ 0x81u) ^ (uint8_t)(b ^ 0x42u));
}
uint16_t shared_captures(uint8_t a, uint8_t b) {
    uint8_t first = (uint8_t)(a ^ 0x81u);
    uint8_t second = (uint8_t)(b ^ 0x42u);
    uint8_t sum = (uint8_t)(first + second);
    uint8_t different = (uint8_t)(first ^ second);
    return (uint16_t)((uint16_t)sum | ((uint16_t)different << 8));
}
uint16_t select_word(uint16_t a, uint16_t b) {
    return (uint16_t)((uint16_t)(a ^ 0x81f0u) + (uint16_t)(b ^ 0x427fu));
}
uint8_t word_flags(uint16_t a, uint16_t b) {
    uint16_t sum = (uint16_t)(a + b);
    uint8_t flags = 0u;
    if (sum < a) flags |= 1u;
    if (((a ^ sum) & (b ^ sum) & 0x8000u) != 0u) flags |= 2u;
    if (sum == 0u) flags |= 4u;
    if ((sum & 0x8000u) != 0u) flags |= 8u;
    return flags;
}
uint8_t volatile_add(volatile uint8_t *p, volatile uint8_t *q) {
    uint8_t first = *p;
    uint8_t second = *q;
    return (uint8_t)(first + second);
}
uint8_t volatile_and(volatile uint8_t *p, volatile uint8_t *q) {
    uint8_t first = *p;
    uint8_t second = *q;
    return (uint8_t)(first & second);
}
uint8_t volatile_or(volatile uint8_t *p, volatile uint8_t *q) {
    uint8_t first = *p;
    uint8_t second = *q;
    return (uint8_t)(first | second);
}
uint8_t volatile_xor(volatile uint8_t *p, volatile uint8_t *q) {
    uint8_t first = *p;
    uint8_t second = *q;
    return (uint8_t)(first ^ second);
}
"#;

fn directory(kind: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "register-allocation-{}-{}-{kind}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
    fs::create_dir_all(&dir).unwrap();
    dir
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
fn field(manifest: &str, name: &str) -> usize {
    manifest
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|value| value.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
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
    assembly: String,
    code: usize,
    directory: PathBuf,
}
impl Native {
    fn new(program: &Program, enabled: bool, extra: &str) -> Self {
        let assembly = c99::backend::emit_with_options(
            program,
            EmitOptions {
                outline: false,
                register_allocation: enabled,
                ..Default::default()
            },
        )
        .unwrap();
        let mut linked = assembly.clone();
        linked.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        linked.push_str(extra);
        let directory = directory(if enabled { "allocated" } else { "baseline" });
        let binary = directory.join("program.bin");
        c99::link::build(&linked, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let symbols: HashMap<String, u16> = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let words: Vec<_> = line.split_whitespace().collect();
                (words.len() == 3 && words[0] == "al").then(|| {
                    (
                        words[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(words[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let image = fs::read(binary).unwrap();
        assert!(origin + image.len() < BASE);
        let mut cpu = Cpu::new(&image, origin as u16);
        // The linked BSS includes the fixture's two ordinary-RAM scratch bytes.
        let ram_end = field(&manifest, "bss_origin") + field(&manifest, "bss_bytes");
        cpu.allow_user_memory(0x200, ram_end - 0x200).unwrap();
        cpu.memory[0x200..ram_end].fill(0);
        let data = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        cpu.allow_user_memory(BASE as u16, EXTENT).unwrap();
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
        let code = usize::from(symbols["generated_end"]) - origin;
        Self {
            cpu,
            symbols,
            abi,
            assembly,
            code,
            directory,
        }
    }
    fn call_as(&mut self, entry: &str, name: &str, args: &[u32]) -> u32 {
        let abi = &self.abi[name];
        assert_eq!(abi.args.len(), args.len());
        for (i, (&value, &size)) in args.iter().zip(&abi.args).enumerate() {
            let address = usize::from(self.symbols[&format!("{name}__arg{i}")]);
            self.cpu.memory[address..address + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.symbols[entry], &[])
            .unwrap_or_else(|error| panic!("{entry}: {error}; {}", self.directory.display()));
        let address = usize::from(self.symbols[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..abi.result].copy_from_slice(&self.cpu.memory[address..address + abi.result]);
        u32::from_le_bytes(bytes)
    }
    fn call(&mut self, name: &str, args: &[u32]) -> u32 {
        self.call_as(name, name, args)
    }
}
fn program() -> Program {
    c99::compile(
        KERNELS,
        &[],
        &ROOTS.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
        true,
    )
    .unwrap()
}
fn hosts(source: &str) -> Vec<Vec<u8>> {
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|name| {
            Command::new(name)
                .arg("--version")
                .output()
                .is_ok_and(|output| {
                    output.status.success()
                        && !String::from_utf8_lossy(&output.stdout)
                            .to_lowercase()
                            .contains("clang")
                })
        })
        .expect("register allocation tests require GNU GCC as well as Clang");
    let dir = directory("host");
    let path = dir.join("program.c");
    fs::write(&path, source).unwrap();
    ["clang", gcc]
        .into_iter()
        .map(|compiler| {
            let binary = dir.join(compiler);
            execute(
                Command::new(compiler)
                    .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
                    .arg(&path)
                    .arg("-o")
                    .arg(&binary),
            );
            execute(&mut Command::new(binary))
        })
        .collect()
}

#[test]
fn exhaustive_byte_snapshots_match_host_baseline_and_handwritten() {
    let program = c99::compile(KERNELS, &[], &["mix".into(), "pressure".into()], true).unwrap();
    let mut baseline = Native::new(&program, false, HAND);
    let mut allocated = Native::new(&program, true, HAND);
    let mut expected = Vec::with_capacity(131072);
    let mut cycles = [[0u64; 4]; 2];
    for a in 0u32..256 {
        for b in 0u32..256 {
            let c = (a as u8).wrapping_add(b as u8);
            let first = (a as u8 ^ 0x81).wrapping_add(b as u8 ^ 0x42);
            let second = first.wrapping_add(c ^ 0x24);
            expected.extend([first, second]);
            for (kernel, (name, args, answer)) in [
                ("mix", vec![a, b], first),
                ("pressure", vec![a, b, u32::from(c)], second),
            ]
            .into_iter()
            .enumerate()
            {
                assert_eq!(baseline.call(name, &args), u32::from(answer));
                cycles[kernel][0] += baseline.cpu.last_cycles();
                assert_eq!(allocated.call(name, &args), u32::from(answer));
                cycles[kernel][1] += allocated.cpu.last_cycles();
                assert_eq!(
                    allocated.call_as(&format!("hand_{name}"), name, &args),
                    u32::from(answer)
                );
                cycles[kernel][2] += allocated.cpu.last_cycles();
                assert_eq!(
                    allocated.call_as(&format!("hand_{name}_commuted"), name, &args),
                    u32::from(answer)
                );
                cycles[kernel][3] += allocated.cpu.last_cycles();
            }
        }
    }
    for actual in hosts(&format!(
        r#"{KERNELS}
#include <stdio.h>
int main(void) {{
    uint16_t a, b;
    for (a=0u; a<256u; ++a) for (b=0u; b<256u; ++b) {{
        putchar(mix((uint8_t)a, (uint8_t)b));
        putchar(pressure((uint8_t)a, (uint8_t)b, (uint8_t)(a+b)));
    }}
    return 0;
}}
"#
    )) {
        assert_eq!(actual, expected);
    }
    assert_eq!(
        allocated.symbols["hand_mix_end"] - allocated.symbols["hand_mix"],
        23
    );
    assert_eq!(
        allocated.symbols["hand_pressure_end"] - allocated.symbols["hand_pressure"],
        37
    );
    assert_eq!(
        allocated.symbols["hand_mix_commuted_end"] - allocated.symbols["hand_mix_commuted"],
        21
    );
    assert_eq!(
        allocated.symbols["hand_pressure_commuted_end"]
            - allocated.symbols["hand_pressure_commuted"],
        33
    );
    assert!(
        allocated.code < baseline.code,
        "allocation must improve its focused kernels"
    );
    assert!(
        allocated.code <= 21 + 33,
        "commuted handwritten kernels use 54 bytes; got {}",
        allocated.code
    );
    for costs in cycles {
        assert!(costs[1] < costs[0], "{costs:?}");
    }
    eprintln!(
        "register corpus CODE {} -> {}; byte kernel total cycles {cycles:?}",
        baseline.code, allocated.code
    );
    for (kernel, name) in ["mix", "pressure"].iter().enumerate() {
        let sizes = [&baseline, &allocated].map(|native| {
            usize::from(
                native.symbols[if *name == "mix" {
                    "pressure"
                } else {
                    "generated_end"
                }] - native.symbols[*name],
            )
        });
        assert!(sizes[1] <= [21, 33][kernel]);
        assert!(cycles[kernel][1] <= cycles[kernel][3]);
        eprintln!("{name}: bytes {sizes:?}; cycles [baseline,allocated,hand-same-order,hand-commuted] {:?}",cycles[kernel].map(|n|n/65536));
    }
}

#[test]
fn commutative_selection_reuses_a_without_losing_shared_captures() {
    let program = c99::compile(SELECT_KERNELS, &[], &[], true).unwrap();
    let mut baseline = Native::new(&program, false, SELECT_HAND);
    let mut selected = Native::new(&program, true, SELECT_HAND);
    let names = ["select_add", "select_and", "select_or", "select_xor"];
    let mut expected_bytes = Vec::new();
    let mut cycles = [[0u64; 3]; 4];
    for a in 0u32..256 {
        for b in 0u32..256 {
            let left = a as u8 ^ 0x81;
            let right = b as u8 ^ 0x42;
            let answers = [
                left.wrapping_add(right),
                left & right,
                left | right,
                left ^ right,
            ];
            for (index, name) in names.iter().enumerate() {
                let expected = u32::from(answers[index]);
                assert_eq!(baseline.call(name, &[a, b]), expected);
                cycles[index][0] += baseline.cpu.last_cycles();
                assert_eq!(selected.call(name, &[a, b]), expected);
                cycles[index][1] += selected.cpu.last_cycles();
                assert_eq!(
                    selected.call_as(&format!("hand_{name}"), name, &[a, b]),
                    expected
                );
                cycles[index][2] += selected.cpu.last_cycles();
                expected_bytes.push(answers[index]);
            }
            let shared = u16::from(answers[0]) | (u16::from(answers[3]) << 8);
            for native in [&mut baseline, &mut selected] {
                assert_eq!(native.call("shared_captures", &[a, b]), u32::from(shared));
            }
            expected_bytes.extend(shared.to_le_bytes());
        }
    }
    for actual in hosts(&format!(
        r#"{SELECT_KERNELS}
#include <stdio.h>
int main(void) {{
    uint16_t a,b,shared;
    for (a=0; a<256u; ++a) for (b=0; b<256u; ++b) {{
        putchar(select_add((uint8_t)a,(uint8_t)b));
        putchar(select_and((uint8_t)a,(uint8_t)b));
        putchar(select_or((uint8_t)a,(uint8_t)b));
        putchar(select_xor((uint8_t)a,(uint8_t)b));
        shared=shared_captures((uint8_t)a,(uint8_t)b);
        putchar((uint8_t)shared); putchar((uint8_t)(shared>>8));
    }}
    return 0;
}}
"#
    )) {
        assert_eq!(actual, expected_bytes);
    }
    for (index, name) in names.iter().enumerate() {
        let next = if index + 1 < names.len() {
            names[index + 1]
        } else {
            "shared_captures"
        };
        let before = baseline.symbols[next] - baseline.symbols[*name];
        let after = selected.symbols[next] - selected.symbols[*name];
        let hand = selected.symbols[&format!("hand_{name}_end")]
            - selected.symbols[&format!("hand_{name}")];
        assert_eq!(hand, if index == 0 { 21 } else { 20 });
        assert!(after <= hand, "{name}: allocated {after}, hand {hand}");
        assert!(cycles[index][1] <= cycles[index][2]);
        eprintln!(
            "{name}: {before} -> {after} B; cycles [baseline, selected, hand] {:?}",
            cycles[index].map(|n| n / 65536)
        );
    }
}

#[test]
fn commuted_word_addition_keeps_carry_and_unsigned_overflow_guards() {
    let program = c99::compile(
        SELECT_KERNELS,
        &[],
        &["select_word".into(), "word_flags".into()],
        true,
    )
    .unwrap();
    let mut natives = [
        Native::new(&program, false, ""),
        Native::new(&program, true, ""),
    ];
    let mut expected_bytes = Vec::new();
    for a in 0u32..65536 {
        for b in [0u16, 1, 0x7fff, 0xffff, (a as u16).rotate_left(7)] {
            let sum = (a as u16).wrapping_add(b);
            let carry = sum < a as u16;
            let overflow = ((a as u16 ^ sum) & (b ^ sum) & 0x8000) != 0;
            let flags = u8::from(carry)
                | (u8::from(overflow) << 1)
                | (u8::from(sum == 0) << 2)
                | (u8::from(sum & 0x8000 != 0) << 3);
            let answer = (a as u16 ^ 0x81f0).wrapping_add(b ^ 0x427f);
            expected_bytes.extend(answer.to_le_bytes());
            expected_bytes.push(flags);
            for native in &mut natives {
                assert_eq!(
                    native.call("select_word", &[a, u32::from(b)]),
                    u32::from(answer)
                );
                assert_eq!(
                    native.call("word_flags", &[a, u32::from(b)]),
                    u32::from(flags)
                );
            }
        }
    }
    for actual in hosts(&format!(
        r#"{SELECT_KERNELS}
#include <stdio.h>
int main(void) {{
    uint32_t a; uint8_t i; uint16_t bs[5], result;
    bs[0]=0; bs[1]=1; bs[2]=0x7fff; bs[3]=0xffff;
    for (a=0; a<65536u; ++a) {{
        bs[4]=(uint16_t)((a<<7)|(a>>9));
        for (i=0; i<5u; ++i) {{
            result=select_word((uint16_t)a,bs[i]);
            putchar((uint8_t)result); putchar((uint8_t)(result>>8));
            putchar(word_flags((uint16_t)a,bs[i]));
        }}
    }}
    return 0;
}}
"#
    )) {
        assert_eq!(actual, expected_bytes);
    }
}

#[test]
fn two_volatile_operand_loads_remain_in_source_order() {
    let roots: Vec<String> = [
        "volatile_add",
        "volatile_and",
        "volatile_or",
        "volatile_xor",
    ]
    .map(String::from)
    .to_vec();
    let program = c99::compile(SELECT_KERNELS, &[], &roots, true).unwrap();
    let mut natives = [
        Native::new(&program, false, ""),
        Native::new(&program, true, ""),
    ];
    for native in &mut natives {
        native.cpu.trace_user_memory(true);
    }
    let mut expected_bytes = Vec::new();
    let mut cases = Vec::new();
    for a in 0u16..256 {
        for b in 0u16..256 {
            cases.push((a as u8, b as u8, 255, 256));
        }
    }
    for a in 0u16..256 {
        for p in [0, 255] {
            cases.push((a as u8, a as u8, p, p));
        }
    }
    for (a, b, p, q) in cases {
        let answers = [a.wrapping_add(b), a & b, a | b, a ^ b];
        for (index, name) in roots.iter().enumerate() {
            expected_bytes.push(answers[index]);
            for native in &mut natives {
                native.cpu.memory[BASE + p] = a;
                native.cpu.memory[BASE + q] = b;
                assert_eq!(
                    native.call(name, &[(BASE + p) as u32, (BASE + q) as u32]),
                    u32::from(answers[index])
                );
                let observed: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|access| {
                        let address = match access {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => *address,
                        };
                        (BASE..BASE + EXTENT).contains(&usize::from(address))
                    })
                    .collect();
                assert_eq!(
                    observed,
                    [
                        MemoryAccess::Read {
                            address: (BASE + p) as u16,
                            value: a
                        },
                        MemoryAccess::Read {
                            address: (BASE + q) as u16,
                            value: b
                        }
                    ]
                );
            }
        }
    }
    for actual in hosts(&format!(
        r#"{SELECT_KERNELS}
#include <stdio.h>
static void output(volatile uint8_t *a, volatile uint8_t *b) {{
    putchar(volatile_add(a,b)); putchar(volatile_and(a,b));
    putchar(volatile_or(a,b)); putchar(volatile_xor(a,b));
}}
int main(void) {{
    uint16_t a,b; volatile uint8_t left,right;
    for (a=0; a<256u; ++a) for (b=0; b<256u; ++b) {{ left=(uint8_t)a; right=(uint8_t)b; output(&left,&right); }}
    for (a=0; a<256u; ++a) {{ left=(uint8_t)a; output(&left,&left); output(&left,&left); }}
    return 0;
}}
"#
    )) {
        assert_eq!(actual, expected_bytes);
    }
}

#[test]
fn carry_index_registers_and_native_page_crossings() {
    let program = program();
    for enabled in [false, true] {
        let mut native = Native::new(&program, enabled, "");
        for a in 0u32..65536 {
            let b = (a as u16).rotate_left(7).wrapping_add(0xff81);
            let expected = (a as u16 ^ 0x0081).wrapping_add(b ^ 0x4200);
            assert_eq!(
                native.call("word_mix", &[a, u32::from(b)]),
                u32::from(expected)
            );
        }
        for i in 0..EXTENT {
            native.cpu.memory[BASE + i] = (i as u8).wrapping_mul(37).wrapping_add(13);
        }
        for offset in [0, 1, 253, 255, 256] {
            for index in 0u32..256 {
                for a in [0u32, 1, 0x7f, 0x80, 0x81, 0xff] {
                    let value = native.cpu.memory[BASE + offset + index as usize];
                    let expected = (a as u8 ^ 0x81).wrapping_add(value);
                    assert_eq!(
                        native.call("indexed", &[(BASE + offset) as u32, index, a]),
                        u32::from(expected)
                    );
                }
            }
        }
        // Native pointer arithmetic wraps at 16 bits. Keep the wrapped source
        // below $20, outside the argument/scratch bytes reserved by the ABI.
        native.cpu.allow_user_memory(0xfffe, 2).unwrap();
        native.cpu.allow_user_memory(0, 0x20).unwrap();
        for index in [0u32, 1, 2, 15, 31] {
            let address = 0xffffu16.wrapping_add(index as u16);
            let value = (index as u8).wrapping_mul(11).wrapping_add(0x83);
            native.cpu.memory[usize::from(address)] = value;
            for a in [0u32, 0x7f, 0x80, 0xff] {
                assert_eq!(
                    native.call("indexed", &[0xffff, index, a]),
                    u32::from((a as u8 ^ 0x81).wrapping_add(value))
                );
            }
        }
    }
}

#[test]
fn private_call_abis_and_control_flow_keep_values_live() {
    // With one call site, the native inliner can eliminate the byte call.
    // Keep a second live caller to exercise the private ABI in both modes.
    let mut inlined = Native::new(&program(), true, "");
    assert!(!inlined.assembly.contains("jsr __eb_fn_byte_callee"));
    let mut roots: Vec<_> = ROOTS.iter().map(|s| (*s).to_owned()).collect();
    roots.push("byte_probe".into());
    let program = c99::compile(KERNELS, &[], &roots, true).unwrap();
    let mut expected_bytes = Vec::new();
    let mut natives = [
        Native::new(&program, false, ""),
        Native::new(&program, true, ""),
    ];
    // Ensure this really exercises register ABI calls, not just inlined bodies.
    for n in &natives {
        assert!(n.assembly.contains("jsr __eb_fn_byte_callee"));
        assert!(n.assembly.contains("jsr __eb_fn_word_callee"));
    }
    for a in 0u32..256 {
        for b in [0u32, 1, 0x7f, 0x80, 0xfe, 0xff] {
            let x = if a & 1 != 0 {
                a as u8 ^ 0xa5
            } else {
                (a as u8).wrapping_add(3)
            };
            let word = 0xfe80u16.wrapping_add(u16::from(x));
            let call = if b & 0x80 != 0 {
                word.wrapping_add(0x80ff)
            } else {
                word.wrapping_sub(b as u16)
            }
            .wrapping_add(u16::from(a as u8 ^ 0x81));
            let escaped = (if b != 0 { a as u8 ^ 0x81 ^ b as u8 } else { 0 }).wrapping_add(a as u8);
            expected_bytes.extend(call.to_le_bytes());
            expected_bytes.push(escaped);
            assert_eq!(inlined.call("call_probe", &[a, b]), u32::from(call));
            for n in &mut natives {
                assert_eq!(n.call("byte_probe", &[a]), u32::from(x));
                assert_eq!(n.call("call_probe", &[a, b]), u32::from(call));
                assert_eq!(n.call("escaped", &[a, b]), u32::from(escaped));
            }
            for op in 0u32..4 {
                for count in [0u32, 1, 2, 7] {
                    let mut total = u16::from(a as u8 ^ 0x81);
                    match op {
                        0 => {
                            total = if b == 0 {
                                total.wrapping_add(256)
                            } else {
                                total.wrapping_sub(b as u16)
                            }
                        }
                        1 => {
                            for i in 1..=count {
                                total = total.wrapping_add(u16::from(b as u8 ^ i as u8));
                            }
                        }
                        2 => {
                            total = total.wrapping_add(u16::from(if count != 0 {
                                (b as u8).wrapping_add(1)
                            } else {
                                a as u8
                            }))
                        }
                        _ => {
                            total = if b & 128 != 0 {
                                total ^ 0x8001
                            } else {
                                total.wrapping_add(b as u16)
                            }
                        }
                    }
                    total = total.wrapping_add(b as u16);
                    expected_bytes.extend(total.to_le_bytes());
                    for n in &mut natives {
                        assert_eq!(n.call("control", &[op, a, b, count]), u32::from(total));
                    }
                }
            }
        }
    }
    for actual in hosts(&format!(
        r#"{KERNELS}
#include <stdio.h>
static void word_out(uint16_t v) {{ putchar((uint8_t)v); putchar((uint8_t)(v>>8)); }}
int main(void) {{
    static const uint8_t bs[6]={{0,1,127,128,254,255}};
    static const uint8_t ns[4]={{0,1,2,7}};
    uint16_t a; uint8_t bi, op, ni, b;
    for (a=0; a<256u; ++a) for (bi=0; bi<6u; ++bi) {{
        b=bs[bi]; word_out(call_probe((uint8_t)a,b)); putchar(escaped((uint8_t)a,b));
        for (op=0; op<4u; ++op) for (ni=0; ni<4u; ++ni)
            word_out(control(op,(uint8_t)a,b,ns[ni]));
    }}
    return 0;
}}
"#
    )) {
        assert_eq!(actual, expected_bytes);
    }
}

#[test]
fn packed_three_register_arguments_and_byte_word_results() {
    let program = program();
    let mut natives = [
        Native::new(&program, false, ""),
        Native::new(&program, true, ""),
    ];
    for (allocated, native) in [false, true].into_iter().zip(&natives) {
        for callee in ["byte_tuple", "word_tuple"] {
            assert_eq!(
                native
                    .assembly
                    .matches(&format!("jsr __eb_fn_{callee}"))
                    .count(),
                4
            );
        }
        assert!(native.assembly.contains(
            "sta byte_tuple__local0+0\n    stx byte_tuple__local1+0\n    sty byte_tuple__local2+0"
        ));
        // With allocation, test Y in A and keep the high byte live in X.
        let word_entry = if allocated {
            "__eb_fn_word_tuple:\n    sta word_tuple__local0+0\n    tya\n    lsr a\n    bcc "
        } else {
            "__eb_fn_word_tuple:\n    sta word_tuple__local0+0\n    stx word_tuple__local0+1\n    sty word_tuple__local1+0"
        };
        assert!(native.assembly.contains(word_entry));
    }
    let byte = |a: u8, b: u8, c: u8| {
        if c & 1 != 0 {
            a.wrapping_add(b) ^ c
        } else {
            (a ^ b).wrapping_add(c)
        }
    };
    let word = |a: u16, b: u8| {
        if b & 1 != 0 {
            a.wrapping_add(0x80ff)
        } else {
            a ^ (u16::from(b) << 8)
        }
    };
    let mut expected_bytes = Vec::new();
    for a in 0u16..256 {
        let a = a as u8;
        for b in [0u8, 1, 127, 128, 254, 255] {
            let c = a.rotate_left(3) ^ b;
            for w in [0u16, 1, 255, 256, 0x7fff, 0x8000, 0xff00, 0xffff] {
                let expected = u16::from(byte(a, b, c))
                    .wrapping_add(u16::from(byte(a.wrapping_add(1), b, c)))
                    .wrapping_add(u16::from(byte(a, b.wrapping_add(1), c)))
                    .wrapping_add(u16::from(byte(a, b, c.wrapping_add(1))))
                    .wrapping_add(word(w, a))
                    .wrapping_add(word(w.wrapping_add(1), b))
                    .wrapping_add(word(w.wrapping_add(255), c))
                    .wrapping_add(word(w ^ 0x8000, a.wrapping_add(b)));
                expected_bytes.extend(expected.to_le_bytes());
                for native in &mut natives {
                    assert_eq!(
                        native.call(
                            "abi_probe",
                            &[u32::from(a), u32::from(b), u32::from(c), u32::from(w)]
                        ),
                        u32::from(expected)
                    );
                }
            }
        }
    }
    for actual in hosts(&format!(
        r#"{KERNELS}
#include <stdio.h>
int main(void) {{
    static const uint8_t bs[6]={{0,1,127,128,254,255}};
    static const uint16_t ws[8]={{0,1,255,256,0x7fff,0x8000,0xff00,0xffff}};
    uint16_t a, result; uint8_t bi, wi, b, c;
    for (a=0; a<256u; ++a) for (bi=0; bi<6u; ++bi) {{
        b=bs[bi]; c=(uint8_t)((uint8_t)((a<<3)|(a>>5))^b);
        for (wi=0; wi<8u; ++wi) {{
            result=abi_probe((uint8_t)a,b,c,ws[wi]);
            putchar((uint8_t)result); putchar((uint8_t)(result>>8));
        }}
    }}
    return 0;
}}
"#
    )) {
        assert_eq!(actual, expected_bytes);
    }
}

#[test]
fn address_taken_ir_snapshots_keep_their_canonical_storage() {
    // C locals have their own canonical storage. This lower-level regression
    // also covers an explicitly address-taken IR value in a colored temp slot.
    let mut program = Program::default();
    program.objects.push(Object {
        placement: Default::default(),
        name: "input".into(),
        data: vec![0, 0],
        relocations: vec![],
        read_only: false,
        alignment: 1,
    });
    for overwrite in [false, true] {
        let name = if overwrite {
            "escaped_value_write"
        } else {
            "escaped_value_read"
        };
        let mut instructions = vec![
            Inst::Address {
                dst: 0,
                address: Address::Global("input".into()),
            },
            Inst::Load {
                dst: 1,
                address: 0,
                volatile: false,
            },
            Inst::Const { dst: 2, value: 1 },
            Inst::Binary {
                dst: 3,
                op: Binary::Add,
                lhs: 0,
                rhs: 2,
            },
            Inst::Load {
                dst: 4,
                address: 3,
                volatile: false,
            },
            Inst::Address {
                dst: 5,
                address: Address::Value(1),
            },
            Inst::Const {
                dst: 6,
                value: 0x81,
            },
            Inst::Binary {
                dst: 7,
                op: Binary::Xor,
                lhs: 4,
                rhs: 6,
            },
        ];
        if overwrite {
            instructions.push(Inst::Store {
                address: 5,
                src: 7,
                volatile: false,
            });
        }
        instructions.extend([
            Inst::Load {
                dst: 8,
                address: 5,
                volatile: false,
            },
            Inst::Binary {
                dst: 9,
                op: Binary::Add,
                lhs: 8,
                rhs: 7,
            },
            Inst::Return(Some(9)),
        ]);
        program.functions.push(Function {
            name: name.into(),
            params: vec![],
            return_type: Some(ValueType::BYTE),
            locals: vec![],
            values: vec![
                ValueType::WORD,
                ValueType::BYTE,
                ValueType::WORD,
                ValueType::WORD,
                ValueType::BYTE,
                ValueType::WORD,
                ValueType::BYTE,
                ValueType::BYTE,
                ValueType::BYTE,
                ValueType::BYTE,
            ],
            instructions,
        });
        program.roots.push(name.into());
    }
    for enabled in [false, true] {
        let mut native = Native::new(&program, enabled, "");
        let input = usize::from(native.symbols["input"]);
        for left in 0u16..256 {
            for right in 0u16..256 {
                native.cpu.memory[input] = left as u8;
                native.cpu.memory[input + 1] = right as u8;
                for (name, value) in [
                    ("escaped_value_read", left as u8),
                    ("escaped_value_write", right as u8 ^ 0x81),
                ] {
                    assert_eq!(
                        native.call(name, &[]),
                        u32::from(value.wrapping_add(right as u8 ^ 0x81))
                    );
                    assert_eq!(
                        &native.cpu.memory[input..input + 2],
                        &[left as u8, right as u8]
                    );
                }
            }
        }
    }
}

#[test]
fn snapshots_survive_alias_writes_and_volatile_accesses_stay_ordered() {
    let program = program();
    for enabled in [false, true] {
        let mut native = Native::new(&program, enabled, "");
        native.cpu.trace_user_memory(true);
        for p in [0, 1, 254, 255] {
            for q in [p, p + 1, 256] {
                for a in 0u32..256 {
                    for name in ["alias_probe", "volatile_probe"] {
                        for i in 0..EXTENT {
                            native.cpu.memory[BASE + i] = (i as u8).wrapping_add(0x7f);
                        }
                        let before = native.cpu.memory[BASE + p];
                        let written = a as u8 ^ 0x42;
                        let after = if p == q { written } else { before };
                        let mut memory = native.cpu.memory[BASE..BASE + EXTENT].to_vec();
                        memory[q] = written;
                        let expected = u16::from(before ^ 0x81) + u16::from(after);
                        assert_eq!(
                            native.call(name, &[(BASE + p) as u32, (BASE + q) as u32, a]),
                            u32::from(expected)
                        );
                        assert_eq!(native.cpu.memory[BASE + q], written);
                        assert_eq!(&native.cpu.memory[BASE..BASE + EXTENT], memory);
                        if name == "volatile_probe" {
                            let trace: Vec<_> = native
                                .cpu
                                .memory_accesses()
                                .iter()
                                .copied()
                                .filter(|access| {
                                    let address = match access {
                                        MemoryAccess::Read { address, .. }
                                        | MemoryAccess::Write { address, .. } => *address,
                                    };
                                    (BASE..BASE + EXTENT).contains(&usize::from(address))
                                })
                                .collect();
                            assert_eq!(
                                trace,
                                [
                                    MemoryAccess::Read {
                                        address: (BASE + p) as u16,
                                        value: before
                                    },
                                    MemoryAccess::Write {
                                        address: (BASE + q) as u16,
                                        value: written
                                    },
                                    MemoryAccess::Read {
                                        address: (BASE + p) as u16,
                                        value: after
                                    },
                                ]
                            );
                        }
                    }
                }
            }
        }
    }
}
