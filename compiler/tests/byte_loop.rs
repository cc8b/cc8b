//! Compare linked byte loops with hand-assembled instructions and the
//! original forward C semantics, including ordering and the final index.
mod support;
mod z80_support;

use std::{collections::BTreeMap, fs, process::Command};
use support::MemoryAccess::{self, Read, Write};

const PORT: u16 = 0x9123;
const SOURCE: &str = r#"
#include <stdint.h>
uint8_t src[256], dst[256];
volatile uint8_t pins[16];
uint8_t count;
void copy16(void) {
    uint8_t i;
    for (i = 0u; i < 16u; ++i) dst[i] = src[i];
}
uint8_t middle(void) {
    uint8_t i;
    for (i = 3u; i < 19u; ++i) dst[i] = src[i];
    return i;
}
void propagate(void) {
    uint8_t i;
    for (i = 0u; i < 16u; ++i) (&dst[1])[i] = dst[i];
}
void copy_port(void) {
    uint8_t i;
    for (i = 0u; i < 16u; ++i) pins[i] = src[i];
}
void read_port(void) {
    uint8_t i;
    for (i = 0u; i < 16u; ++i) dst[i] = pins[i];
}
void count_writes(void) {
    uint8_t i;
    for (i = 0u; i < 16u; ++i) { dst[i] = src[i]; ++count; }
}
void until_zero(void) {
    uint8_t i;
    for (i = 0u; i < 16u; ++i) { if (src[i] == 0u) break; dst[i] = src[i]; }
}
void repeat_port(void) {
    uint8_t i;
    for (i = 0u; i < 255u; ++i) *(volatile uint8_t *)(uint16_t)0x9123u = 0xa5u;
}
uint8_t stream_port(void) {
    uint8_t i;
    for (i = 17u; i < 49u; ++i) *(volatile uint8_t *)(uint16_t)0x9123u = src[i];
    return i;
}
void fill1(void) { uint8_t i; for (i = 0u; i < 1u; ++i) dst[i] = 0xa5u; }
void fill128(void) { uint8_t i; for (i = 0u; i < 128u; ++i) dst[i] = 0xa5u; }
void fill129(void) { uint8_t i; for (i = 0u; i < 129u; ++i) dst[i] = 0xa5u; }
void fill255(void) { uint8_t i; for (i = 0u; i < 255u; ++i) dst[i] = 0xa5u; }
"#;

enum Cpu {
    Mos(support::Cpu),
    Z80(z80_support::Cpu),
}

struct Program {
    cpu: Cpu,
    symbols: BTreeMap<String, u16>,
}

impl Program {
    fn build(target: &str, enabled: bool) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "cc8b-byte-loop-{}-{target}-{enabled}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        let input = dir.join("transfer.c");
        fs::write(&input, SOURCE).unwrap();
        let file = dir.join("transfer.bin");
        let mut cc = Command::new(env!("CARGO_BIN_EXE_cc8b"));
        cc.args(["--whole-program", "--target", target, "--link", "-O1"]);
        if !enabled {
            cc.arg(if target == "z80" {
                "--no-copy-coalescing"
            } else {
                "--no-aggregate-copy"
            });
        }
        let output = cc.arg(input).arg("-o").arg(&file).output().unwrap();
        assert!(
            output.status.success(),
            "{cc:?} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The two volatile copies have the same final values as LDIR.
        // Require three block transfers for ordinary memory only.
        if target == "z80" {
            let asm = fs::read_to_string(file.with_extension("asm")).unwrap();
            let copies = asm.lines().filter(|line| line.trim() == "ldir").count();
            assert_eq!(copies, if enabled { 3 } else { 0 }, "{asm}");
        }
        let image = fs::read(&file).unwrap();
        let manifest = fs::read_to_string(file.with_extension("json")).unwrap();
        let field = |name: &str| -> u16 {
            manifest
                .lines()
                .find_map(|line| line.trim().strip_prefix(&format!("\"{name}\": ")))
                .unwrap()
                .trim_end_matches(',')
                .parse()
                .unwrap()
        };
        let symbols: BTreeMap<_, _> = fs::read_to_string(file.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                if words.next()? != "al" {
                    return None;
                }
                let addr = u16::from_str_radix(words.next()?, 16).ok()?;
                Some((words.next()?.trim_start_matches('.').to_owned(), addr))
            })
            .collect();
        fs::remove_dir_all(dir).unwrap();
        let ram = field("bss_origin");
        let len = usize::from(field("bss_bytes"));
        let cpu = if target == "z80" {
            let mut cpu = z80_support::Cpu::new(&image, field("rom_origin"));
            cpu.allow_memory(ram, len);
            cpu.trace(symbols["pins"], 16);
            cpu.allow_memory(PORT, 1);
            cpu.trace(PORT, 1);
            Cpu::Z80(cpu)
        } else {
            let mut cpu = support::Cpu::new(&image, field("rom_origin"));
            cpu.allow_user_memory(ram, len).unwrap();
            cpu.allow_user_memory(PORT, 1).unwrap();
            cpu.trace_user_memory(true);
            Cpu::Mos(cpu)
        };
        Self { cpu, symbols }
    }

    fn memory(&mut self) -> &mut [u8] {
        match &mut self.cpu {
            Cpu::Mos(cpu) => &mut cpu.memory,
            Cpu::Z80(cpu) => &mut cpu.memory,
        }
    }

    fn call(&mut self, name: &str) -> (usize, u64) {
        let entry = self.symbols[name];
        match &mut self.cpu {
            Cpu::Mos(cpu) => {
                let (_, steps) = cpu.call(entry, &[]).unwrap();
                (steps, cpu.last_cycles())
            }
            Cpu::Z80(cpu) => {
                cpu.call(entry).unwrap();
                (cpu.steps, cpu.cycles)
            }
        }
    }

    fn io_trace(&self) -> Vec<MemoryAccess> {
        let base = self.symbols["pins"];
        let pins = base..base + 16;
        match &self.cpu {
            Cpu::Mos(cpu) => cpu
                .memory_accesses()
                .iter()
                .copied()
                .filter(|op| match op {
                    Read { address, .. } | Write { address, .. } => {
                        *address == PORT || pins.contains(address)
                    }
                })
                .collect(),
            Cpu::Z80(cpu) => cpu
                .accesses
                .iter()
                .map(|&op| match op {
                    z80_support::Access::Read { address, value } => Read { address, value },
                    z80_support::Access::Write { address, value } => Write { address, value },
                })
                .collect(),
        }
    }
}

