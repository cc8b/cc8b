//! Execute the arithmetic selection batch as real Z80 machine code. Reference
//! answers use Rust integer operations and independent handwritten instructions.
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99::ir::*, z80};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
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
        let options = z80::backend::EmitOptions {
            register_arithmetic: enabled,
            cfg_registers: cfg,
            ..z80::backend::EmitOptions::default()
        };
        Self::with_options(program, options)
    }
    fn with_options(program: &Program, options: z80::backend::EmitOptions) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/z80-arithmetic-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).unwrap();
        let assembly = z80::backend::emit_with_options(program, options).unwrap();
        let binary = directory.join("arithmetic.bin");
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
    fn call(&mut self, name: &str, value: u32, width: usize) -> u32 {
        self.put(name, 0, value, width);
        self.cpu
            .call(self.labels[name])
            .unwrap_or_else(|e| panic!("{name}({value:#x}): {e}; {}", self.directory.display()));
        self.result(name, width)
    }
}
fn ty(width: u16, signed: bool) -> ValueType {
    ValueType {
        size: width,
        signed,
    }
}
fn local(width: u16) -> Local {
    Local {
        name: "input".into(),
        size: width,
        alignment: 1,
        volatile: false,
    }
}
fn kernel(
    name: &str,
    width: u16,
    signed: bool,
    count: u8,
    operation: Option<bool>,
    alias: usize,
) -> Function {
    let value = ty(width, signed);
    let dst = match alias {
        0 => 0,
        1 => 2,
        _ => 3,
    };
    let mut instructions = vec![
        Inst::Address {
            dst: 1,
            address: Address::Local(0),
        },
        Inst::Load {
            dst: 0,
            address: 1,
            volatile: false,
        },
        Inst::Const {
            dst: 2,
            value: u32::from(count),
        },
    ];
    instructions.push(match operation {
        Some(left) => Inst::Binary {
            dst,
            op: if left { Binary::Shl } else { Binary::Shr },
            lhs: 0,
            rhs: 2,
        },
        None => Inst::Rotate {
            dst,
            src: 0,
            left: count,
        },
    });
    instructions.push(Inst::Return(Some(dst)));
    Function {
        name: name.into(),
        params: vec![0],
        return_type: Some(value),
        locals: vec![local(width)],
        values: vec![value, ValueType::WORD, value, value],
        instructions,
    }
}
fn program(functions: Vec<Function>) -> Program {
    Program {
        roots: functions.iter().map(|f| f.name.clone()).collect(),
        functions,
        ..Program::default()
    }
}
fn mask(width: u16) -> u32 {
    if width == 4 {
        u32::MAX
    } else {
        (1 << (width * 8)) - 1
    }
}
fn expected_shift(value: u32, width: u16, signed: bool, count: u8, left: bool) -> u32 {
    let value = value & mask(width);
    if left {
        value.wrapping_shl(u32::from(count)) & mask(width)
    } else if signed {
        let sign = 32 - width * 8;
        ((((value << sign) as i32) >> sign) >> count) as u32 & mask(width)
    } else {
        value >> count
    }
}
fn expected_rotate(value: u32, width: u16, count: u8) -> u32 {
    let bits = width * 8;
    let value = value & mask(width);
    ((value << count) | (value >> (bits - u16::from(count)))) & mask(width)
}
fn corpus(width: u16) -> Vec<u32> {
    let mut values = vec![
        0,
        1,
        2,
        3,
        0x7f,
        0x80,
        0xff,
        0x100,
        0x7fff,
        0x8000,
        0xffff,
        0x01020304,
        0x80808080,
        0x7fffffff,
        0x80000000,
        u32::MAX,
    ];
    let mut seed = 0xa5c319d7u32;
    for _ in 0..192 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        values.push(seed & mask(width));
    }
    values.sort_unstable();
    values.dedup();
    values
}

