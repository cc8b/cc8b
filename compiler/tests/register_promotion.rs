//! CFG register promotion: guarded native, host and handwritten checks for
//! loop-carried bytes, wrapping updates, exits, flags and observable memory.
mod support;

use eightbit_c::c99::{self, backend::EmitOptions, ir::Program};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};

const SOURCE: &str = include_str!("fixtures/register_promotion.c");
const HAND: &str = include_str!("fixtures/register_promotion_handwritten_6502.s");
const ROOTS: &[&str] = &[
    "promotion_up",
    "promotion_down",
    "promotion_wrap_up",
    "promotion_wrap_down",
    "promotion_break",
    "promotion_diamond",
    "promotion_flags",
    "promotion_lifetimes",
    "promotion_calls",
    "promotion_escape",
    "promotion_alias",
    "promotion_volatile",
    "promotion_volatile_local",
    "promotion_indexed",
    "promotion_after_call",
    "promotion_after_read",
    "promotion_before_call",
];
const DATA: usize = 0x9000;
static NEXT: AtomicUsize = AtomicUsize::new(0);

fn directory(kind: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "register-promotion-{}-{}-{kind}",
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
        cpu.allow_user_memory(DATA as u16, 16).unwrap();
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
        .expect("GNU GCC required alongside Clang");
    let directory = directory("host");
    let path = directory.join("promotion.c");
    fs::write(&path, source).unwrap();
    ["clang", gcc]
        .into_iter()
        .map(|compiler| {
            let binary = directory.join(compiler);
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
fn every_byte_pair_checks_wrapping_inc_dec_loops_flags_and_competing_lifetimes() {
    let program = program();
    let mut baseline = Native::new(&program, false);
    let mut promoted = Native::new(&program, true);
    let names = [
        "promotion_up",
        "promotion_down",
        "promotion_wrap_up",
        "promotion_wrap_down",
        "promotion_flags",
        "promotion_lifetimes",
    ];
    let mut expected = Vec::with_capacity(65_536 * names.len());
    let mut cycles = [[0u64; 3]; 4];
    for a in 0u16..256 {
        for b in 0u16..256 {
            let add = (a as u8).wrapping_add(b as u8);
            let sub = (a as u8).wrapping_sub(b as u8);
            let first = add;
            let second = (first ^ 0x42).wrapping_sub(a as u8);
            let answers = [
                add ^ 0x5a,
                sub ^ 0xa5,
                b as u8 ^ 0x5a,
                b as u8 ^ 0xa5,
                u8::from(sub == 0) | if sub & 0x80 != 0 { 2 } else { 0 },
                first ^ second,
            ];
            expected.extend(answers);
            for (index, (&name, &answer)) in names.iter().zip(&answers).enumerate() {
                assert_eq!(
                    baseline.call(name, &[a, b]),
                    answer,
                    "baseline {name}: {a},{b}"
                );
                if index < 4 {
                    cycles[index][0] += baseline.cpu.last_cycles();
                }
                assert_eq!(
                    promoted.call(name, &[a, b]),
                    answer,
                    "promoted {name}: {a},{b}"
                );
                if index < 4 {
                    cycles[index][1] += promoted.cpu.last_cycles();
                    assert_eq!(
                        promoted.call_as(&format!("hand_{name}"), name, &[a, b]),
                        answer
                    );
                    cycles[index][2] += promoted.cpu.last_cycles();
                }
            }
        }
    }
    assert!(
        promoted.assembly.contains("register-promotion"),
        "fixture must exercise CFG promotion"
    );
    assert!(
        promoted.code_bytes < baseline.code_bytes,
        "promotion corpus must improve"
    );
    eprintln!(
        "promotion corpus CODE {} -> {}; cycles [baseline,promoted,hand] {cycles:?}",
        baseline.code_bytes, promoted.code_bytes
    );
    for (index, name) in names[..4].iter().enumerate() {
        let bytes = promoted.symbols[&format!("hand_{name}_end")]
            - promoted.symbols[&format!("hand_{name}")];
        assert_eq!(bytes, if index < 2 { 19 } else { 16 });
        eprintln!(
            "{name}: hand {bytes} B; average cycles {:?}",
            cycles[index].map(|sum| sum as f64 / 65_536.0)
        );
    }
    let source = format!(
        r#"{SOURCE}
#include <stdio.h>
int main(void) {{
    uint16_t a,b;
    for(a=0u;a<256u;++a) for(b=0u;b<256u;++b) {{
        putchar(promotion_up((uint8_t)a,(uint8_t)b));
        putchar(promotion_down((uint8_t)a,(uint8_t)b));
        putchar(promotion_wrap_up((uint8_t)a,(uint8_t)b));
        putchar(promotion_wrap_down((uint8_t)a,(uint8_t)b));
        putchar(promotion_flags((uint8_t)a,(uint8_t)b));
        putchar(promotion_lifetimes((uint8_t)a,(uint8_t)b));
    }}
    return 0;
}}
"#
    );
    for output in hosts(&source) {
        assert_eq!(output, expected);
    }
}

#[test]
fn earlier_observers_allow_fresh_loop_values_without_weakening_later_observers() {
    let program = program();
    let mut baseline = Native::new(&program, false);
    let mut promoted = Native::new(&program, true);
    for name in ["promotion_after_call", "promotion_after_read"] {
        assert!(
            promoted
                .assembly
                .contains(&format!("register-promotion {name}:")),
            "{name} must exercise promotion after an observer"
        );
    }
    assert!(promoted.assembly.contains("jsr __eb_fn_promotion_step"));
    let mut expected = Vec::with_capacity(65_536 * 3);
    let mut cycles = [[0u64; 3]; 2];
    for value in 0u16..256 {
        for count in 0u16..256 {
            let step = |n: u8| {
                if n & 1 != 0 {
                    n ^ 0x81
                } else {
                    n.wrapping_add(3)
                }
            };
            let after_call = step(value as u8).wrapping_add(count as u8) ^ 0x5a;
            let after_read = (value as u8).wrapping_sub(count as u8) ^ 0xa5;
            let before_call = step((value as u8).wrapping_add(count as u8));
            expected.extend([after_call, after_read, before_call]);
            for (variant, native) in [&mut baseline, &mut promoted].into_iter().enumerate() {
                assert_eq!(
                    native.call("promotion_after_call", &[value, count]),
                    after_call
                );
                cycles[0][variant] += native.cpu.last_cycles();
                native.cpu.memory[DATA] = value as u8;
                native.cpu.trace_user_memory(true);
                assert_eq!(
                    native.call("promotion_after_read", &[DATA as u16, count]),
                    after_read
                );
                cycles[1][variant] += native.cpu.last_cycles();
                let accesses: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .filter(|access| match access {
                        MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. } => usize::from(*address) == DATA,
                    })
                    .cloned()
                    .collect();
                assert_eq!(
                    accesses,
                    [MemoryAccess::Read {
                        address: DATA as u16,
                        value: value as u8
                    }]
                );
                native.cpu.trace_user_memory(false);
                assert_eq!(
                    native.call("promotion_before_call", &[value, count]),
                    before_call
                );
            }
            assert_eq!(
                promoted.call_as(
                    "hand_promotion_after_call",
                    "promotion_after_call",
                    &[value, count]
                ),
                after_call
            );
            cycles[0][2] += promoted.cpu.last_cycles();
            promoted.cpu.memory[DATA] = value as u8;
            assert_eq!(
                promoted.call_as(
                    "hand_promotion_after_read",
                    "promotion_after_read",
                    &[DATA as u16, count]
                ),
                after_read
            );
            cycles[1][2] += promoted.cpu.last_cycles();
        }
    }
    for (index, name) in ["promotion_after_call", "promotion_after_read"]
        .into_iter()
        .enumerate()
    {
        let bytes = promoted.symbols[&format!("hand_{name}_end")]
            - promoted.symbols[&format!("hand_{name}")];
        assert!(cycles[index][1] < cycles[index][0]);
        eprintln!(
            "{name}: hand {bytes} B; average cycles baseline/promoted/hand {:?}",
            cycles[index].map(|sum| sum as f64 / 65_536.0)
        );
    }
    let source = format!(
        r#"{SOURCE}
#include <stdio.h>
int main(void) {{
    uint16_t value,count;
    for(value=0u;value<256u;++value) for(count=0u;count<256u;++count) {{
        uint8_t cell=(uint8_t)value;
        putchar(promotion_after_call((uint8_t)value,(uint8_t)count));
        putchar(promotion_after_read(&cell,(uint8_t)count));
        putchar(promotion_before_call((uint8_t)value,(uint8_t)count));
    }}
    return 0;
}}
"#
    );
    for output in hosts(&source) {
        assert_eq!(output, expected);
    }
}

#[test]
fn terminal_arithmetic_keeps_the_counter_in_an_index_until_the_exit() {
    let extra = r#"
        uint8_t scan_end(uint8_t seed, uint8_t match) {
            uint8_t count = (seed & 31u) + 1u;
            uint8_t pos = seed;
            do {
                if (pos == match) return (uint8_t)(19u - count);
                ++pos;
            } while (--count);
            return 253;
        }
    "#;
    let mut roots: Vec<String> = ROOTS.iter().map(|&name| name.to_owned()).collect();
    roots.push("scan_end".into());
    let input = c99::compile(&format!("{SOURCE}\n{extra}"), &[], &roots, true).unwrap();
    let mut native = Native::new(&input, true);
    let body = native
        .assembly
        .split("__eb_fn_scan_end:\n")
        .nth(1)
        .unwrap()
        .split("__eb_fn_")
        .next()
        .unwrap();
    assert!(body.contains("dey\n") || body.contains("dex\n"), "{body}");
    assert!(
        body.lines().zip(body.lines().skip(1)).any(|(store, alu)| {
            (store.trim().starts_with("stx ") || store.trim().starts_with("sty "))
                && alu.trim().starts_with("sbc ")
        }),
        "{body}"
    );
    for seed in 0..=255u8 {
        for goal in 0..=255u8 {
            let distance = goal.wrapping_sub(seed);
            let count = (seed & 31) + 1;
            let expected = if distance < count {
                19u8.wrapping_sub(count - distance)
            } else {
                253
            };
            assert_eq!(
                native.call("scan_end", &[seed.into(), goal.into()]),
                expected
            );
        }
    }
}

#[test]
fn breaks_diamonds_calls_and_escaped_parameters_preserve_postloop_values() {
    let program = program();
    let mut baseline = Native::new(&program, false);
    let mut promoted = Native::new(&program, true);
    assert!(promoted.assembly.contains("jsr __eb_fn_promotion_step"));
    // A single private pointer leaf can now inline. Exercise that normal
    // choice and a separately callable version that must retain the barrier.
    let mut explicit_call = program.clone();
    explicit_call.roots.push("promotion_touch".into());
    let mut retained = Native::new(&explicit_call, true);
    assert!(retained.assembly.contains("jsr __eb_fn_promotion_touch"));
    let mut expected = Vec::with_capacity(65_536 * 5);
    for a in 0u16..256 {
        for b in 0u16..256 {
            let count = (b & 31) as u8;
            let stop = (a ^ b) as u8;
            let mut value = a as u8;
            let mut remaining = count;
            while remaining != 0 {
                value = value.wrapping_add(1);
                if value == stop {
                    break;
                }
                remaining -= 1;
            }
            let broken = value ^ remaining;
            value = a as u8;
            remaining = count;
            while remaining != 0 {
                value = if remaining & 1 != 0 {
                    value.wrapping_add(b as u8)
                } else {
                    value ^ 0x81
                };
                remaining -= 1;
            }
            let diamond = value ^ 0x42;
            value = a as u8;
            for _ in 0..count {
                value = if value & 1 != 0 {
                    value ^ 0x81
                } else {
                    value.wrapping_add(3)
                };
            }
            let called = value ^ 0x24;
            value = a as u8;
            remaining = count;
            while remaining != 0 {
                value = if remaining & 1 != 0 {
                    value ^ 0x81
                } else {
                    value.wrapping_add(1)
                };
                remaining -= 1;
            }
            let escaped = value;
            let volatile = (a as u8).wrapping_add(count);
            expected.extend([broken, diamond, called, escaped, volatile]);
            assert_eq!(
                retained.call("promotion_escape", &[a, u16::from(count)]),
                escaped
            );
            for native in [&mut baseline, &mut promoted] {
                assert_eq!(
                    native.call("promotion_break", &[a, u16::from(count), u16::from(stop)]),
                    broken
                );
                assert_eq!(
                    native.call("promotion_diamond", &[a, b, u16::from(count)]),
                    diamond
                );
                assert_eq!(
                    native.call("promotion_calls", &[a, u16::from(count)]),
                    called
                );
                assert_eq!(
                    native.call("promotion_escape", &[a, u16::from(count)]),
                    escaped
                );
                assert_eq!(
                    native.call("promotion_volatile_local", &[a, u16::from(count)]),
                    volatile
                );
            }
        }
    }
    let source = format!(
        r#"{SOURCE}
#include <stdio.h>
int main(void) {{
    uint16_t a,b;
    for(a=0u;a<256u;++a) for(b=0u;b<256u;++b) {{
        uint8_t count=(uint8_t)(b&31u), stop=(uint8_t)(a^b);
        putchar(promotion_break((uint8_t)a,count,stop));
        putchar(promotion_diamond((uint8_t)a,(uint8_t)b,count));
        putchar(promotion_calls((uint8_t)a,count));
        putchar(promotion_escape((uint8_t)a,count));
        putchar(promotion_volatile_local((uint8_t)a,count));
    }}
    return 0;
}}
"#
    );
    for output in hosts(&source) {
        assert_eq!(output, expected);
    }
}

#[test]
fn aliased_and_volatile_loops_keep_access_order_and_indexed_inputs() {
    let program = program();
    let mut baseline = Native::new(&program, false);
    let mut promoted = Native::new(&program, true);
    for initial in 0u16..256 {
        for count in 0u16..16 {
            for alias in [false, true] {
                let second = initial as u8 ^ 0xa5;
                let q = DATA + usize::from(!alias);
                let mut cells = [initial as u8, second];
                let mut answer = 0u8;
                let mut expected_trace = Vec::new();
                for _ in 0..count {
                    let first = cells[0];
                    let old = cells[usize::from(!alias)];
                    let written = old.wrapping_add(1);
                    cells[usize::from(!alias)] = written;
                    answer = answer.wrapping_add(first);
                    expected_trace.extend([
                        MemoryAccess::Read {
                            address: DATA as u16,
                            value: first,
                        },
                        MemoryAccess::Read {
                            address: q as u16,
                            value: old,
                        },
                        MemoryAccess::Write {
                            address: q as u16,
                            value: written,
                        },
                    ]);
                }
                for name in ["promotion_alias", "promotion_volatile"] {
                    let mut traces = Vec::new();
                    for native in [&mut baseline, &mut promoted] {
                        native.cpu.memory[DATA..DATA + 2].copy_from_slice(&[initial as u8, second]);
                        native.cpu.trace_user_memory(true);
                        assert_eq!(native.call(name, &[DATA as u16, q as u16, count]), answer);
                        assert_eq!(&native.cpu.memory[DATA..DATA + 2], &cells);
                        traces.push(
                            native
                                .cpu
                                .memory_accesses()
                                .iter()
                                .filter(|access| {
                                    matches!(access,
                    MemoryAccess::Read {address,..} | MemoryAccess::Write {address,..}
                    if (DATA..DATA+2).contains(&usize::from(*address)))
                                })
                                .copied()
                                .collect::<Vec<_>>(),
                        );
                    }
                    if name == "promotion_volatile" {
                        assert_eq!(traces[0], expected_trace);
                        assert_eq!(traces[1], expected_trace);
                    }
                }
            }
        }
    }
    for start in 0u16..256 {
        for seed in 0u16..256 {
            let bytes: Vec<_> = (0..6u8)
                .map(|index| (seed as u8).wrapping_add(index.wrapping_mul(37)))
                .collect();
            let answer = bytes
                .iter()
                .fold(start as u8, |sum, &value| sum.wrapping_add(value));
            for native in [&mut baseline, &mut promoted] {
                native.cpu.memory[DATA..DATA + 6].copy_from_slice(&bytes);
                assert_eq!(
                    native.call("promotion_indexed", &[start, DATA as u16]),
                    answer
                );
                assert_eq!(&native.cpu.memory[DATA..DATA + 6], &bytes);
            }
        }
    }
}
