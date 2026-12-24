//! Execute the rotate/store/outgoing-bit fusion batch as real Z80 machine code. Reference
//! answers use Rust integer operations and independent handwritten instructions.
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99::ir::*, z80};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use z80_support::Cpu;

static NEXT: AtomicUsize = AtomicUsize::new(0);
fn field(text: &str, key: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{key}\": "))
                .map(|v| v.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    labels: BTreeMap<String, u16>,
    directory: PathBuf,
    bytes: usize,
}
impl Native {
    fn new(program: &Program, enabled: bool, cfg: bool) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/z80-rotate-fusion-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).unwrap();
        let options = z80::backend::EmitOptions {
            rotate_fusion: enabled,
            address_retention: false,
            memory_updates: false,
            branch_fusion: false,
            cfg_registers: cfg,
            ..z80::backend::EmitOptions::default()
        };
        let assembly = z80::backend::emit_with_options(program, options).unwrap();
        let binary = directory.join("rotates.bin");
        z80::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let mut cpu = Cpu::new(
            &fs::read(&binary).unwrap(),
            field(&manifest, "rom_origin") as u16,
        );
        let origin = field(&manifest, "ram_origin");
        let size = field(&manifest, "ram_bytes");
        // The linker includes padding through the next ROM page in ram_bytes;
        // the overlap fixtures may read those initialized guard bytes.
        cpu.allow_memory(origin as u16, size);
        cpu.memory[origin..origin + size].fill(0xa5);
        let data = fs::read(binary.with_extension("data.bin")).unwrap();
        let data_origin = field(&manifest, "data_origin");
        cpu.memory[data_origin..data_origin + data.len()].copy_from_slice(&data);
        let labels = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .map(|line| {
                let v: Vec<_> = line.split_whitespace().collect();
                (
                    v[2].trim_start_matches('.').into(),
                    u16::from_str_radix(v[1], 16).unwrap(),
                )
            })
            .collect();
        Self {
            cpu,
            labels,
            directory,
            bytes: field(&manifest, "code_bytes"),
        }
    }
    #[allow(dead_code)]
    fn put(&mut self, name: &str, parameter: usize, value: u32, width: usize) {
        let at = usize::from(self.labels[&format!("{name}__arg{parameter}")]);
        self.cpu.memory[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
    }
    fn result(&self, name: &str, width: usize) -> u32 {
        let at = usize::from(self.labels[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..width].copy_from_slice(&self.cpu.memory[at..at + width]);
        u32::from_le_bytes(bytes)
    }
    #[allow(dead_code)]
    fn call(&mut self, name: &str, value: u32, width: usize) -> u32 {
        self.put(name, 0, value, width);
        self.cpu
            .call(self.labels[name])
            .unwrap_or_else(|e| panic!("{name}({value:#x}): {e}; {}", self.directory.display()));
        self.result(name, width)
    }
}

fn width_type(width: u16) -> ValueType {
    ValueType {
        size: width,
        signed: false,
    }
}
struct Builder {
    f: Function,
}
impl Builder {
    fn new(name: String, width: u16) -> Self {
        Self {
            f: Function {
                name,
                params: vec![],
                return_type: Some(ValueType::BYTE),
                locals: vec![Local {
                    name: "old".into(),
                    size: width,
                    alignment: 1,
                    volatile: false,
                }],
                values: vec![],
                instructions: vec![],
            },
        }
    }
    fn value(&mut self, width: u16) -> usize {
        let id = self.f.values.len();
        self.f.values.push(width_type(width));
        id
    }
    fn push(&mut self, i: Inst) {
        self.f.instructions.push(i);
    }
    fn constant(&mut self, value: u32, width: u16) -> usize {
        let dst = self.value(width);
        self.push(Inst::Const { dst, value });
        dst
    }
    fn global(&mut self, offset: u32) -> usize {
        let base = self.value(2);
        self.push(Inst::Address {
            dst: base,
            address: Address::Global("arena".into()),
        });
        if offset == 0 {
            return base;
        }
        let rhs = self.constant(offset, 2);
        let dst = self.value(2);
        self.push(Inst::Binary {
            dst,
            op: Binary::Add,
            lhs: base,
            rhs,
        });
        dst
    }
    fn local(&mut self) -> usize {
        let dst = self.value(2);
        self.push(Inst::Address {
            dst,
            address: Address::Local(0),
        });
        dst
    }
    fn load(&mut self, address: usize, width: u16, volatile: bool) -> usize {
        let dst = self.value(width);
        self.push(Inst::Load {
            dst,
            address,
            volatile,
        });
        dst
    }
    fn ret(&mut self, n: u32) {
        let value = self.constant(n, 1);
        self.push(Inst::Return(Some(value)));
    }
}
fn arena_program(functions: Vec<Function>) -> Program {
    Program {
        roots: functions.iter().map(|f| f.name.clone()).collect(),
        functions,
        objects: vec![Object {
            placement: Default::default(),
            name: "arena".into(),
            data: vec![0; 64],
            relocations: vec![],
            read_only: false,
            alignment: 1,
        }],
    }
}
fn pattern_kernel(width: u16, left: u8, offset: i8, mode: u8) -> Function {
    let mut b = Builder::new(format!("r{width}_{left}_{}_m{mode}", offset + 4), width);
    let source = b.global(12);
    let dest = b.global((12 + i32::from(offset)) as u32);
    let src = b.load(source, width, mode == 1);
    let dst = if mode == 2 { src } else { b.value(width) };
    let observed_address = if mode == 3 || mode == 6 {
        let addr = b.value(2);
        b.push(Inst::Address {
            dst: addr,
            address: Address::Value(if mode == 3 { dst } else { src }),
        });
        Some(addr)
    } else {
        None
    };
    b.push(Inst::Rotate { dst, src, left });
    b.push(Inst::Store {
        address: dest,
        src: dst,
        volatile: mode == 1,
    });
    if let Some(address) = observed_address {
        let observed = b.load(address, 1, true);
        b.push(Inst::Return(Some(observed)));
    } else if mode >= 4 {
        let count = b.constant(u32::from(width) * 8 - 1, 1);
        let bit = b.value(width);
        b.push(Inst::Binary {
            dst: bit,
            op: Binary::Shr,
            lhs: src,
            rhs: count,
        });
        let result = if mode == 5 {
            let address = b.value(2);
            b.push(Inst::Address {
                dst: address,
                address: Address::Value(bit),
            });
            b.load(address, 1, true)
        } else {
            let result = b.value(1);
            b.push(Inst::Cast {
                dst: result,
                src: bit,
                boolean: false,
            });
            result
        };
        b.push(Inst::Return(Some(result)));
    } else {
        b.ret(0);
    }
    b.f
}
fn gate_kernel(width: u16, mode: u8) -> Function {
    let mut b = Builder::new(format!("gate{width}_m{mode}"), width);
    b.f.locals.push(Local {
        name: "choose".into(),
        size: 1,
        alignment: 1,
        volatile: false,
    });
    b.f.params.push(1);
    if mode == 1 {
        b.f.locals[0].volatile = true;
    }
    let arg = b.value(2);
    b.push(Inst::Address {
        dst: arg,
        address: Address::Local(1),
    });
    let choice = b.load(arg, 1, false);
    if mode == 6 {
        let address = b.local();
        let destination = b.global(56);
        b.push(Inst::Store {
            address: destination,
            src: address,
            volatile: false,
        });
    }
    if mode == 7 {
        let local = b.local();
        let zero = b.constant(0, width);
        b.push(Inst::Store {
            address: local,
            src: zero,
            volatile: false,
        });
        let two = b.constant(2, 1);
        let condition = b.value(1);
        b.push(Inst::Binary {
            dst: condition,
            op: Binary::Eq,
            lhs: choice,
            rhs: two,
        });
        b.push(Inst::Branch {
            condition,
            yes: 3,
            no: 9,
        });
        b.push(Inst::Label(9));
    }
    b.push(Inst::Branch {
        condition: choice,
        yes: 1,
        no: 2,
    });
    for (label, offset) in [(1, 8), (2, 24)] {
        b.push(Inst::Label(label));
        let source = b.global(offset);
        let local = b.local();
        let src = b.load(source, width, mode == 2);
        b.push(Inst::Store {
            address: local,
            src,
            volatile: mode == 1,
        });
        if mode == 3 {
            let addr = b.value(2);
            b.push(Inst::Address {
                dst: addr,
                address: Address::Value(src),
            });
            let observed = b.load(addr, width, true);
            let target = b.global(40);
            b.push(Inst::Store {
                address: target,
                src: observed,
                volatile: true,
            });
        }
        let dst = b.value(width);
        b.push(Inst::Rotate { dst, src, left: 1 });
        b.push(Inst::Store {
            address: source,
            src: dst,
            volatile: mode == 2,
        });
        if mode == 4 {
            let target = b.global(48);
            let loaded = b.load(target, 1, true);
            let increment = b.constant(1, 1);
            let result = b.value(1);
            b.push(Inst::Binary {
                dst: result,
                op: Binary::Add,
                lhs: loaded,
                rhs: increment,
            });
            b.push(Inst::Store {
                address: target,
                src: result,
                volatile: true,
            });
        }
        b.push(Inst::Jump(3));
    }
    b.push(Inst::Label(3));
    let local = b.local();
    let old = b.load(local, width, mode == 1);
    let shift = b.constant(u32::from(width) * 8 - 1, 1);
    let bit = b.value(width);
    b.push(Inst::Binary {
        dst: bit,
        op: Binary::Shr,
        lhs: old,
        rhs: shift,
    });
    let byte = b.value(1);
    b.push(Inst::Cast {
        dst: byte,
        src: bit,
        boolean: false,
    });
    let zero = b.constant(0, 1);
    let condition = b.value(1);
    b.push(Inst::Binary {
        dst: condition,
        op: if mode == 5 { Binary::Eq } else { Binary::Ne },
        lhs: if mode == 5 { zero } else { byte },
        rhs: if mode == 5 { byte } else { zero },
    });
    b.push(Inst::Branch {
        condition,
        yes: 4,
        no: 5,
    });
    b.push(Inst::Label(4));
    b.ret(1);
    b.push(Inst::Label(5));
    b.ret(0);
    b.f
}
fn samples(width: u16) -> Vec<u32> {
    if width == 1 {
        return (0..=255).collect();
    }
    let mut result = vec![
        0, 1, 0x80000000, 0xffffffff, 0x80808080, 0x12345678, 0xffff, 0x8000,
    ];
    let mut seed = 0x12345678u32;
    for _ in 0..96 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        result.push(seed);
    }
    let mask = if width == 4 { u32::MAX } else { 65535 };
    for n in &mut result {
        *n &= mask;
    }
    result
}
fn rotate(value: u32, width: u16, count: u8) -> u32 {
    let bits = u32::from(width) * 8;
    let mask = if bits == 32 {
        u32::MAX
    } else {
        (1 << bits) - 1
    };
    ((value << count) | (value >> (bits - u32::from(count)))) & mask
}
fn read(cpu: &Cpu, address: usize, width: u16) -> u32 {
    let mut b = [0; 4];
    b[..usize::from(width)].copy_from_slice(&cpu.memory[address..address + usize::from(width)]);
    u32::from_le_bytes(b)
}
#[test]
fn all_rotate_widths_counts_overlaps_and_mutable_snapshots_keep_exact_bus_order() {
    for cfg in [false, true] {
        let mut functions = vec![];
        for width in [1, 2, 4] {
            for count in 1..width * 8 {
                for offset in -3..=3 {
                    for mode in 0..7 {
                        functions.push(pattern_kernel(width, count as u8, offset, mode));
                    }
                }
            }
        }
        // Keep independent modules small enough to fit the same 16-bit native map.
        for group in functions.chunks(70) {
            let program = arena_program(group.to_vec());
            let mut before = Native::new(&program, false, cfg);
            let mut after = Native::new(&program, true, cfg);
            for f in group {
                let fields: Vec<_> = f.name[1..].split('_').collect();
                let width: u16 = fields[0].parse().unwrap();
                let count: u8 = fields[1].parse().unwrap();
                let offset = fields[2].parse::<i32>().unwrap() - 4;
                let mode: u8 = fields[3][1..].parse().unwrap();
                for value in samples(width) {
                    let mut traces = vec![];
                    for native in [&mut before, &mut after] {
                        let base = usize::from(native.labels["arena"]);
                        native.cpu.memory[base..base + 64].fill(0x95);
                        native.cpu.memory[base + 12..base + 12 + usize::from(width)]
                            .copy_from_slice(&value.to_le_bytes()[..usize::from(width)]);
                        native.cpu.clear_trace();
                        native.cpu.trace(base as u16, 64);
                        native
                            .cpu
                            .call(native.labels[&f.name])
                            .unwrap_or_else(|e| panic!("{}: {e}", f.name));
                        assert_eq!(
                            read(&native.cpu, (base as i32 + 12 + offset) as usize, width),
                            rotate(value, width, count),
                            "{}({value:#x})",
                            f.name
                        );
                        if mode == 3 {
                            assert_eq!(
                                native.result(&f.name, 1),
                                rotate(value, width, count) & 255
                            );
                        } else if mode == 6 {
                            assert_eq!(native.result(&f.name, 1), value & 255);
                        } else if mode >= 4 {
                            assert_eq!(native.result(&f.name, 1), value >> (width * 8 - 1));
                        }
                        traces.push(native.cpu.accesses.clone());
                    }
                    assert_eq!(traces[0], traces[1], "{} global read/write order", f.name);
                }
            }
        }
    }
}
#[test]
fn merged_outgoing_carry_matches_high_bit_for_all_words_and_adversarial_paths() {
    for cfg in [false, true] {
        let functions: Vec<_> = [1, 2, 4]
            .into_iter()
            .flat_map(|w| (0..8).map(move |m| gate_kernel(w, m)))
            .collect();
        let program = arena_program(functions.clone());
        let mut before = Native::new(&program, false, cfg);
        let mut after = Native::new(&program, true, cfg);
        assert!(
            after.bytes < before.bytes,
            "fusion must reduce complete native fixture"
        );
        for f in functions {
            let width = f.locals[0].size;
            let mode = f.name.chars().last().unwrap().to_digit(10).unwrap();
            let cases: Vec<u32> = if width == 2 {
                (0..=65535).collect()
            } else {
                samples(width)
            };
            for value in cases {
                for choice in 0..if mode == 7 { 3 } else { 2 } {
                    let mut traces = vec![];
                    for native in [&mut before, &mut after] {
                        let base = usize::from(native.labels["arena"]);
                        native.cpu.memory[base..base + 64].fill(0x95);
                        for offset in [8, 24] {
                            native.cpu.memory[base + offset..base + offset + usize::from(width)]
                                .copy_from_slice(&value.to_le_bytes()[..usize::from(width)]);
                        }
                        native.put(&f.name, 0, choice, 1);
                        native.cpu.clear_trace();
                        native.cpu.trace(base as u16, 64);
                        if mode == 1 || mode == 6 {
                            native.cpu.trace(
                                native.labels[&format!("__eb_local_{}_0", f.name)],
                                usize::from(width),
                            );
                        }
                        native.cpu.call(native.labels[&f.name]).unwrap();
                        let expected = if choice == 2 {
                            0
                        } else {
                            (value >> (width * 8 - 1)) ^ u32::from(mode == 5)
                        };
                        assert_eq!(
                            native.result(&f.name, 1),
                            expected,
                            "{}({value:#x})",
                            f.name
                        );
                        let chosen = if choice == 0 { 24 } else { 8 };
                        assert_eq!(
                            read(&native.cpu, base + chosen, width),
                            if choice == 2 {
                                value
                            } else {
                                rotate(value, width, 1)
                            }
                        );
                        traces.push(native.cpu.accesses.clone());
                    }
                    assert_eq!(traces[0], traces[1], "{} global bus order", f.name);
                }
            }
        }
        eprintln!(
            "rotate/gate fixture cfg={cfg}: {}→{} CODE",
            before.bytes, after.bytes
        );
    }
}