// Direct machine encodings, with the two absolute operands relocated at link
// time. Compare the entire function, including the return, and measure it.
fn check_copy(program: &mut Program, enabled: bool) {
    let entry = program.symbols["copy16"];
    let start = usize::from(entry);
    let end = usize::from(program.symbols["middle"]);
    let [sl, sh] = program.symbols["src"].to_le_bytes();
    let [dl, dh] = program.symbols["dst"].to_le_bytes();
    let (hand, cost) = match program.cpu {
        Cpu::Mos(_) => {
            // LDX #15 / LDA src,X / STA dst,X / DEX / BPL -9 / RTS
            assert!(sl <= 240 && entry >> 8 == (entry + 11) >> 8);
            (
                [0xa2, 15, 0xbd, sl, sh, 0x9d, dl, dh, 0xca, 0x10, 0xf7, 0x60],
                (66, 231),
            )
        }
        Cpu::Z80(_) => {
            // LD HL,src / LD DE,dst / LD BC,16 / LDIR / RET
            (
                [0x21, sl, sh, 0x11, dl, dh, 0x01, 16, 0, 0xed, 0xb0, 0xc9],
                (20, 371),
            )
        }
    };
    if enabled {
        assert_eq!(&program.memory()[start..end], hand);
    } else {
        assert_ne!(&program.memory()[start..end], hand);
    }
    let src = usize::from(program.symbols["src"]);
    let dst = usize::from(program.symbols["dst"]);
    let result = usize::from(program.symbols["middle__result"]);
    for seed in 0..=u8::MAX {
        let input: [u8; 256] = std::array::from_fn(|i| seed.wrapping_add(i as u8));
        let sentinels = input.map(|v| !v);
        program.memory()[src..src + 256].copy_from_slice(&input);
        for (name, range) in [("copy16", 0..16), ("middle", 3..19)] {
            program.memory()[dst..dst + 256].copy_from_slice(&sentinels);
            program.memory()[result] = 0;
            let actual = program.call(name);
            let mut expected = sentinels;
            expected[range.clone()].copy_from_slice(&input[range]);
            assert_eq!(
                &program.memory()[dst..dst + 256],
                expected,
                "{name} seed {seed}"
            );
            assert_eq!(&program.memory()[src..src + 256], input);
            if name == "middle" {
                assert_eq!(program.memory()[result], 19);
                if enabled {
                    assert!(actual.0 <= cost.0 + 2);
                }
            } else {
                if enabled {
                    assert_eq!(actual, cost);
                }
                if seed == 0 {
                    let target = if matches!(program.cpu, Cpu::Mos(_)) {
                        "6502"
                    } else {
                        "Z80"
                    };
                    eprintln!(
                        "{target} copy16 enabled={enabled}, {} bytes, {} instructions, {} cycles",
                        end - start,
                        actual.0,
                        actual.1
                    );
                }
            }
        }
        // Each store supplies the value loaded by the next iteration.
        program.memory()[dst..dst + 256].copy_from_slice(&input);
        let (steps, _) = program.call("propagate");
        if enabled {
            assert!(steps <= 2 + 5 * 16);
        }
        let mut expected = input;
        expected[1..17].fill(seed);
        assert_eq!(
            &program.memory()[dst..dst + 256],
            expected,
            "propagate {seed}"
        );
    }
}

