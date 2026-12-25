//! Execute linked cc8b programs in native 65C816 mode.
//! These optional tests require the compiler and its external linker tools.
//! Set CC8B to an absolute executable path or build the default release binary.
//! cargo test --release --test compiler -- --ignored

use m65c816::{flags, Bus, Cpu};
use std::collections::BTreeMap;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "compiler/far.rs"]
mod far;
#[path = "compiler/near.rs"]
mod near;
#[path = "compiler/width.rs"]
mod width;

const SOURCE: &str = r#"
#include <stdint.h>
#include <cc8b.h>
#ifndef __CC8B_65816__
#error Missing cc8b 65816 target macro
#endif

uint16_t byte_pair(uint8_t a, uint8_t b) {
    uint8_t sum = a + b;
    uint8_t difference = a - b;
    return sum | ((uint16_t)difference << 8);
}

uint8_t compare(uint8_t a, uint8_t b) {
    uint8_t bits = 0;
    if (a < b) bits |= 1u;
    if ((int8_t)a < (int8_t)b) bits |= 2u;
    if (a == b) bits |= 4u;
    if ((uint8_t)(a + b) < a) bits |= 8u;
    if ((uint8_t)(a - b) & 0x80u) bits |= 16u;
    return bits;
}

uint16_t word_sum(uint16_t a, uint16_t b) { return a + b; }
uint32_t long_sum(uint32_t a, uint32_t b) { return a + b; }

uint8_t word_flags(uint16_t a, uint16_t b) {
    uint16_t sum = (uint16_t)(a + b);
    uint8_t bits = 0;
    if (sum < a) bits |= 1u;
    if (sum == 0u) bits |= 2u;
    if (sum & 0x8000u) bits |= 4u;
    if ((int16_t)a < (int16_t)b) bits |= 8u;
    if (a < b) bits |= 16u;
    return bits;
}

uint16_t word_difference(uint16_t a, uint16_t b) { return a - b; }

uint16_t replace_pair(volatile uint8_t *p, uint16_t value) {
    uint16_t old = p[0];
    old |= (uint16_t)p[1] << 8;
    p[0] = (uint8_t)value;
    p[1] = (uint8_t)(value >> 8);
    return old;
}

uint16_t wrap_pair(uint16_t base, uint16_t value) {
    uint16_t old = *(volatile uint8_t *)base;
    old |= (uint16_t)*(volatile uint8_t *)(uint16_t)(base + 1u) << 8;
    *(volatile uint8_t *)base = (uint8_t)value;
    *(volatile uint8_t *)(uint16_t)(base + 1u) = (uint8_t)(value >> 8);
    return old;
}

uint16_t wrap_word(volatile uint16_t *p, uint16_t value) {
    uint16_t old = *p;
    *p = value;
    return old;
}

uint16_t wrap_literal(uint16_t unused, uint16_t value) {
    (void)unused;
    uint16_t old = *(volatile uint16_t *)0xffffu;
    *(volatile uint16_t *)0xffffu = value;
    return old;
}

uint8_t wrap_offset(uint16_t base, uint16_t value) {
    uint8_t old = *(volatile uint8_t *)(uint16_t)(base + 255u);
    *(volatile uint8_t *)(uint16_t)(base + 255u) = (uint8_t)value;
    return old;
}

uint8_t *fill_range(uint8_t *p, uint16_t count) {
    while (count) { *p++ = 0x5au; --count; }
    return p;
}

uint8_t decimal8(uint8_t a, uint8_t b) { return eb_bcd_add8(a, b); }
uint16_t decimal16(uint16_t a, uint16_t b) { return eb_bcd_add16(a, b); }
uint32_t decimal24(uint32_t a, uint32_t b) { return eb_bcd_add24(a, b); }
uint32_t decimal32(uint32_t a, uint32_t b) { return eb_bcd_add32(a, b); }
"#;

const WINDOW: Range<usize> = 0xb000..0xb200;
const RETURN_PC: u16 = 0xfffe;

struct Image {
    memory: Vec<u8>,
    code: Range<usize>,
    ram: Range<usize>,
    zp: Range<usize>,
    symbols: BTreeMap<String, usize>,
    accesses: Vec<(char, u32, u8)>,
    trace: Range<usize>,
    wide: bool,
    cost: (usize, u64),
}