const SOURCE: &str = r#"
#include <cc8b.h>
uint32_t patterns[3];
uint8_t selected(uint8_t choice)
{
    uint32_t old;
    if (choice == 0u) {
        old = patterns[0]; patterns[0] = (old << 1) | (old >> 31);
    } else if (choice == 1u) {
        old = patterns[1]; patterns[1] = (old << 1) | (old >> 31);
    } else {
        old = patterns[2]; patterns[2] = (old << 1) | (old >> 31);
    }
    if ((old >> 31) == 0u) return 0u;
    return 1u;
}
uint8_t single(void)
{
    uint32_t old = patterns[0];
    patterns[0] = (old << 1) | (old >> 31);
    if ((old >> 31) == 0u) return 0u;
    return 1u;
}
"#;

#[test]
fn shifted_sums_observe_the_carry_only_for_zero_extended_inputs() {
    #[path = "support/shifted_sum.rs"]
    mod shifted_sum;
    let entries = shifted_sum::NAMES.map(String::from);
    let p = eightbit_c::c99::compile(shifted_sum::SOURCE, &[], &entries, true).unwrap();
    let mut image = Native::new(&p, true, true);
    shifted_sum::exercise(|name, x, y| {
        let width = if name == "wide" { 2 } else { 1 };
        image.put(name, 0, x, width);
        image.put(name, 1, y, width);
        image.cpu.call(image.labels[name]).unwrap();
        image.result(name, 1)
    });
}

