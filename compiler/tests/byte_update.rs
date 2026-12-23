//! Ordinary byte RMW lowering checked against numeric state, Clang/GCC,
//! guarded raw/optimized machine code and identical-ABI handwritten kernels.
mod support;
use eightbit_c::c99::{self, ir::Program};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
const EXTERNAL: usize = 0x8000;
const SOURCE: &str = r#"
#include <stdint.h>
uint8_t cells[4];
volatile uint8_t device;
void increment(void) { ++cells[1]; }
void decrement(void) { --cells[1]; }
void edges(void) { ++cells[0]; --cells[3]; }
uint8_t postfix(void) { return cells[1]++; }
uint8_t prefix(void) { return ++cells[1]; }
uint8_t observed(uint8_t n) { uint8_t v=(uint8_t)(cells[1]+1u); cells[1]=v; return v==n; }
uint8_t alias(uint8_t *p) { uint8_t old=cells[1]; *p=(uint8_t)(old+7u); cells[1]=(uint8_t)(old+1u); return old; }
uint16_t carry_neighbor(uint16_t value) { ++cells[1]; return (uint16_t)(value+257u); }
uint16_t borrow_neighbor(uint16_t value) { --cells[1]; return (uint16_t)(value-257u); }
uint8_t branch(uint8_t n) { if(n) ++cells[1]; else --cells[1]; return cells[1]; }
uint8_t local(uint8_t n) { uint8_t saved=n; uint8_t *p=&saved; ++*p; return saved; }
void volatile_direct(void) { ++device; }
void volatile_load(void) { cells[1]=(uint8_t)(*(volatile uint8_t *)&cells[1]+1u); }
void volatile_store(void) { *(volatile uint8_t *)&cells[1]=(uint8_t)(cells[1]+1u); }
void volatile_left(void) { device <<= 1; }
void shift_load(void) { cells[1]=(uint8_t)(*(volatile uint8_t *)&cells[1] >> 1); }
void shift_store(void) { *(volatile uint8_t *)&cells[1]=(uint8_t)(cells[1] << 1); }
void numeric(void) { ++*(uint8_t *)0x8000u; }
void indirect(uint8_t *p) { ++*p; }
"#;
const HAND: &str = r#"
.export hand_increment, hand_increment_end, hand_decrement, hand_decrement_end
hand_increment:
    inc __eb_obj_cells+1
    rts
hand_increment_end:
hand_decrement:
    dec __eb_obj_cells+1
    rts
