//! Cross-block accumulator retention: native/host/handwritten comparisons,
//! public result storage, loops, live flags, and volatile access order.
mod support;

use eightbit_c::c99::{self, backend::EmitOptions, ir::Program};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};

const SOURCE: &str = include_str!("fixtures/register_flow.c");
const HAND: &str = include_str!("fixtures/register_flow_handwritten_6502.s");
const ROOTS: &[&str] = &[
    "flow_join",
    "flow_loop",
    "flow_flags",
    "flow_result",
    "flow_volatile_cast",
    "flow_observe",
];
const DATA: usize = 0x9000;
static NEXT: AtomicUsize = AtomicUsize::new(0);

fn directory(kind: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "register-flow-{}-{}-{kind}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&path).unwrap();
    path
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

fn execute(command: &mut Command) -> Vec<u8> {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    widths: HashMap<String, Vec<usize>>,
    assembly: String,
    code_bytes: usize,
}

impl Native {
    fn new(program: &Program, enabled: bool) -> Self {
        let assembly = c99::backend::emit_with_options(
            program,
            EmitOptions {
                outline: false,
                register_allocation: enabled,
                ..Default::default()
            },
        )
        .unwrap();
        let linked =
            format!("{assembly}\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n{HAND}");
        let dir = directory(if enabled { "retained" } else { "baseline" });
        let binary = dir.join("program.bin");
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
        let image = fs::read(&binary).unwrap();
        assert!(origin + image.len() < DATA);
        let mut cpu = Cpu::new(&image, origin as u16);
        let ram_end = field(&manifest, "bss_origin") + field(&manifest, "bss_bytes");
        cpu.allow_user_memory(0x200, ram_end - 0x200).unwrap();
        cpu.memory[0x200..ram_end].fill(0);
        let initial = fs::read(binary.with_extension("data.bin")).unwrap();
        cpu.memory[0x200..0x200 + initial.len()].copy_from_slice(&initial);
        cpu.allow_user_memory(DATA as u16, 1).unwrap();
        let widths = program
            .functions
            .iter()
            .map(|function| {
                (
                    function.name.clone(),
                    function
                        .params
                        .iter()
                        .map(|&id| usize::from(function.locals[id].size))
                        .collect(),
                )
            })
            .collect();
        let code_bytes = usize::from(symbols["generated_end"]) - origin;
        Self {
            cpu,
            symbols,
            widths,
            assembly,
            code_bytes,
        }
    }

    fn call_as(&mut self, entry: &str, name: &str, args: &[u16]) -> u8 {
        let widths = &self.widths[name];
        assert_eq!(widths.len(), args.len());
        for (index, (&value, &width)) in args.iter().zip(widths).enumerate() {
            let address = usize::from(self.symbols[&format!("{name}__arg{index}")]);
            self.cpu.memory[address..address + width]
                .copy_from_slice(&value.to_le_bytes()[..width]);
        }
        self.cpu.call(self.symbols[entry], &[]).unwrap();
        self.cpu.memory[usize::from(self.symbols[&format!("{name}__result")])]
    }

    fn call(&mut self, name: &str, args: &[u16]) -> u8 {
        self.call_as(name, name, args)
    }
}

fn program() -> Program {
    c99::compile(
        SOURCE,
        &[],
        &ROOTS.iter().map(|name| (*name).into()).collect::<Vec<_>>(),
        true,
    )
    .unwrap()
}

#[test]
fn exhaustive_diamonds_loops_flags_and_result_objects_match_native_and_handwritten() {
    let program = program();
    let mut baseline = Native::new(&program, false);
    let mut retained = Native::new(&program, true);
    let mut expected = Vec::with_capacity(65_536 * 3);
    let mut cycle_totals = [[0u64; 3]; 2];
    for a in 0u16..256 {
        for b in 0u16..256 {
            let joined = (if a < b { 0x99 } else { b as u8 }) ^ 0x80;
            let looped = a as u8 ^ if b & 1 != 0 { 0x81 } else { 0 };
            let value = if a < b {
                (a as u8).wrapping_add(b as u8)
            } else {
                (a as u8).wrapping_sub(b as u8)
            };
            let flags = u8::from(value == 0) | if value & 0x80 != 0 { 2 } else { 0 };
            expected.extend([joined, looped, flags]);
            for (index, (name, answer)) in [("flow_join", joined), ("flow_loop", looped)]
                .into_iter()
                .enumerate()
            {
                assert_eq!(baseline.call(name, &[a, b]), answer);
                cycle_totals[index][0] += baseline.cpu.last_cycles();
                assert_eq!(retained.call(name, &[a, b]), answer);
                cycle_totals[index][1] += retained.cpu.last_cycles();
                assert_eq!(
                    retained.call_as(&format!("hand_{name}"), name, &[a, b]),
                    answer
                );
                cycle_totals[index][2] += retained.cpu.last_cycles();
            }
            assert_eq!(baseline.call("flow_flags", &[a, b]), flags);
            assert_eq!(retained.call("flow_flags", &[a, b]), flags);
        }
    }
    for a in 0u16..256 {
        for native in [&mut baseline, &mut retained] {
            assert_eq!(native.call("flow_result", &[a]), a as u8 ^ 0x5a);
            assert_eq!(native.call("flow_volatile_cast", &[a]), a as u8 ^ 0x81);
        }
    }
    assert!(retained.code_bytes < baseline.code_bytes);
    assert!(
        retained.assembly.contains("register-flow"),
        "fixture must exercise CFG retention"
    );
    eprintln!(
        "flow corpus CODE {} -> {}; cycles [baseline, retained, hand] {cycle_totals:?}",
        baseline.code_bytes, retained.code_bytes
    );
    for name in ["flow_join", "flow_loop"] {
        eprintln!(
            "{name} handwritten {} bytes",
            retained.symbols[&format!("hand_{name}_end")]
                - retained.symbols[&format!("hand_{name}")]
        );
    }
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
        .expect("GNU GCC required alongside Clang");
    let host = directory("host");
    let source = host.join("flow.c");
    fs::write(&source, format!("{SOURCE}\n#include <stdio.h>\nint main(void) {{ uint16_t a,b; for(a=0;a<256;++a) for(b=0;b<256;++b) {{ putchar(flow_join((uint8_t)a,(uint8_t)b)); putchar(flow_loop((uint8_t)a,(uint8_t)b)); putchar(flow_flags((uint8_t)a,(uint8_t)b)); }} return 0; }}\n")).unwrap();
    for compiler in ["clang", gcc] {
        let binary = host.join(compiler);
        execute(
            Command::new(compiler)
                .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
                .arg(&source)
                .arg("-o")
                .arg(&binary),
        );
        assert_eq!(execute(&mut Command::new(binary)), expected);
    }
}

#[test]
fn branch_retention_preserves_volatile_access_order() {
    let program = program();
    let mut baseline = Native::new(&program, false);
    let mut retained = Native::new(&program, true);
    for initial in 0u16..256 {
        for input in 0u16..256 {
            for choice in 0u16..2 {
                let written = input as u8 ^ if choice == 0 { 0x81 } else { 0 };
                let expected = (initial as u8).wrapping_add(written);
                let mut traces = Vec::new();
                for native in [&mut baseline, &mut retained] {
                    native.cpu.memory[DATA] = initial as u8;
                    native.cpu.trace_user_memory(true);
                    assert_eq!(
                        native.call("flow_observe", &[DATA as u16, input, choice]),
                        expected
                    );
                    assert_eq!(native.cpu.memory[DATA], written);
                    traces.push(native.cpu.memory_accesses().iter().filter(|access| matches!(access,
                MemoryAccess::Read { address, .. } | MemoryAccess::Write { address, .. } if usize::from(*address) == DATA)).copied().collect::<Vec<_>>());
                }
                assert_eq!(traces[0], traces[1]);
                assert_eq!(
                    traces[0],
                    vec![
                        MemoryAccess::Read {
                            address: DATA as u16,
                            value: initial as u8
                        },
                        MemoryAccess::Write {
                            address: DATA as u16,
                            value: written
                        },
                        MemoryAccess::Read {
                            address: DATA as u16,
                            value: written
                        }
                    ]
                );
            }
        }
    }
}