#[test]
fn separate_unsigned_bytes_feed_carry_in_both_directions() {
    #[path = "support/paired_shift.rs"]
    mod paired_shift;
    let entries = ["push_left".into(), "push_right".into()];
    let p = eightbit_c::c99::compile(paired_shift::SOURCE, &[], &entries, true).unwrap();
    let mut image = Native::new(&p, true, true);
    assert!(image.bytes < Native::new(&p, false, true).bytes);
    paired_shift::exercise(|name, hi, lo| {
        image.put(name, 0, hi.into(), 1);
        image.put(name, 1, lo.into(), 1);
        image.cpu.call(image.labels[name]).unwrap();
        image.result(name, 2)
    });
}

#[test]
fn range_notes_allow_carry_fusion_but_debug_checks_still_trap() {
    let source = r#"
        #include <stdint.h>
        #include <eightbit_contracts.h>
        uint8_t step(uint8_t seed) {
            uint8_t value = seed;
            EIGHTBIT_ASSUME(value <= 239u);
            EIGHTBIT_PROVE(value < 240u);
            if (value & 128u) value = (uint8_t)((value << 1) | 5u);
            else value <<= 1;
            return value;
        }
    "#;
    let plain = source
        .replace("EIGHTBIT_ASSUME(value <= 239u);", "")
        .replace("EIGHTBIT_PROVE(value < 240u);", "");
    let compile = |text: &str, debug| {
        eightbit_c::c99::compile_with_options(text, &[], Some(&["step".into()]), true, debug)
            .unwrap()
    };
    let program = compile(source, false);
    assert!(program.functions[0]
        .instructions
        .iter()
        .any(|i| matches!(i, Inst::Refine { .. })));
    let mut fast = Native::new(&program, true, true);
    let mut original = Native::new(&compile(&plain, false), true, true);
    let mut checked = Native::new(&compile(source, true), true, true);
    assert_eq!(fast.bytes, original.bytes);
    assert!(fast.bytes < Native::new(&program, false, true).bytes);
    for n in 0..=255u8 {
        let expected = u32::from((n << 1) | if n & 128 != 0 { 5 } else { 0 });
        assert_eq!(original.call("step", n.into(), 1), expected);
        if n <= 239 {
            assert_eq!(fast.call("step", n.into(), 1), expected);
            assert_eq!(checked.call("step", n.into(), 1), expected);
        }
    }
    checked.put("step", 0, 240, 1);
    assert!(checked
        .cpu
        .call(checked.labels["step"])
        .unwrap_err()
        .contains("HALT"));
}