hand_decrement_end:
"#;
fn output(command: &mut Command) -> Vec<u8> {
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{command:?}: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}
fn number(manifest: &str, name: &str) -> usize {
    manifest
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|s| s.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    directory: PathBuf,
    assembly: String,
}
impl Native {
    fn new(optimized: bool) -> Self {
        Self::program(c99::compile(SOURCE, &[], &[], optimized).unwrap())
    }
    fn program(program: Program) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/byte-update-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).unwrap();
        let mut assembly = c99::backend::emit(&program).unwrap();
        // Independent traces use the real allocated objects, not mirrors.
        assembly.push_str("\n.export test_cells, test_device\ntest_cells=__eb_obj_cells\ntest_device=__eb_obj_device\n.segment \"CODE\"\n");
        assembly.push_str(HAND);
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = number(&manifest, "rom_origin");
        let symbols = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let v: Vec<_> = line.split_whitespace().collect();
                (v.len() == 3 && v[0] == "al").then(|| {
                    (
                        v[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(v[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let bytes = fs::read(&binary).unwrap();
        assert!(origin + bytes.len() < EXTERNAL);
        let mut cpu = Cpu::new(&bytes, origin as u16);
        cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        cpu.memory[0x200..origin].fill(0);
        let initialized = fs::read(binary.with_file_name("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + initialized.len()].copy_from_slice(&initialized);
        cpu.allow_user_memory(EXTERNAL as u16, 4).unwrap();
        Self {
            cpu,
            symbols,
            directory,
            assembly,
        }
    }
    fn address(&self, name: &str) -> usize {
        usize::from(self.symbols[name])
    }
    fn call(&mut self, name: &str, args: &[u16], width: usize) -> u16 {
        for (i, value) in args.iter().enumerate() {
            let at = self.address(&format!("{name}__arg{i}"));
            self.cpu.memory[at] = *value as u8;
            if width == 2 || name == "alias" || name == "indirect" {
                self.cpu.memory[at + 1] = (*value >> 8) as u8;
            }
        }
        self.cpu
            .call(self.symbols[name], &[])
            .unwrap_or_else(|e| panic!("{name}: {e}; {}", self.directory.display()));
        if width == 0 {
            return 0;
        }
        let at = self.address(&format!("{name}__result"));
        u16::from(self.cpu.memory[at])
            | if width == 2 {
                u16::from(self.cpu.memory[at + 1]) << 8
            } else {
                0
            }
    }
    fn reset(&mut self, value: u8) {
        let at = self.address("test_cells");
        self.cpu.memory[at..at + 4].copy_from_slice(&[0x27, value, 0x83, 0xd9]);
        self.cpu.memory[self.address("test_device")] = value;
        self.cpu.memory[EXTERNAL] = value;
    }
    fn cells(&self) -> [u8; 4] {
        let at = self.address("test_cells");
        self.cpu.memory[at..at + 4].try_into().unwrap()
    }
    fn body(&self, name: &str) -> &str {
        self.assembly
            .split(&format!("__eb_fn_{name}:\n"))
            .nth(1)
            .unwrap()
            .split("__eb_fn_")
            .next()
            .unwrap()
            .split("\n.export test_cells")
            .next()
            .unwrap()
    }
}
#[test]
fn byte_updates_preserve_snapshots_aliases_results_flags_and_volatile_accesses() {
    let mut calls = 0;
    for optimized in [false, true] {
        let mut native = Native::new(optimized);
        for value in 0..=255u16 {
            let v = value as u8;
            let inc = v.wrapping_add(1);
            let dec = v.wrapping_sub(1);
            for (name, wanted, result, width) in [
                ("increment", inc, 0, 0),
                ("decrement", dec, 0, 0),
                ("postfix", inc, value, 1),
                ("prefix", inc, u16::from(inc), 1),
            ] {
                native.reset(v);
                assert_eq!(native.call(name, &[], width), result);
                assert_eq!(native.cells(), [0x27, wanted, 0x83, 0xd9]);
                calls += 1;
            }
            native.reset(v);
            native.call("edges", &[], 0);
            assert_eq!(native.cells(), [0x28, v, 0x83, 0xd8]);
            calls += 1;
            for n in [0, value, 255, u16::from(inc)] {
                native.reset(v);
                assert_eq!(
                    native.call("observed", &[n], 1),
                    u16::from(u16::from(inc) == n)
                );
                assert_eq!(native.cells()[1], inc);
                calls += 1;
                native.reset(v);
                assert_eq!(
                    native.call("branch", &[n], 1),
                    u16::from(if n == 0 { dec } else { inc })
                );
                calls += 1;
            }
            native.reset(v);
            assert_eq!(native.call("local", &[value], 1), u16::from(inc));
            assert_eq!(native.cells()[1], v);
            calls += 1;
            for index in 0..4 {
                native.reset(v);
                let pointer = (native.address("test_cells") + index) as u16;
                assert_eq!(native.call("alias", &[pointer], 1), value);
                let mut expected = [0x27, v, 0x83, 0xd9];
                expected[index] = v.wrapping_add(7);
                expected[1] = inc;
                assert_eq!(native.cells(), expected);
                calls += 1;
            }
            for (name, expected) in [
                ("volatile_direct", inc),
                ("volatile_load", inc),
                ("volatile_store", inc),
                ("volatile_left", v << 1),
                ("shift_load", v >> 1),
                ("shift_store", v << 1),
                ("numeric", inc),
                ("indirect", inc),
            ] {
                native.reset(v);
                let address = if matches!(name, "volatile_direct" | "volatile_left") {
                    native.address("test_device")
                } else if name == "numeric" || name == "indirect" {
                    EXTERNAL
                } else {
                    native.address("test_cells") + 1
                };
                native.cpu.trace_user_memory(true);
                native.call(
                    name,
                    if name == "indirect" {
                        &[EXTERNAL as u16]
                    } else {
                        &[]
                    },
                    0,
                );
                let trace: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|access| match access {
                        MemoryAccess::Read { address: a, .. }
                        | MemoryAccess::Write { address: a, .. } => usize::from(*a) == address,
                    })
                    .collect();
                assert_eq!(
                    trace,
                    vec![
                        MemoryAccess::Read {
                            address: address as u16,
                            value: v
                        },
                        MemoryAccess::Write {
                            address: address as u16,
                            value: expected
                        }
                    ],
                    "{name} {optimized}"
                );
                native.cpu.trace_user_memory(false);
                calls += 1;
                assert!(
                    !native.body(name).lines().any(|line| {
                        let mut words = line.split_whitespace();
                        // The unoptimized path can shift a promoted word
                        // in private frame storage. Neither byte of that
                        // temporary is the device or the pointed-to object.
                        matches!(words.next(), Some("inc" | "asl" | "lsr" | "rol" | "ror"))
                            && words
                                .next()
                                .is_some_and(|arg| arg != "a" && !arg.starts_with("__eb_frames+"))
                    }),
                    "RMW must not target volatile, numeric or dynamic pointer: {name}"
                );
            }
        }
        for value in 0..=65535u16 {
            for (name, expected) in [
                ("carry_neighbor", value.wrapping_add(257)),
                ("borrow_neighbor", value.wrapping_sub(257)),
            ] {
                native.reset(value as u8);
                assert_eq!(native.call(name, &[value], 2), expected);
                calls += 1;
            }
        }
        if optimized {
            for name in ["increment", "edges", "branch"] {
                assert!(native.body(name).contains("    inc "));
            }
            assert!(native.body("decrement").contains("    dec "));
        }
    }
    println!("{calls} guarded raw/optimized byte-update calls");
}
#[test]
fn byte_updates_match_host_compilers_and_handwritten_identical_abi() {
    let mut native = Native::new(true);
    let driver = native.directory.join("host.c");
    fs::write(&driver,format!("{SOURCE}\n#include <stdio.h>\nint main(void){{unsigned i;for(i=0;i<256u;++i){{cells[1]=(uint8_t)i;increment();putchar(cells[1]);decrement();putchar(cells[1]);putchar(postfix());putchar(prefix());cells[1]=(uint8_t)i;device=(uint8_t)i;volatile_direct();putchar(device);putchar(local((uint8_t)i));}}return 0;}}\n")).unwrap();
    let candidates = ["clang", "gcc-16", "gcc-15", "gcc-14", "gcc"];
    let mut compilers = Vec::new();
    for cc in candidates {
        if let Ok(result) = Command::new(cc).arg("--version").output() {
            let version = String::from_utf8_lossy(&result.stdout).to_lowercase();
            if result.status.success() && (cc == "clang" || !version.contains("clang")) {
                compilers.push(cc);
                if compilers.len() == 2 {
                    break;
                }
            }
        }
    }
    assert_eq!(compilers.len(), 2, "Clang and GNU GCC required");
    let expected: Vec<_> = (0..=255u8)
        .flat_map(|v| {
            [
                v.wrapping_add(1),
                v,
                v,
                v.wrapping_add(2),
                v.wrapping_add(1),
                v.wrapping_add(1),
            ]
        })
        .collect();
    for cc in compilers {
        let exe = native.directory.join(cc);
        output(
            Command::new(cc)
                .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
                .arg(&driver)
                .arg("-o")
                .arg(&exe),
        );
        assert_eq!(output(&mut Command::new(exe)), expected);
    }
    for (name, hand, end) in [
        ("increment", "hand_increment", "hand_increment_end"),
        ("decrement", "hand_decrement", "hand_decrement_end"),
    ] {
        let hand_bytes = native.symbols[end] - native.symbols[hand];
        assert_eq!(hand_bytes, 4);
        assert_eq!(
            native
                .body(name)
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count(),
            2
        );
        // Every byte value, including carry/borrow boundaries, has the same
        // 12-cycle INC/DEC+RTS cost and exact allocated-object effects.
        for value in 0..=255u8 {
            native.reset(value);
            native.call(name, &[], 0);
            let state = native.cells();
            let generated_cycles = native.cpu.last_cycles();
            native.reset(value);
            native.cpu.call(native.symbols[hand], &[]).unwrap();
            assert_eq!(native.cells(), state);
            assert_eq!(native.cpu.last_cycles(), 12);
            assert_eq!(generated_cycles, 12);
        }
        let start = native.address(name);
        assert_eq!(
            &native.cpu.memory[start..start + 4],
            &native.cpu.memory[native.address(hand)..native.address(hand) + 4]
        );
        println!("{name}: generated and handwritten4 bytes/12cycles includingRTS; previous generic10 bytes/18cycles");
    }
}

#[test]
fn repeated_value_definitions_keep_each_update_and_snapshot() {
    use c99::ir::Inst;
    let mut program = c99::compile(SOURCE, &[], &[], true).unwrap();
    let f = program
        .functions
        .iter_mut()
        .find(|f| f.name == "increment")
        .unwrap();
    let arithmetic = f
        .instructions
        .iter()
        .rev()
        .find(|inst| matches!(inst, Inst::Binary { .. }))
        .unwrap()
        .clone();
    let Inst::Binary { lhs, .. } = arithmetic else {
        unreachable!()
    };
    let load = f
        .instructions
        .iter()
        .find(|inst| matches!(inst, Inst::Load { dst, .. } if *dst == lhs))
        .unwrap()
        .clone();
    let store = f
        .instructions
        .iter()
        .find(|inst| matches!(inst, Inst::Store { .. }))
        .unwrap()
        .clone();
    let end = f.instructions.len() - 1;
    f.instructions.splice(end..end, [load, arithmetic, store]);
    c99::verify::verify(&program).unwrap();
    let mut native = Native::program(program);
    assert!(!native.body("increment").contains("    inc "));
    for value in 0..=255u8 {
        native.reset(value);
        native.call("increment", &[], 0);
        assert_eq!(native.cells(), [0x27, value.wrapping_add(2), 0x83, 0xd9]);
    }
}

#[test]
fn word_steps_propagate_only_a_real_carry_or_borrow() {
    let source = r#"
        #include <stdint.h>
        uint16_t cells[4];
        volatile uint16_t device;
        void forward(void) { cells[0] += 21u; }
        void backward(void) { cells[0] -= 255u; }
        void wide(void) { cells[0] += 257u; }
        void signal(void) { device += 21u; }
        void from_base(void) { cells[0] = (uint16_t)(cells + 3); }
    "#;
    let program = c99::compile(source, &[], &[], true).unwrap();
    let mut native = Native::program(program);
    for (name, op) in [("forward", "inc"), ("backward", "dec")] {
        let body = native.body(name);
        assert!(body.contains(&format!("{op} __eb_obj_cells+1")), "{body}");
    }
    for name in ["signal", "wide"] {
        let body = native.body(name);
        assert!(!body.contains("    inc "), "{body}");
    }
    let at = native.address("test_cells");
    let read =
        |native: &Native| u16::from_le_bytes([native.cpu.memory[at], native.cpu.memory[at + 1]]);
    for value in 0..=u16::MAX {
        native.cpu.memory[at..at + 2].copy_from_slice(&value.to_le_bytes());
        native.call("forward", &[], 0);
        assert_eq!(read(&native), value.wrapping_add(21));
        native.call("backward", &[], 0);
        assert_eq!(read(&native), value.wrapping_sub(234));
    }
    let body = native.body("from_base");
    assert!(!body.contains("    adc "), "{body}");
    native.call("from_base", &[], 0);
    assert_eq!(read(&native), at as u16 + 6);
}

#[test]
fn addresses_outside_real_mutable_objects_are_not_rmw_targets() {
    // These deliberate out-of-object/read-only accesses are never executed.
    // They guard the backend's proof boundary for arbitrary direct IR/C input.
    let source = "#include <stdint.h>\nuint8_t a[2]; const uint8_t b[2]={0};\nvoid low(void){++*((uint8_t *)&a-1);}\nvoid high(void){++*((uint8_t *)&a+2);}\nvoid readonly(void){++*(uint8_t *)&b;}\n";
    let p = c99::compile(source, &[], &[], true).unwrap();
    let assembly = c99::backend::emit(&p).unwrap();
    assert!(!assembly.contains("    inc "));
}