#[test]
fn unsigned_byte_distances_share_the_subtraction_after_c_lowering() {
    let source = r#"
        #include <stdint.h>
        typedef struct { uint8_t x, y; } Point;
        Point reference;
        uint8_t radius;

        static uint8_t inside(uint8_t x, uint8_t y, uint8_t limit) {
            uint8_t dx, dy;
            if (reference.x < x) dx = x - reference.x;
            else dx = reference.x - x;
            if (dx > limit) return 0;
            if (reference.y < y) dy = y - reference.y;
            else dy = reference.y - y;
            return dy <= limit;
        }
        uint8_t run(uint8_t x) { return inside(x, x ^ 128, radius); }
    "#;
    let program = eightbit_c::c99::compile(source, &[], &["run".into()], true).unwrap();
    // The outline pipeline also trials inlining. Folding a redundant load
    // into SUB too early hides the common suffix in that trial alone.
    for (outline, bytes, clocks) in [(false, 51, 222), (true, 46, 183)] {
        let options = z80::backend::EmitOptions {
            outline,
            ..Default::default()
        };
        let mut native = Native::with_options(&program, options);
        let base = usize::from(native.labels["reference"]);
        let radius = usize::from(native.labels["radius"]);
        let mut peak = 0;
        for pair in 0..=u16::MAX {
            let [x, a] = pair.to_le_bytes();
            let b = x.wrapping_add(a).rotate_right(2);
            let limit = (a ^ x).rotate_left(3);
            native.cpu.memory[base..base + 2].copy_from_slice(&[a, b]);
            native.cpu.memory[radius] = limit;
            let expected = x.abs_diff(a) <= limit && (x ^ 128).abs_diff(b) <= limit;
            assert_eq!(native.call("run", x.into(), 1), u32::from(expected));
            peak = peak.max(native.cpu.cycles);
        }
        assert!(
            native.bytes <= bytes,
            "outline={outline}, {} bytes",
            native.bytes
        );
        assert!(peak <= clocks, "outline={outline}, {peak} T");
    }
}

#[test]
fn word_ordering_propagates_only_the_low_byte_borrow_and_keeps_the_operand() {
    let source = r#"
        #include <stdint.h>
        uint8_t less(uint16_t a, uint16_t b) { return a < b; }
        uint8_t at_most(uint16_t a, uint16_t b) { return a <= b; }
        uint16_t adjust(uint16_t a, uint16_t b) {
            if (a >= b) return a - 1u;
            return a + 1u;
        }
        uint8_t equal(uint16_t a, uint16_t b) { return a == b; }
    "#;
    let roots = ["less", "at_most", "adjust", "equal"].map(str::to_owned);
    let program = eightbit_c::c99::compile(source, &[], &roots, true).unwrap();
    let mut native = Native::new(&program, true, true);
    // Equal high bytes exercise all low-byte borrows. Swapping the
    // high bytes checks that they can override either low-byte order.
    for pair in 0..=u16::MAX {
        let [x, y] = pair.to_le_bytes();
        for (a, b) in [
            (u16::from_le_bytes([x, 0x80]), u16::from_le_bytes([y, 0x80])),
            (pair, pair.swap_bytes()),
        ] {
            let expected = [
                u16::from(a < b),
                u16::from(a <= b),
                if a >= b {
                    a.wrapping_sub(1)
                } else {
                    a.wrapping_add(1)
                },
                u16::from(a == b),
            ];
            for (name, want) in roots.iter().zip(expected) {
                native.put(name, 0, a.into(), 2);
                native.put(name, 1, b.into(), 2);
                native.cpu.call(native.labels[name]).unwrap();
                let width = if name == "adjust" {
                    // The destructive word comparison required 127 T.
                    assert!(native.cpu.cycles <= 116, "{} T", native.cpu.cycles);
                    2
                } else {
                    1
                };
                assert_eq!(
                    native.result(name, width),
                    u32::from(want),
                    "{name}({a}, {b})"
                );
            }
        }
    }
}

#[test]
fn word_steps_keep_the_low_byte_and_compare_both_halves_before_branching() {
    let source = r#"
        #include <stdint.h>
        uint16_t update(uint16_t x, uint16_t y) {
            if (x != y) return x - 0x3400u;
            return x + 256u;
        }
        uint16_t move(uint16_t x, uint16_t y) {
            if (x == y) return x - 256u;
            return x - 0x109u;
        }
    "#;
    let roots = ["update", "move"].map(str::to_owned);
    let program = eightbit_c::c99::compile(source, &[], &roots, true).unwrap();
    let mut native = Native::new(&program, true, true);
    for x in 0..=u16::MAX {
        for y in [x, x ^ 0x0080, x ^ 0x0100] {
            let expected = [
                if x != y {
                    x.wrapping_sub(0x3400)
                } else {
                    x.wrapping_add(256)
                },
                if x == y {
                    x.wrapping_sub(256)
                } else {
                    x.wrapping_sub(0x109)
                },
            ];
            for (name, want) in roots.iter().zip(expected) {
                native.put(name, 0, x.into(), 2);
                native.put(name, 1, y.into(), 2);
                native.cpu.call(native.labels[name]).unwrap();
                assert_eq!(native.result(name, 2), u32::from(want), "{name}({x}, {y})");
            }
        }
    }
}