fn check_fills(program: &mut Program, enabled: bool) {
    let dst = usize::from(program.symbols["dst"]);
    for len in [1, 128, 129, 255] {
        let mut expected = [0x5a; 256];
        program.memory()[dst..dst + 256].copy_from_slice(&expected);
        let (steps, _) = program.call(&format!("fill{len}"));
        expected[..len].fill(0xa5);
        assert_eq!(&program.memory()[dst..dst + 256], expected, "fill{len}");
        if enabled && len > 1 {
            // Three instructions per byte with DJNZ or DEX/BPL. Beyond
            // 128, the 6502 needs a forward loop with a separate CPX.
            let extra = usize::from(matches!(program.cpu, Cpu::Mos(_)) && len > 128);
            assert_eq!(steps, 3 + (3 + extra) * len);
        }
    }
}

fn check_fixed_port(program: &mut Program, enabled: bool) {
    // The final device byte cannot detect elided or reordered writes.
    // Require every store and reject any extra reads from the same address.
    let write = |value| Write {
        address: PORT,
        value,
    };
    let repeat = program.call("repeat_port");
    assert_eq!(program.io_trace(), vec![write(0xa5); 255]);

    let src = usize::from(program.symbols["src"]);
    let result = usize::from(program.symbols["stream_port__result"]);
    let bytes: [u8; 256] = std::array::from_fn(|i| (i as u8).wrapping_mul(37));
    program.memory()[src..src + 256].copy_from_slice(&bytes);
    program.memory()[result] = 0;
    let stream = program.call("stream_port");
    assert_eq!(
        program.io_trace(),
        bytes[17..49].iter().copied().map(write).collect::<Vec<_>>()
    );
    assert_eq!(program.memory()[result], 49);
    if enabled {
        // A constant needs only a countdown. Streaming steps the source
        // forward and returns the final C index even when the CPU counts down.
        let (fill_steps, stream_steps) = match program.cpu {
            Cpu::Mos(_) => (3 + 3 * 255, 4 + 5 * 32),
            Cpu::Z80(_) => (3 + 2 * 255, 5 + 4 * 32),
        };
        assert_eq!(repeat.0, fill_steps);
        assert_eq!(stream.0, stream_steps);
    }
}

fn check_other_effects(program: &mut Program) {
    let src = usize::from(program.symbols["src"]);
    let dst = usize::from(program.symbols["dst"]);
    let pins = program.symbols["pins"];
    let count = usize::from(program.symbols["count"]);
    let data: [u8; 16] = std::array::from_fn(|i| 70 + i as u8);
    program.memory()[src..src + 16].copy_from_slice(&data);
    program.memory()[dst..dst + 16].fill(0);
    program.call("copy_port");
    assert_eq!(
        program.io_trace(),
        (0..16)
            .map(|i| Write {
                address: pins + i,
                value: data[i as usize]
            })
            .collect::<Vec<_>>()
    );
    program.call("read_port");
    assert_eq!(
        program.io_trace(),
        (0..16)
            .map(|i| Read {
                address: pins + i,
                value: data[i as usize]
            })
            .collect::<Vec<_>>()
    );
    assert_eq!(&program.memory()[dst..dst + 16], data);
    program.memory()[dst..dst + 16].fill(0);
    program.memory()[count] = 251;
    program.call("count_writes");
    assert_eq!(program.memory()[count], 11);
    assert_eq!(&program.memory()[dst..dst + 16], data);

    for stop in 0..=16 {
        program.memory()[src..src + 16].copy_from_slice(&data);
        program.memory()[src + stop] = 0;
        program.memory()[dst..dst + 16].fill(0xff);
        program.call("until_zero");
        assert_eq!(&program.memory()[dst..dst + stop], &data[..stop]);
        assert!(program.memory()[dst + stop..dst + 16]
            .iter()
            .all(|&v| v == 0xff));
    }
}

#[test]
fn linked_byte_loops_preserve_forward_semantics() {
    for target in ["6502", "z80"] {
        for enabled in [true, false] {
            let mut program = Program::build(target, enabled);
            check_copy(&mut program, enabled);
            check_fills(&mut program, enabled);
            check_fixed_port(&mut program, enabled);
            check_other_effects(&mut program);
        }
    }
}