// The first 16 bytes are outside the compiler's direct-page scratch.
fn watched(address: usize) -> bool {
    WINDOW.contains(&address) || address < 16 || (0xff00..=0xffff).contains(&address)
}

impl Bus for Image {
    fn read(&mut self, address: u32) -> u8 {
        assert!(
            address <= 0xffff,
            "near read escaped bank zero at ${address:06x}"
        );
        let value = self.memory[address as usize];
        if watched(address as usize) || self.trace.contains(&(address as usize)) {
            self.accesses.push(('R', address, value));
        }
        value
    }

    fn write(&mut self, address: u32, value: u8) {
        let index = address as usize;
        if watched(index) || self.trace.contains(&index) {
            self.accesses.push(('W', address, value));
        } else {
            assert!(
                self.zp.contains(&index)
                    || self.ram.contains(&index)
                    || (0x100..0x200).contains(&index),
                "unexpected write at ${address:06x}"
            );
        }
        self.memory[index] = value;
    }
}

impl Image {
    fn compile(level: &str, entries: &[&str]) -> Self {
        Self::compile_source(level, entries, SOURCE)
    }

    fn compile_source(level: &str, entries: &[&str], text: &str) -> Self {
        Self::compile_with_options(level, entries, text, &[])
    }

    fn compile_with_options(level: &str, entries: &[&str], text: &str, options: &[&str]) -> Self {
        let executable = std::env::var_os("CC8B")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compiler/target/release/cc8b")
            });
        // Parallel fixtures can have the same entry point and optimization level.
        // Only remove a directory this invocation created.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let candidate = std::env::temp_dir().join(format!(
                "cc8b-65816-{}-{}-{level}-{id}",
                std::process::id(),
                entries[0]
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("cannot create {}: {e}", candidate.display()),
            }
        };
        let source = dir.join("test.c");
        let binary = dir.join("test.bin");
        fs::write(&source, text).unwrap();
        let mut command = Command::new(executable);
        command.args(["--target", "65816", "--whole-program", "--link", level]);
        command.args(options);
        for name in entries {
            command.args(["--entry", name]);
        }
        let result = command
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .output()
            .unwrap_or_else(|e| panic!("cannot run {command:?}: {e}"));
        assert!(
            result.status.success(),
            "{command:?}\n{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );

        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let field = |key: &str| {
            let prefix = format!("\"{key}\":");
            manifest
                .lines()
                .find_map(|line| line.trim().strip_prefix(&prefix))
                .unwrap_or_else(|| panic!("missing {key} in {manifest}"))
                .trim()
                .trim_end_matches(',')
        };
        assert_eq!(field("target"), "\"w65c816\"");
        let number = |key| field(key).parse::<usize>().unwrap();
        let region = |origin, size| number(origin)..number(origin) + number(size);
        let rom = region("rom_origin", "rom_bytes");
        let code = region("rom_origin", "code_bytes");
        let ram = region("ram_origin", "ram_bytes");
        let zp = region("zero_page_origin", "zero_page_bytes");
        assert_eq!(number("initialized_ram_bytes"), 0);
        assert!(rom.end <= WINDOW.start && ram.end <= WINDOW.start && zp.end <= 256);
        assert!(ram.end <= rom.start || rom.end <= ram.start);
        let mut memory = vec![0xa5; 1 << 16];
        memory[rom].copy_from_slice(&fs::read(&binary).unwrap());
        let symbols = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                if parts.next()? != "al" {
                    return None;
                }
                let address = usize::from_str_radix(parts.next()?, 16).ok()?;
                Some((parts.next()?.trim_start_matches('.').to_owned(), address))
            })
            .collect();
        fs::remove_dir_all(dir).unwrap();
        Self {
            memory,
            code,
            ram,
            zp,
            symbols,
            accesses: Vec::new(),
            trace: 0..0,
            wide: false,
            cost: (0, 0),
        }
    }

    fn routine(&self, name: &str, input_size: usize, output_size: usize) -> Routine {
        Routine {
            entry: self.symbols[name].try_into().unwrap(),
            left: self.symbols[&format!("{name}__arg0")],
            right: self.symbols[&format!("{name}__arg1")],
            result: self.symbols[&format!("{name}__result")],
            input_size,
            output_size,
        }
    }
}

struct Routine {
    entry: u16,
    left: usize,
    right: usize,
    result: usize,
    input_size: usize,
    output_size: usize,
}