#[test]
fn conditional_shifts_reuse_carry_across_unsigned_byte_word_and_long_updates() {
    let source = r#"
        #include <stdint.h>
        uint8_t octet(uint8_t n) {
            uint8_t x=n;
            if (x & 128u) x=(uint8_t)((x<<1)^0x75u); else x<<=1;
            if (!(x & 128u)) x=(uint8_t)((x<<1)|5u); else x<<=1;
            if (x & 1u) x>>=1; else x=(uint8_t)((x>>1)&0x55u);
            return x;
        }
        uint16_t pair(uint16_t n) {
            uint16_t x=n;
            if ((x & 1u) != 0u) x=(x>>1)^0x8b17u; else x>>=1;
            if ((x & 0x8000u) == 0u) x<<=1; else x=(x<<1)&0xa6f0u;
            return x;
        }
        uint32_t wide(uint32_t n) {
            uint32_t x=n;
            if (x & 0x80000000ul) x=(x<<1)^0xa070002dul; else x<<=1;
            if (x & 1ul) x>>=1; else x=(x>>1)|0x810503ul;
            return x;
        }
    "#;
    let roots = ["octet".into(), "pair".into(), "wide".into()];
    let program = eightbit_c::c99::compile(source, &[], &roots, true).unwrap();
    let baseline = Native::new(&program, false, true).bytes;
    for cfg in [false, true] {
        let mut native = Native::new(&program, true, cfg);
        if cfg {
            assert!(native.bytes < baseline, "{} vs {baseline}", native.bytes);
        }
        for n in 0..=255u8 {
            let mut x = (n << 1) ^ if n & 128 != 0 { 0x75 } else { 0 };
            x = (x << 1) | if x & 128 == 0 { 5 } else { 0 };
            x = (x >> 1) & if x & 1 == 0 { 0x55 } else { 255 };
            assert_eq!(native.call("octet", n.into(), 1), u32::from(x), "byte {n}");
        }
        for n in 0..=65535u16 {
            let mut x = (n >> 1) ^ if n & 1 != 0 { 0x8b17 } else { 0 };
            x = (x << 1) & if x & 0x8000 != 0 { 0xa6f0 } else { 65535 };
            assert_eq!(native.call("pair", n.into(), 2), u32::from(x), "word {n}");
            let value = u32::from(n).wrapping_mul(0x9e3779b9);
            let y = (value << 1)
                ^ if value & 0x80000000 != 0 {
                    0xa070002d
                } else {
                    0
                };
            let expected = (y >> 1) | if y & 1 == 0 { 0x810503 } else { 0 };
            assert_eq!(native.call("wide", value, 4), expected, "long {value}");
        }
    }
}