#[test]
fn word_ordering_uses_adjacent_thresholds_without_dropping_a_borrow() {
    let source = r#"
        #include <stdint.h>
        uint8_t before(uint16_t a) { return a <= 0x80aau; }
        uint8_t after(uint16_t a) { return 0xf2u < a; }
        uint8_t page(uint16_t a) { return a <= 0x7fffu; }
        uint8_t negative(int16_t a) { return a < -151; }
    "#;
    let roots = ["before", "after", "page", "negative"].map(str::to_owned);
    let program = eightbit_c::c99::compile(source, &[], &roots, true).unwrap();
    let mut native = Native::new(&program, true, true);
    for a in 0..=u16::MAX {
        let expected = [a <= 0x80aa, a > 0xf2, a < 0x8000, (a as i16) < -151];
        for (name, want) in roots.iter().zip(expected) {
            native.put(name, 0, a.into(), 2);
            native.cpu.call(native.labels[name]).unwrap();
            assert_eq!(native.result(name, 1), u32::from(want), "{name}({a})");
        }
    }
}

#[test]
fn unsigned_dword_ordering_carries_borrow_across_the_word_boundary() {
    let source = r#"
        #include <stdint.h>
        uint8_t less(uint32_t a, uint32_t b) { return a < b; }
        uint8_t greater(uint32_t a, uint32_t b) { return a > b; }
        uint8_t at_most(uint32_t a, uint32_t b) { if (a <= b) return 7u; return 3u; }
        uint8_t at_least(uint32_t a, uint32_t b) { if (a >= b) return 7u; return 3u; }
    "#;
    let roots = ["less", "greater", "at_most", "at_least"].map(str::to_owned);
    let p = eightbit_c::c99::compile(source, &[], &roots, true).unwrap();
    let baseline = Native::new(&p, false, true);
    let mut native = Native::new(&p, true, true);
    assert!(native.bytes < baseline.bytes);
    for a in corpus(4) {
        // Include equal upper halves and opposing orders of the two halves.
        for b in [
            a,
            a.wrapping_sub(1),
            a.wrapping_add(1),
            a ^ 0xffff,
            a.rotate_left(16),
            0x0001_0000,
            0xffff_0000,
        ] {
            let expected = [
                u32::from(a < b),
                u32::from(a > b),
                if a <= b { 7 } else { 3 },
                if a >= b { 7 } else { 3 },
            ];
            for (name, result) in roots.iter().zip(expected) {
                native.put(name, 0, a, 4);
                native.put(name, 1, b, 4);
                native.cpu.call(native.labels[name]).unwrap();
                assert_eq!(native.result(name, 1), result, "{name}({a:#x}, {b:#x})");
            }
        }
    }
}