impl Routine {
    fn run(&self, bus: &mut Image, a: u32, b: u32) -> u32 {
        for (base, value) in [(self.left, a), (self.right, b)] {
            bus.memory[base..base + self.input_size]
                .copy_from_slice(&value.to_le_bytes()[..self.input_size]);
        }
        bus.execute(self.entry, (a ^ b) as u8, |cpu, near| cpu.step(near));
        let mut result = [0; 4];
        result[..self.output_size]
            .copy_from_slice(&bus.memory[self.result..self.result + self.output_size]);
        u32::from_le_bytes(result)
    }
}

impl Image {
    fn execute(&mut self, entry: u16, seed: u8, mut step: impl FnMut(&mut Cpu, &mut Self) -> u64) {
        self.accesses.clear();
        self.wide = false;
        // A native-mode JSR pushes the address immediately before the return PC.
        self.memory[0x1fe..0x200].copy_from_slice(&(RETURN_PC - 1).to_le_bytes());
        let mut cpu = Cpu::new();
        cpu.regs.e = false;
        cpu.regs.s = 0x1fd;
        cpu.regs.pc = entry;
        cpu.regs.a = 0x5aa5;
        cpu.regs.x = 0x55;
        cpu.regs.y = 0xaa;
        let widths = flags::MEMORY | flags::INDEX;
        let arithmetic = flags::CARRY | flags::NEGATIVE | flags::ZERO | flags::OVERFLOW;
        cpu.regs.p = widths | flags::IRQ_DISABLE | (seed & arithmetic);
        for steps in 1..=4096 {
            let pc = cpu.regs.pc24() as usize;
            assert!(self.code.contains(&pc), "escaped code at ${pc:06x}");
            // Count real wide work, excluding SEP restoring the 8-bit ABI.
            self.wide |= !cpu.regs.m8() && self.memory[pc] != 0xe2;
            step(&mut cpu, self);
            if cpu.regs.pc == RETURN_PC {
                self.cost = (steps, cpu.cycles);
                assert_eq!(self.memory[pc], 0x60, "expected RTS");
                assert_eq!(cpu.regs.s, 0x1ff);
                assert!(!cpu.regs.e);
                assert_eq!((cpu.regs.d, cpu.regs.dbr, cpu.regs.pbr), (0, 0, 0));
                assert_eq!(cpu.regs.p & (widths | flags::DECIMAL), widths);
                return;
            }
        }
        panic!("no return from ${entry:04x}");
    }
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn arithmetic_and_comparisons() {
    for opt in ["-O0", "-O1"] {
        let mut bus = Image::compile(
            opt,
            &[
                "byte_pair",
                "compare",
                "word_sum",
                "word_difference",
                "word_flags",
            ],
        );
        let bytes = bus.routine("byte_pair", 1, 2);
        let compare = bus.routine("compare", 1, 1);
        let add = bus.routine("word_sum", 2, 2);
        let sub = bus.routine("word_difference", 2, 2);
        let word_flags = bus.routine("word_flags", 2, 1);
        for n in 0..=u16::MAX {
            let [a, b] = n.to_le_bytes();
            let sum = a.wrapping_add(b);
            let difference = a.wrapping_sub(b);
            let mask = u8::from(a < b)
                | u8::from((a as i8) < (b as i8)) << 1
                | u8::from(a == b) << 2
                | u8::from(a.checked_add(b).is_none()) << 3
                | (difference >> 7) << 4;
            let args = (u32::from(a), u32::from(b));
            assert_eq!(
                bytes.run(&mut bus, args.0, args.1),
                u32::from(u16::from_le_bytes([sum, difference])),
                "{opt} {a}, {b}"
            );
            assert_eq!(
                compare.run(&mut bus, args.0, args.1),
                u32::from(mask),
                "{opt} {a}, {b}"
            );
        }
        let mut check_words = |a: u16, b: u16| {
            let (sum, carry) = a.overflowing_add(b);
            let bits = u8::from(carry)
                | u8::from(sum == 0) << 1
                | u8::from(sum & 0x8000 != 0) << 2
                | u8::from((a as i16) < (b as i16)) << 3
                | u8::from(a < b) << 4;
            assert_eq!(
                add.run(&mut bus, a.into(), b.into()),
                u32::from(sum),
                "{opt} {a}+{b}"
            );
            if opt == "-O1" {
                assert!(bus.wide, "word_sum did not enter 16-bit mode");
            }
            assert_eq!(
                sub.run(&mut bus, a.into(), b.into()),
                u32::from(a.wrapping_sub(b)),
                "{opt} {a}-{b}"
            );
            if opt == "-O1" {
                assert!(bus.wide, "word_difference did not enter 16-bit mode");
            }
            assert_eq!(
                word_flags.run(&mut bus, a.into(), b.into()),
                u32::from(bits),
                "{opt} word flags {a}, {b}"
            );
        };
        // A permutation exercises every input word in each argument slot.
        for n in 0..=u16::MAX {
            check_words(n, n.wrapping_mul(40503).wrapping_add(37));
        }
        let edges = [
            0, 1, 0x7f, 0x80, 0xff, 0x100, 0x7fff, 0x8000, 0xff00, 0xfffe, 0xffff,
        ];
        for a in edges {
            for b in edges {
                check_words(a, b);
            }
        }
        assert!(bus.accesses.is_empty());
    }
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn ordered_volatile_bytes_across_pages() {
    for opt in ["-O0", "-O1"] {
        let mut bus = Image::compile(opt, &["replace_pair"]);
        let replace = bus.routine("replace_pair", 2, 2);
        for address in WINDOW.start..WINDOW.end - 1 {
            let old = (address as u16).wrapping_mul(1259);
            let value = !old;
            let [low, high] = old.to_le_bytes();
            bus.memory[address..address + 2].copy_from_slice(&[low, high]);
            let p = address as u32;
            assert_eq!(replace.run(&mut bus, p, value.into()), u32::from(old));
            assert_eq!(
                bus.accesses,
                [
                    ('R', p, low),
                    ('R', p + 1, high),
                    ('W', p, !low),
                    ('W', p + 1, !high)
                ]
            );
            assert_eq!(&bus.memory[address..address + 2], &value.to_le_bytes());
        }
    }
}

// An indirect indexed access on the 65816 can carry into the next bank.
// Explicitly truncated byte addresses and implicit high-byte accesses of
// near words must both wrap at $ffff, including the absolute operand case.
#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn near_addresses_wrap_in_bank_zero() {
    for opt in ["-O0", "-O1"] {
        let mut bus = Image::compile(
            opt,
            &["wrap_pair", "wrap_offset", "wrap_word", "wrap_literal"],
        );
        let offset = bus.routine("wrap_offset", 2, 1);
        for (name, base) in [
            ("wrap_pair", 0xfffeu16),
            ("wrap_pair", 0xffff),
            ("wrap_word", 0xfffe),
            ("wrap_word", 0xffff),
            ("wrap_literal", 0xffff),
        ] {
            let pair = bus.routine(name, 2, 2);
            let next = base.wrapping_add(1);
            bus.memory[usize::from(base)] = 0x23;
            bus.memory[usize::from(next)] = 0x71;
            assert_eq!(
                pair.run(&mut bus, base.into(), 0x5a96),
                0x7123,
                "{opt} {base:#x}"
            );
            assert_eq!(
                bus.accesses,
                [
                    ('R', base.into(), 0x23),
                    ('R', next.into(), 0x71),
                    ('W', base.into(), 0x96),
                    ('W', next.into(), 0x5a)
                ]
            );
        }
        for base in 0xff00u16..=0xff10 {
            let address = base.wrapping_add(255);
            bus.memory[usize::from(address)] = 0x37;
            assert_eq!(
                offset.run(&mut bus, base.into(), 0x91),
                0x37,
                "{opt} {base:#x}"
            );
            assert_eq!(
                bus.accesses,
                [('R', address.into(), 0x37), ('W', address.into(), 0x91)]
            );
        }
    }
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn fill_handles_zero_count_partial_pages_and_bank_rollover() {
    let mut image = Image::compile("-O1", &["fill_range"]);
    let fill = image.routine("fill_range", 2, 2);
    for (start, count) in [
        (0xb000u16, 0u16),
        (0xb07f, 1),
        (0xb080, 255),
        (0xb080, 256),
        (0xb080, 257),
        (0xffff, 2),
        (0xff00, 257),
    ] {
        assert_eq!(
            fill.run(&mut image, start.into(), count.into()),
            u32::from(start.wrapping_add(count))
        );
        let expected: Vec<_> = (0..count)
            .map(|n| ('W', u32::from(start.wrapping_add(n)), 0x5a))
            .collect();
        assert_eq!(
            image.accesses, expected,
            "fill at {start:#x} length {count}"
        );
    }
}

fn pack_decimal(mut value: u32) -> u32 {
    let mut packed = 0;
    for digit in 0..8 {
        packed |= (value % 10) << (4 * digit);
        value /= 10;
    }
    packed
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn packed_decimal_carries_and_widths() {
    for opt in ["-O0", "-O1"] {
        let mut bus = Image::compile(opt, &["decimal8", "decimal16", "decimal24", "decimal32"]);
        for (name, size, limit) in [
            ("decimal8", 1, 100u32),
            ("decimal16", 2, 10_000),
            ("decimal24", 4, 1_000_000),
            ("decimal32", 4, 100_000_000),
        ] {
            let add = bus.routine(name, size, size);
            let mut check = |a: u32, b: u32| {
                // The 24-bit intrinsic accepts a 32-bit container. Poison the
                // unused byte to verify that it influences neither operand.
                let padding = if name == "decimal24" { 0xa500_0000 } else { 0 };
                let actual = add.run(
                    &mut bus,
                    pack_decimal(a) | padding,
                    pack_decimal(b) | padding,
                );
                assert_eq!(
                    actual,
                    pack_decimal((a + b) % limit),
                    "{opt} {name}({a}, {b})"
                );
            };
            let mut power = 10;
            while power <= limit {
                check(power - 1, 1);
                check(power - 1, power - 1);
                power *= 10;
            }
            for n in 0..10_000u32 {
                if size == 1 {
                    check(n / 100, n % 100);
                } else {
                    check(
                        n.wrapping_mul(1_032_217) % limit,
                        n.wrapping_mul(5_378_123).wrapping_add(1) % limit,
                    );
                }
            }
        }
    }
}

// Handwritten direct-page 65816 code. Encode the short sequence directly
// so the comparison does not depend on the compiler's assembly printer.
// Enter and leave with M=X=1. Preserve carry between the two 16-bit halves.
fn hand_add(routine: &Routine) -> Vec<u8> {
    let dp = |addr: usize| u8::try_from(addr).expect("direct-page argument or result");
    let mut body = vec![0xc2, 0x20, 0x18]; // REP #$20, CLC
    for i in (0..routine.input_size).step_by(2) {
        body.extend([
            0xa5,
            dp(routine.left + i), // LDA left
            0x65,
            dp(routine.right + i), // ADC right
            0x85,
            dp(routine.result + i), // STA result
        ]);
    }
    body.extend([0xe2, 0x20, 0x60]); // SEP #$20, RTS
    body
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn add_cost_against_handwritten_65816() {
    for (name, bytes, mask) in [("word_sum", 2, 0xffff), ("long_sum", 4, u32::MAX)] {
        // One entry per image makes code_bytes include any helper calls.
        let mut image = Image::compile("-O1", &[name]);
        let add = image.routine(name, bytes, bytes);
        let hand = hand_add(&add);
        let mut costs = Vec::new();
        for handwritten in [false, true] {
            if handwritten {
                let base = usize::from(add.entry);
                image.code = base..base + hand.len();
                image.memory[image.code.clone()].copy_from_slice(&hand);
            }
            let mut peak = (0, 0);
            for a in [
                0u32,
                1,
                0xff,
                0x7fff,
                0xffff,
                0x10000,
                0x7fff_ffff,
                0x8000_0000,
                u32::MAX,
            ] {
                for b in [0u32, 1, 0xff, 0x8000, 0xffff, 0x1234_5678, u32::MAX] {
                    assert_eq!(add.run(&mut image, a, b), a.wrapping_add(b) & mask);
                    peak.0 = peak.0.max(image.cost.0);
                    peak.1 = peak.1.max(image.cost.1);
                }
            }
            costs.push((image.code.len(), peak.0, peak.1));
        }
        let (compiled, reference) = (costs[0], costs[1]);
        println!(
            "{name} (bytes, instructions, clocks) cc8b {compiled:?}, handwritten {reference:?}"
        );
        assert!(compiled.0 <= reference.0 && compiled.2 <= reference.2);
    }
}