#[test]
fn portable_c_selection_matches_gcc_clang_and_handwritten_register_carry() {
    let program =
        eightbit_c::c99::compile(SOURCE, &[], &["selected".into(), "single".into()], true).unwrap();
    let mut before = Native::new(&program, false, true);
    let mut after = Native::new(&program, true, true);
    assert!(after.bytes < before.bytes);
    let mut expected = vec![];
    let mut seed = 0xc001d00du32;
    for index in 0..16384 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let input = [seed, !seed, seed.rotate_left(7)];
        let choice = index % 3;
        let mut output = input;
        output[choice] = input[choice].rotate_left(1);
        let bit = (input[choice] >> 31) as u8;
        expected.push(bit);
        for value in output {
            expected.extend(value.to_le_bytes());
        }
        for native in [&mut before, &mut after] {
            let start = usize::from(native.labels["patterns"]);
            for (slot, value) in input.iter().enumerate() {
                native.cpu.memory[start + slot * 4..start + slot * 4 + 4]
                    .copy_from_slice(&value.to_le_bytes());
            }
            native.put("selected", 0, choice as u32, 1);
            native.cpu.call(native.labels["selected"]).unwrap();
            assert_eq!(native.result("selected", 1), u32::from(bit));
            for (slot, value) in output.iter().enumerate() {
                assert_eq!(read(&native.cpu, start + slot * 4, 4), *value);
            }
        }
    }
    let driver = r#"