#[test]
fn every_constant_shift_count_width_signedness_and_mutable_alias_matches_integer_oracle() {
    for width in [1u16, 2, 4] {
        let mut functions = Vec::new();
        for signed in [false, true] {
            for left in [false, true] {
                for count in 0..width * 8 {
                    for alias in 0..3 {
                        functions.push(kernel(
                            &format!(
                                "s{}_{}_{}_{}",
                                u8::from(signed),
                                u8::from(left),
                                count,
                                alias
                            ),
                            width,
                            signed,
                            count as u8,
                            Some(left),
                            alias,
                        ));
                    }
                }
            }
        }
        let p = program(functions);
        let mut old = Native::new(&p, false, true);
        let mut new = Native::new(&p, true, true);
        let values = if width == 1 {
            (0..=255).collect()
        } else {
            corpus(width)
        };
        for signed in [false, true] {
            for left in [false, true] {
                for count in 0..width * 8 {
                    for alias in 0..3 {
                        let name = format!(
                            "s{}_{}_{}_{}",
                            u8::from(signed),
                            u8::from(left),
                            count,
                            alias
                        );
                        for &value in &values {
                            let expected = expected_shift(value, width, signed, count as u8, left);
                            assert_eq!(
                                old.call(&name, value, usize::from(width)),
                                expected,
                                "old {name} {value:#x}"
                            );
                            assert_eq!(
                                new.call(&name, value, usize::from(width)),
                                expected,
                                "new {name} {value:#x}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn rotations_cover_every_count_and_in_place_destination() {
    for width in [1u16, 2, 4] {
        let p = program(
            (1..width * 8)
                .flat_map(|count| {
                    [0usize, 2].map(move |alias| {
                        kernel(
                            &format!("r{count}_{alias}"),
                            width,
                            false,
                            count as u8,
                            None,
                            alias,
                        )
                    })
                })
                .collect(),
        );
        let mut old = Native::new(&p, false, true);
        let mut new = Native::new(&p, true, true);
        let values = if width == 1 {
            (0..=255).collect()
        } else {
            corpus(width)
        };
        for count in 1..width * 8 {
            for alias in [0, 2] {
                let name = format!("r{count}_{alias}");
                for &value in &values {
                    let expected = expected_rotate(value, width, count as u8);
                    assert_eq!(old.call(&name, value, usize::from(width)), expected);
                    assert_eq!(
                        new.call(&name, value, usize::from(width)),
                        expected,
                        "{name} {value:#x}"
                    );
                }
            }
        }
    }
}

#[test]
fn high_bit_extraction_is_exhaustive_for_every_word_and_sign() {
    let p = program(vec![
        kernel("unsigned_top", 2, false, 15, Some(false), 0),
        kernel("signed_top", 2, true, 15, Some(false), 2),
    ]);
    for cfg in [false, true] {
        let mut native = Native::new(&p, true, cfg);
        for value in 0..=65535u32 {
            assert_eq!(native.call("unsigned_top", value, 2), value >> 15);
            assert_eq!(
                native.call("signed_top", value, 2),
                if value & 0x8000 == 0 { 0 } else { 65535 }
            );
        }
    }
}

fn product_function(name: &str, widen: bool, alias: usize) -> Function {
    let dst = if widen { 4 } else { alias };
    let mut values = vec![
        ValueType::BYTE,
        ValueType::BYTE,
        ValueType::WORD,
        ValueType::WORD,
        ValueType::WORD,
    ];
    if !widen {
        values[4] = ValueType::BYTE;
    }
    Function {
        name: name.into(),
        params: vec![0, 1],
        return_type: Some(if widen {
            ValueType::WORD
        } else {
            ValueType::BYTE
        }),
        locals: vec![local(1), local(1)],
        values,
        instructions: vec![
            Inst::Address {
                dst: 2,
                address: Address::Local(0),
            },
            Inst::Address {
                dst: 3,
                address: Address::Local(1),
            },
            Inst::Load {
                dst: 0,
                address: 2,
                volatile: false,
            },
            Inst::Load {
                dst: 1,
                address: 3,
                volatile: false,
            },
            if widen {
                Inst::WideningMul {
                    dst,
                    lhs: 0,
                    rhs: 1,
                }
            } else {
                Inst::Binary {
                    dst,
                    op: Binary::Mul,
                    lhs: 0,
                    rhs: 1,
                }
            },
            Inst::Return(Some(dst)),
        ],
    }
}

#[test]
fn a_single_byte_product_does_not_need_a_helper_call() {
    for (widen, width, mask) in [(true, 2, 65535), (false, 1, 255)] {
        let p = program(vec![product_function("product", widen, 0)]);
        let mut native = Native::new(&p, true, true);
        assert!(!native.labels.contains_key("__eb_z80_w2u"));
        for left in 0..=255u32 {
            for right in 0..=255u32 {
                native.put("product", 0, left, 1);
                native.put("product", 1, right, 1);
                native.cpu.call(native.labels["product"]).unwrap();
                assert_eq!(native.result("product", width), (left * right) & mask);
            }
        }
    }
}

#[test]
fn register_product_matches_all_65536_pairs_and_handwritten_multiplication() {
    let p = program(vec![
        product_function("full", true, 4),
        product_function("low_left", false, 0),
        product_function("low_right", false, 1),
    ]);
    let mut old = Native::new(&p, false, true);
    let mut new = Native::new(&p, true, true);
    let mut compact = Native::with_options(
        &p,
        z80::backend::EmitOptions {
            outline: true,
            ..z80::backend::EmitOptions::default()
        },
    );
    // Independent shift/add routine: B is the multiplier, DE the multiplicand,
    // C counts iterations. This differs from the compiler's fused HL method.
    let hand = [
        0x21, 0, 0, 0x0e, 8, 0xcb, 0x38, 0x30, 1, 0x19, 0xcb, 0x23, 0xcb, 0x12, 0x0d, 0x20, 0xf4,
        0xc9,
    ];
    let mut reference = Cpu::new(&hand, 0xe100);
    reference.add_code(
        &[
            0x3a, 0x00, 0xd0, 0x47, 0x3a, 0x01, 0xd0, 0x5f, 0x16, 0, 0xcd, 0x00, 0xe1, 0x22, 0x02,
            0xd0, 0xc9,
        ],
        0xe000,
    );
    reference.allow_memory(0xd000, 4);
    let mut old_cycles = 0u64;
    let mut new_cycles = 0u64;
    let mut compact_cycles = 0u64;
    for left in 0..=255u32 {
        for right in 0..=255u32 {
            reference.memory[0xd000] = left as u8;
            reference.memory[0xd001] = right as u8;
            reference.call(0xe000).unwrap();
            assert_eq!(
                u16::from_le_bytes([reference.memory[0xd002], reference.memory[0xd003]]) as u32,
                left * right
            );
            for (name, width) in [("full", 2), ("low_left", 1), ("low_right", 1)] {
                for native in [&mut old, &mut new, &mut compact] {
                    native.put(name, 0, left, 1);
                    native.put(name, 1, right, 1);
                    native.cpu.call(native.labels[name]).unwrap();
                    assert_eq!(
                        native.result(name, width),
                        (left * right) & if width == 1 { 255 } else { 65535 },
                        "{name}({left},{right})"
                    );
                }
                if name == "full" {
                    old_cycles += old.cpu.cycles;
                    new_cycles += new.cpu.cycles;
                    compact_cycles += compact.cpu.cycles;
                }
            }
        }
    }
    assert!(new.bytes < old.bytes);
    assert!(new_cycles < old_cycles);
    eprintln!("8x8→16 complete fixture CODE old={} new={}; exhaustive full-product mean T-states old={} new={}",old.bytes,new.bytes,old_cycles/65536,new_cycles/65536);
    assert!(compact.labels.contains_key("__eb_z80_w2u_repeat"));
    assert!(!new.labels.contains_key("__eb_z80_w2u_repeat"));
    assert!(new_cycles < compact_cycles);
    assert!(compact.bytes < new.bytes);
    // The size build may additionally share tails among the three ABI
    // wrappers. Measure the multiply itself, through its final RET.
    let fast_body = new.labels["__eb_z80_w2u_skip7"] - new.labels["__eb_z80_w2u"] + 1;
    let small_body = compact.labels["__eb_z80_w2u_skip0"] - compact.labels["__eb_z80_w2u"] + 3;
    assert_eq!((fast_body, small_body), (35, 11));
}

#[test]
fn direct_and_mutable_pointer_dword_loads_capture_shifted_overlap_before_writes() {
    for dynamic in [false, true] {
        for offset in -3i16..=3 {
            let mut f = kernel("overlap", 4, false, 0, Some(true), 0);
            f.values = vec![
                ty(4, false),
                ValueType::WORD,
                ValueType::WORD,
                ValueType::WORD,
            ];
            f.instructions = vec![
                Inst::Const {
                    dst: 0,
                    value: 0x9a765432,
                },
                Inst::Address {
                    dst: 1,
                    address: Address::Value(0),
                },
                Inst::Const {
                    dst: 2,
                    value: offset as u16 as u32,
                },
                Inst::Binary {
                    dst: 3,
                    op: Binary::Add,
                    lhs: 1,
                    rhs: 2,
                },
            ];
            if dynamic {
                f.locals.push(local(2));
                f.instructions.extend([
                    Inst::Address {
                        dst: 2,
                        address: Address::Local(1),
                    },
                    Inst::Store {
                        address: 2,
                        src: 3,
                        volatile: false,
                    },
                    Inst::Load {
                        dst: 3,
                        address: 2,
                        volatile: false,
                    },
                ]);
            }
            f.instructions.extend([
                // Take the snapshot at a real block entry. An unreferenced
                // label can disappear during fallthrough cleanup.
                Inst::Branch {
                    condition: 3,
                    yes: 77,
                    no: 76,
                },
                Inst::Label(76),
                Inst::Trap { site: 1 },
                Inst::Label(77),
                Inst::Load {
                    dst: 0,
                    address: 3,
                    volatile: false,
                },
                Inst::Return(Some(0)),
            ]);
            let p = program(vec![f]);
            for enabled in [false, true] {
                let mut native = Native::new(&p, enabled, true);
                let boundary = native.labels["__eb_label_overlap_b77"];
                let source = native.labels["__eb_value_overlap_0"].wrapping_add_signed(offset);
                native.cpu.pc = native.labels["overlap"];
                native.cpu.sp = 0xfffc;
                native.cpu.memory[0xfffc] = 0xff;
                native.cpu.memory[0xfffd] = 0xff;
                while native.cpu.pc != boundary {
                    assert!(native.cpu.steps < 1000, "overlap load was never reached");
                    native.cpu.step().unwrap();
                }
                let mut expected = [0; 4];
                expected.copy_from_slice(
                    &native.cpu.memory[usize::from(source)..usize::from(source) + 4],
                );
                while native.cpu.pc != 0xffff {
                    assert!(native.cpu.steps < 10000, "overlap load did not return");
                    native.cpu.step().unwrap();
                }
                assert_eq!(
                    native.result("overlap", 4),
                    u32::from_le_bytes(expected),
                    "dynamic={dynamic} offset={offset} enabled={enabled}"
                );
            }
        }
    }
}

#[test]
fn rotate_and_bit_probe_costs_approach_handwritten_register_code() {
    let p = program(vec![
        kernel("rotate_one", 4, false, 1, None, 2),
        kernel("top_bit", 4, false, 31, Some(false), 2),
    ]);
    let mut old = Native::new(&p, false, true);
    let mut new = Native::new(&p, true, true);
    let mut sums = [[0u64; 2]; 2];
    for value in corpus(4) {
        for (index, name) in ["rotate_one", "top_bit"].iter().enumerate() {
            let a = old.call(name, value, 4);
            let b = new.call(name, value, 4);
            assert_eq!(a, b);
            sums[0][index] += old.cpu.cycles;
            sums[1][index] += new.cpu.cycles;
        }
    }
    assert!(new.bytes < old.bytes);
    for (new_sum, old_sum) in sums[1].iter().zip(sums[0].iter()) {
        assert!(new_sum < old_sum);
    }
    // Compare the register-only rotation sequence against independently
    // assembled CB rotations for every byte pattern in each source position.
    let hand = [
        0x7a, 0x07, 0xcb, 0x15, 0xcb, 0x14, 0xcb, 0x13, 0xcb, 0x12, 0xc9,
    ];
    let mut cpu = Cpu::new(&hand, 0xe100);
    cpu.allow_memory(0xd000, 8);
    cpu.add_code(
        &[
            0x2a, 0, 0xd0, 0xed, 0x5b, 2, 0xd0, 0xcd, 0, 0xe1, 0x22, 4, 0xd0, 0xed, 0x53, 6, 0xd0,
            0xc9,
        ],
        0xe000,
    );
    for byte in 0..4 {
        for value in 0..=255u32 {
            let value = value << (byte * 8);
            cpu.memory[0xd000..0xd004].copy_from_slice(&value.to_le_bytes());
            cpu.call(0xe000).unwrap();
            assert_eq!(
                u32::from_le_bytes(cpu.memory[0xd004..0xd008].try_into().unwrap()),
                value.rotate_left(1)
            );
        }
    }
    eprintln!(
        "rotate/probe fixture CODE old={} new={}; corpus cycle totals old={:?} new={:?}",
        old.bytes, new.bytes, sums[0], sums[1]
    );
}