#include <stdio.h>
int main(void) {
    uint32_t seed = 0xc001d00du, i;
    uint8_t slot, byte;
    for (i = 0u; i < 16384u; ++i) {
        seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5;
        patterns[0] = seed; patterns[1] = ~seed;
        patterns[2] = (seed << 7) | (seed >> 25);
        putchar(selected((uint8_t)(i % 3u)));
        for (slot = 0u; slot < 3u; ++slot)
            for (byte = 0u; byte < 4u; ++byte)
                putchar((uint8_t)(patterns[slot] >> (byte * 8u)));
    }
    return ferror(stdout) ? 1 : 0;
}
"#;
    let source = after.directory.join("host.c");
    fs::write(&source, format!("{SOURCE}\n{driver}")).unwrap();
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|cc| {
            Command::new(cc).arg("--version").output().is_ok_and(|r| {
                r.status.success() && !String::from_utf8_lossy(&r.stdout).contains("clang")
            })
        })
        .expect("GNU GCC required");
    for (index, cc) in ["clang", gcc].into_iter().enumerate() {
        let binary = after.directory.join(format!("host-{index}"));
        let result = Command::new(cc)
            .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
            .arg("-I")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let result = Command::new(binary).output().unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, expected, "{cc} independent byte stream");
    }

    // Independent reference uses four CB rotates, then captures C with ADC A,0.
    // It neither uses the compiler's two-byte ADC HL,HL choice nor its branches.
    let source = after.labels["patterns"];
    let result = after.labels["single__result"];
    let [sl, sh] = source.to_le_bytes();
    let [hl, hh] = source.wrapping_add(2).to_le_bytes();
    let [rl, rh] = result.to_le_bytes();
    let hand = [
        0x2a, sl, sh, 0xed, 0x5b, hl, hh, 0x7a, 0x07, 0xcb, 0x15, 0xcb, 0x14, 0xcb, 0x13, 0xcb,
        0x12, 0x22, sl, sh, 0xed, 0x53, hl, hh, 0x3e, 0, 0xce, 0, 0x32, rl, rh, 0xc9,
    ];
    let mut reference = Cpu::new(&hand, 0xe000);
    reference.allow_memory(source, 12);
    reference.allow_memory(result, 1);
    let mut totals = [0u64; 3];
    for high in 0..=65535u32 {
        let value = (high << 16) | (high ^ 0xa55a);
        for (index, native) in [&mut before, &mut after].iter_mut().enumerate() {
            let at = usize::from(native.labels["patterns"]);
            native.cpu.memory[at..at + 4].copy_from_slice(&value.to_le_bytes());
            native.cpu.call(native.labels["single"]).unwrap();
            assert_eq!(read(&native.cpu, at, 4), value.rotate_left(1));
            assert_eq!(native.result("single", 1), value >> 31);
            totals[index] += native.cpu.cycles;
        }
        reference.memory[usize::from(source)..usize::from(source) + 4]
            .copy_from_slice(&value.to_le_bytes());
        reference.call(0xe000).unwrap();
        assert_eq!(
            read(&reference, usize::from(source), 4),
            value.rotate_left(1)
        );
        assert_eq!(reference.memory[usize::from(result)], (value >> 31) as u8);
        totals[2] += reference.cycles;
    }
    assert!(totals[1] < totals[0]);
    eprintln!(
        "C selected/single CODE {}→{}; public single mean T-states before={} fused={} handwritten={} ({} bytes)",
        before.bytes, after.bytes, totals[0]/65536, totals[1]/65536, totals[2]/65536, hand.len()
    );
}
