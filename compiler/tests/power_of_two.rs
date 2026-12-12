//! Execute power-of-two arithmetic as real 6502 bytes. Rust integer arithmetic
//! is the independent oracle; small handwritten routines use the exact same
//! argument/result memory ABI and separately establish code-size/cycle costs.
mod support;

use eightbit_c::c99::{self, ir::*};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::Cpu;

static NEXT: AtomicUsize = AtomicUsize::new(0);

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
    assembly: String,
    code_bytes: usize,
    calls: usize,
}

fn number_field(manifest: &str, name: &str) -> usize {
    manifest
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|value| value.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}

impl Native {
    fn new(source: &str, optimized: bool) -> Self {
        let program = c99::compile(source, &[], &[], optimized).unwrap();
        Self::program(program, "")
    }

    fn program(program: Program, extra_assembly: &str) -> Self {
        let assembly = c99::backend::emit(&program).unwrap();
        Self::assembled(program, assembly, extra_assembly)
    }

    fn assembled(program: Program, mut assembly: String, extra_assembly: &str) -> Self {
        c99::verify::verify(&program).unwrap();
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "power-of-two-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&directory).unwrap();
        let abi = program
            .functions
            .iter()
            .map(|function| {
                (
                    function.name.clone(),
                    Abi {
                        arguments: function
                            .params
                            .iter()
                            .map(|&local| usize::from(function.locals[local].size))
                            .collect(),
                        result: function.return_type.map_or(0, |ty| usize::from(ty.size)),
                    },
                )
            })
            .collect();
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(extra_assembly);
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots)
            .unwrap_or_else(|error| panic!("{error}; artifacts {}", directory.display()));
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = number_field(&manifest, "rom_origin");
        let code_bytes = number_field(&manifest, "code_bytes");
        let symbols = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                (fields.len() == 3 && fields[0] == "al").then(|| {
                    (
                        fields[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(fields[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let mut cpu = Cpu::new(&fs::read(binary).unwrap(), origin as u16);
        cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        cpu.memory[0x200..origin].fill(0);
        let data = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        Self {
            cpu,
            symbols,
            abi,
            directory,
            assembly,
            code_bytes,
            calls: 0,
        }
    }

    fn call(&mut self, name: &str, arguments: &[u32]) -> u32 {
        self.calls += 1;
        let abi = &self.abi[name];
        assert_eq!(arguments.len(), abi.arguments.len(), "{name}");
        for (index, (&value, &width)) in arguments.iter().zip(&abi.arguments).enumerate() {
            let start = usize::from(self.symbols[&format!("{name}__arg{index}")]);
            self.cpu.memory[start..start + width].copy_from_slice(&value.to_le_bytes()[..width]);
        }
        self.cpu
            .call(self.symbols[name], &[])
            .unwrap_or_else(|error| panic!("{name}({arguments:?}): {error}"));
        let start = usize::from(self.symbols[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..abi.result].copy_from_slice(&self.cpu.memory[start..start + abi.result]);
        u32::from_le_bytes(bytes)
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        if std::env::var_os("EIGHTBIT_POWER_COUNTS").is_some() {
            eprintln!(
                "Power-of-two executions: {} ({})",
                self.calls,
                std::thread::current().name().unwrap_or("unnamed")
            );
        }
        if std::thread::panicking() {
            eprintln!(
                "Retained power-of-two artifacts: {}",
                self.directory.display()
            );
        } else {
            fs::remove_dir_all(&self.directory).unwrap();
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Mul,
    Div,
    Mod,
}
impl Op {
    fn symbol(self) -> &'static str {
        match self {
            Self::Mul => "*",
            Self::Div => "/",
            Self::Mod => "%",
        }
    }
    fn ir(self) -> Binary {
        match self {
            Self::Mul => Binary::Mul,
            Self::Div => Binary::Div,
            Self::Mod => Binary::Mod,
        }
    }
}

struct Case {
    name: String,
    width: u16,
    signed: bool,
    op: Op,
    constant: i64,
    left: bool,
}

impl Case {
    fn ctype(&self) -> String {
        format!(
            "{}int{}_t",
            if self.signed { "" } else { "u" },
            self.width * 8
        )
    }
    fn declaration(&self) -> String {
        let ty = self.ctype();
        let suffix = if self.width == 4 {
            if self.signed {
                "L"
            } else {
                "UL"
            }
        } else if self.signed {
            ""
        } else {
            "u"
        };
        let constant = format!("({}{suffix})", self.constant);
        let (left, right) = if self.left {
            (constant.as_str(), "x")
        } else {
            ("x", constant.as_str())
        };
        format!(
            "{ty} {}({ty} x) {{ return ({ty})({left} {} {right}); }}\n",
            self.name,
            self.op.symbol()
        )
    }
    fn expected(&self, bits: u32) -> Option<u32> {
        let width = u32::from(self.width) * 8;
        let mask = (1u64 << width) - 1;
        if self.signed {
            let sign = 1i64 << (width - 1);
            let value = ((i64::from(bits) & mask as i64) ^ sign) - sign;
            let constant = self.constant;
            if value == -sign && constant == -1 && !matches!(self.op, Op::Mul) {
                return None;
            }
            let result = match self.op {
                Op::Mul => value * constant,
                Op::Div => value / constant,
                Op::Mod => value % constant,
            };
            // Only C-defined signed domains: no overflow or out-of-range
            // narrowing conversion, including MIN / -1.
            if result < -sign || result >= sign {
                return None;
            }
            Some((result as u64 & mask) as u32)
        } else {
            let value = u64::from(bits) & mask;
            let constant = self.constant as u64;
            Some(
                (match self.op {
                    Op::Mul => value * constant,
                    Op::Div => value / constant,
                    Op::Mod => value % constant,
                } & mask) as u32,
            )
        }
    }
}

fn cases(width: u16, powers: &[i64], fallback: bool) -> Vec<Case> {
    let mut result = Vec::new();
    for signed in [false, true] {
        let mut constants = vec![0];
        constants.extend_from_slice(powers);
        if fallback {
            constants.extend_from_slice(&[3, 10]);
            if signed {
                constants.extend_from_slice(&[-1, -8, -3]);
            }
        }
        for constant in constants {
            if signed && constant >= 1i64 << (width * 8 - 1) && width != 1 {
                continue;
            }
            for op in [Op::Mul, Op::Div, Op::Mod] {
                if constant == 0 && !matches!(op, Op::Mul) {
                    continue;
                }
                for left in [false, true] {
                    if left && !matches!(op, Op::Mul) {
                        continue;
                    }
                    result.push(Case {
                        name: format!("case{}", result.len()),
                        width,
                        signed,
                        op,
                        constant,
                        left,
                    });
                }
            }
        }
    }
    result
}

fn source(cases: &[Case]) -> String {
    let mut source = "#include <stdint.h>\n".to_string();
    for case in cases {
        source.push_str(&case.declaration());
    }
    source
}

#[test]
fn every_byte_matches_c_promotions_signed_rounding_and_constant_operand_order() {
    let cases = cases(1, &[1, 2, 4, 8, 16, 32, 64, 128], true);
    let source = source(&cases);
    for optimized in [false, true] {
        let mut native = Native::new(&source, optimized);
        for case in &cases {
            for value in 0..=255 {
                if let Some(expected) = case.expected(value) {
                    assert_eq!(
                        native.call(&case.name, &[value]),
                        expected,
                        "{} value={value}, optimized={optimized}",
                        case.declaration()
                    );
                }
            }
        }
    }
}

#[test]
fn exhaustive_word_quotients_and_remainders_round_toward_zero() {
    let cases: Vec<_> = cases(2, &[1, 8, 256], false)
        .into_iter()
        .filter(|case| !matches!(case.op, Op::Mul))
        .collect();
    let source = source(&cases);
    for optimized in [false, true] {
        let mut native = Native::new(&source, optimized);
        for case in &cases {
            for value in 0..=65535 {
                assert_eq!(
                    native.call(&case.name, &[value]),
                    case.expected(value).unwrap(),
                    "{} bits={value:#06x}, optimized={optimized}",
                    case.declaration()
                );
            }
        }
    }
}

fn boundary_values(width: u16) -> Vec<u32> {
    let bits = u32::from(width) * 8;
    let mask = ((1u64 << bits) - 1) as u32;
    let mut values = vec![0, 1, 2, 3, 7, 8, 9, mask, mask - 1, mask - 7, mask - 8];
    for shift in 1..bits {
        let value = 1u32 << shift;
        for delta in -9i64..=9 {
            values.push((i64::from(value) + delta) as u32 & mask);
            values.push((-(i64::from(value) + delta)) as u32 & mask);
        }
    }
    let mut random = 0x1729_6502u32;
    for _ in 0..1024 {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        values.push(random & mask);
    }
    values.sort_unstable();
    values.dedup();
    values
}

#[test]
fn word_and_dword_boundaries_random_values_and_fallback_divisors() {
    for width in [2, 4] {
        let powers: &[i64] = if width == 2 {
            &[1, 2, 8, 128, 256, 16384, 32768]
        } else {
            &[1, 2, 8, 128, 256, 65536, 1073741824, 2147483648]
        };
        let cases = cases(width, powers, true);
        let source = source(&cases);
        let values = boundary_values(width);
        for optimized in [false, true] {
            let mut native = Native::new(&source, optimized);
            for case in &cases {
                for &value in &values {
                    if let Some(expected) = case.expected(value) {
                        assert_eq!(
                            native.call(&case.name, &[value]),
                            expected,
                            "{} bits={value:#010x}, optimized={optimized}",
                            case.declaration()
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn direct_scalar_ir_preserves_an_in_place_dividend_and_its_sign() {
    // C promotes these operations to int16; direct typed IR separately covers
    // the backend's byte operations, including a reused (non-SSA) destination.
    for width in [1, 2, 4] {
        let powers: &[i64] = match width {
            1 => &[1, 2, 8, 64, 128],
            2 => &[1, 8, 256, 16384, 32768],
            _ => &[1, 8, 256, 65536, 1073741824, 2147483648],
        };
        let cases: Vec<_> = cases(width, powers, false)
            .into_iter()
            .filter(|case| !case.signed || case.constant < 1i64 << (width * 8 - 1))
            .collect();
        let values: Vec<_> = if width == 1 {
            (0..=255).collect()
        } else {
            boundary_values(width)
        };
        let functions = cases
            .iter()
            .map(|case| {
                let ty = ValueType {
                    size: width,
                    signed: case.signed,
                };
                let (lhs, rhs) = if case.left { (2, 1) } else { (1, 2) };
                Function {
                    name: case.name.clone(),
                    params: vec![0],
                    return_type: Some(ty),
                    locals: vec![Local {
                        name: "x".into(),
                        size: width,
                        alignment: 1,
                        volatile: false,
                    }],
                    values: vec![ValueType::WORD, ty, ty],
                    instructions: vec![
                        Inst::Address {
                            dst: 0,
                            address: Address::Local(0),
                        },
                        Inst::Load {
                            dst: 1,
                            address: 0,
                            volatile: false,
                        },
                        Inst::Const {
                            dst: 2,
                            value: case.constant as u32,
                        },
                        Inst::Binary {
                            dst: 1,
                            op: case.op.ir(),
                            lhs,
                            rhs,
                        },
                        Inst::Return(Some(1)),
                    ],
                }
            })
            .collect();
        let program = Program {
            objects: vec![],
            functions,
            roots: cases.iter().map(|case| case.name.clone()).collect(),
        };
        for optimized in [false, true] {
            let mut program = program.clone();
            if optimized {
                c99::opt::optimize(&mut program).unwrap();
            }
            let mut native = Native::program(program, "");
            for case in &cases {
                for &value in &values {
                    if let Some(expected) = case.expected(value) {
                        assert_eq!(
                            native.call(&case.name, &[value]),
                            expected,
                            "in-place IR {} value={value}, optimized={optimized}",
                            case.declaration()
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn powers_omit_generic_helpers_and_negative_nonpowers_keep_the_fallback() {
    for width in [1, 2, 4] {
        let powers: &[i64] = match width {
            1 => &[1, 2, 8, 64, 128],
            2 => &[1, 2, 8, 256, 16384, 32768],
            _ => &[1, 2, 8, 256, 65536, 1073741824, 2147483648],
        };
        let source = source(&cases(width, powers, false));
        for optimized in [false, true] {
            let program = c99::compile(&source, &[], &[], optimized).unwrap();
            let assembly = c99::backend::emit(&program).unwrap();
            assert!(
                !assembly.contains("jsr __eb_mul")
                    && !assembly.contains("jsr __eb_div")
                    && !assembly.contains("jsr __eb_sdiv"),
                "retained arithmetic helper width={width}, optimized={optimized}"
            );
        }
    }
    let source = "#include <stdint.h>\nuint16_t divide_three(uint16_t x) { return x / 3u; }\nint16_t negative(int16_t x) { return x / -8; }\nuint16_t multiply_seven(uint16_t x) { return x * 7u; }\n";
    let program = c99::compile(source, &[], &[], true).unwrap();
    let assembly = c99::backend::emit(&program).unwrap();
    for helper in ["jsr __eb_mul2", "jsr __eb_div2", "jsr __eb_sdiv2"] {
        assert!(
            assembly.contains(helper),
            "non-power fallback omitted {helper}"
        );
    }
}

#[test]
fn shared_shift_lowering_keeps_variable_counts_and_accumulator_signs() {
    // The power-of-two path shares its low-level shifter with variable shifts.
    // Test that path too, especially zero counts and an in-place byte in A.
    for width in [1, 2, 4] {
        let mut functions = Vec::new();
        for signed in [false, true] {
            for op in [Binary::Shl, Binary::Shr] {
                let ty = ValueType {
                    size: width,
                    signed,
                };
                functions.push(Function {
                    name: format!("shift{}{}", u8::from(signed), u8::from(op == Binary::Shr)),
                    params: vec![0, 1],
                    return_type: Some(ty),
                    locals: vec![
                        Local {
                            name: "value".into(),
                            size: width,
                            alignment: 1,
                            volatile: false,
                        },
                        Local {
                            name: "count".into(),
                            size: 1,
                            alignment: 1,
                            volatile: false,
                        },
                    ],
                    values: vec![ValueType::WORD, ty, ValueType::WORD, ValueType::BYTE],
                    instructions: vec![
                        Inst::Address {
                            dst: 0,
                            address: Address::Local(0),
                        },
                        Inst::Load {
                            dst: 1,
                            address: 0,
                            volatile: false,
                        },
                        Inst::Address {
                            dst: 2,
                            address: Address::Local(1),
                        },
                        Inst::Load {
                            dst: 3,
                            address: 2,
                            volatile: false,
                        },
                        Inst::Binary {
                            dst: 1,
                            op,
                            lhs: 1,
                            rhs: 3,
                        },
                        Inst::Return(Some(1)),
                    ],
                });
            }
        }
        let program = Program {
            roots: functions.iter().map(|f| f.name.clone()).collect(),
            objects: vec![],
            functions,
        };
        let mut native = Native::program(program, "");
        let bits = u32::from(width) * 8;
        let mask = (1u64 << bits) - 1;
        let sign = 1i64 << (bits - 1);
        let values: Vec<_> = if width == 1 {
            (0..=255).collect()
        } else {
            boundary_values(width)
        };
        for value in values {
            let signed = ((i64::from(value) & mask as i64) ^ sign) - sign;
            for count in 0..bits {
                assert_eq!(
                    native.call("shift00", &[value, count]),
                    ((u64::from(value) << count) & mask) as u32
                );
                assert_eq!(native.call("shift01", &[value, count]), value >> count);
                assert_eq!(
                    native.call("shift11", &[value, count]),
                    ((signed >> count) as u64 & mask) as u32
                );
                // Signed C left shift is only defined for nonnegative inputs
                // whose product remains representable.
                if signed >= 0 && signed << count < sign {
                    assert_eq!(
                        native.call("shift10", &[value, count]),
                        (signed << count) as u32
                    );
                }
            }
        }
    }
}

#[test]
fn strength_reduction_keeps_calls_volatile_reads_snapshots_and_accumulator_values() {
    let mut source = r#"
#include <stdint.h>
static uint8_t calls;
volatile uint8_t observed;
static uint32_t touch(uint32_t value) { ++calls; return value; }
uint32_t zero_left(uint32_t value) {
    calls = 0; uint32_t result = 0UL * touch(value); return result + calls;
}
uint32_t zero_right(uint32_t value) {
    calls = 0; uint32_t result = touch(value) * 0UL; return result + calls;
}
uint32_t mul_left(uint32_t value) {
    calls = 0; uint32_t result = 8UL * touch(value); return result ^ calls;
}
uint32_t div_once(uint32_t value) {
    calls = 0; uint32_t result = touch(value) / 8UL; return result ^ calls;
}
uint32_t mod_once(uint32_t value) {
    calls = 0; uint32_t result = touch(value) % 8UL; return result ^ calls;
}
uint32_t shared(uint32_t value) {
    uint32_t quotient = value / 8UL;
    uint32_t remainder = value % 8UL;
    return value ^ quotient ^ remainder;
}
uint32_t frozen(uint32_t value) {
    uint32_t local = value;
    uint32_t *pointer = &local;
    uint32_t snapshot = *pointer;
    *pointer = value ^ 0x87654321UL;
    return snapshot / 8UL ^ *pointer;
}
uint8_t cached_accumulator(uint8_t x, uint8_t y) {
    uint8_t product = (uint8_t)(x * 8u);
    uint8_t quotient = (uint8_t)(product / 8u);
    return (uint8_t)(x + y + product + quotient);
}
uint8_t volatile_zero(void) { return (uint8_t)(observed * 0u); }
uint8_t long_branch(uint8_t x, uint8_t flag) {
    uint8_t result = (uint8_t)(x * 8u);
    if (flag) {
"#
    .to_string();
    // Keep real volatile work between branch and join. This catches stale
    // instruction-byte accounting when accumulator shifts become one byte.
    for offset in 0..40 {
        source.push_str(&format!("observed = (uint8_t)(result + {offset}u);\n"));
    }
    source
        .push_str("result = (uint8_t)(result + observed);\n}\nreturn (uint8_t)(result / 8u);\n}\n");
    for optimized in [false, true] {
        let mut native = Native::new(&source, optimized);
        for value in boundary_values(4) {
            for (name, expected) in [
                ("zero_left", 1),
                ("zero_right", 1),
                ("mul_left", value.wrapping_mul(8) ^ 1),
                ("div_once", (value / 8) ^ 1),
                ("mod_once", (value % 8) ^ 1),
                ("shared", value ^ (value / 8) ^ (value % 8)),
                ("frozen", (value / 8) ^ (value ^ 0x87654321)),
            ] {
                assert_eq!(
                    native.call(name, &[value]),
                    expected,
                    "{name} value={value:#010x}, optimized={optimized}"
                );
            }
        }
        for x in 0..=255u32 {
            for y in [0, 1, 7, 128, 255] {
                let product = (x * 8) & 255;
                assert_eq!(
                    native.call("cached_accumulator", &[x, y]),
                    (x + y + product + product / 8) & 255
                );
            }
            for flag in [0, 1] {
                let product = (x * 8) & 255;
                let result = if flag == 0 {
                    product
                } else {
                    (product + ((product + 39) & 255)) & 255
                };
                assert_eq!(native.call("long_branch", &[x, flag]), result / 8);
            }
        }
        let observed = native.symbols["observed"];
        native.cpu.trace_user_memory(true);
        assert_eq!(native.call("volatile_zero", &[]), 0);
        assert_eq!(
            native
                .cpu
                .memory_accesses()
                .iter()
                .filter(|event| matches!(event,
            support::MemoryAccess::Read { address, .. } if *address == observed))
                .count(),
            1,
            "multiplication by zero must retain exactly one volatile read"
        );
    }
}

// Independent hand code, with arguments/results at the generated routine's
// exact addresses. A/X/Y are call-clobbered, arguments are preserved, and entry
// assumes binary mode just like the compiler ABI. Every result byte is written.
fn handwritten(width: u16, signed: bool, op: Op, constant: i64) -> &'static str {
    match (width, signed, op, constant) {
        (1, false, Op::Mul, 8) => "lda measure__arg0\nasl a\nasl a\nasl a\nsta measure__result\nrts\n",
        (1, false, Op::Div, 8) => "lda measure__arg0\nlsr a\nlsr a\nlsr a\nsta measure__result\nrts\n",
        (1, false, Op::Mod, 8) => "lda measure__arg0\nand #7\nsta measure__result\nrts\n",
        (2, false, Op::Mul, 8) => "lda measure__arg0+1\nsta measure__result+1\nlda measure__arg0\nasl a\nrol measure__result+1\nasl a\nrol measure__result+1\nasl a\nrol measure__result+1\nsta measure__result\nrts\n",
        (2, false, Op::Div, 8) => "lda measure__arg0\nsta measure__result\nlda measure__arg0+1\nlsr a\nror measure__result\nlsr a\nror measure__result\nlsr a\nror measure__result\nsta measure__result+1\nrts\n",
        (2, false, Op::Mod, 8) => "lda measure__arg0\nand #7\nsta measure__result\nlda #0\nsta measure__result+1\nrts\n",
        (2, true, Op::Div, 8) => "lda measure__arg0+1\ntax\nbpl hand_positive\nlda measure__arg0\nclc\nadc #7\nsta measure__result\ntxa\nadc #0\njmp hand_shift\nhand_positive:\nlda measure__arg0\nsta measure__result\ntxa\nhand_shift:\ncmp #$80\nror a\nror measure__result\ncmp #$80\nror a\nror measure__result\ncmp #$80\nror a\nror measure__result\nsta measure__result+1\nrts\n",
        (2, true, Op::Mod, 8) => "lda measure__arg0\nand #7\nsta measure__result\nbeq hand_positive\nlda measure__arg0+1\nbpl hand_positive\nlda measure__result\nsec\nsbc #8\nsta measure__result\nlda #$ff\nsta measure__result+1\nrts\nhand_positive:\nlda #0\nsta measure__result+1\nrts\n",
        (4, false, Op::Mul, 256) => "lda measure__arg0+2\nsta measure__result+3\nlda measure__arg0+1\nsta measure__result+2\nlda measure__arg0\nsta measure__result+1\nlda #0\nsta measure__result\nrts\n",
        (4, false, Op::Div, 256) => "lda measure__arg0+1\nsta measure__result\nlda measure__arg0+2\nsta measure__result+1\nlda measure__arg0+3\nsta measure__result+2\nlda #0\nsta measure__result+3\nrts\n",
        (4, false, Op::Mod, 256) => "lda measure__arg0\nsta measure__result\nlda #0\nsta measure__result+1\nsta measure__result+2\nsta measure__result+3\nrts\n",
        _ => panic!("no handwritten reference for this case"),
    }
}

fn baseline_assembly(source: &str, compiler: &Path) -> String {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "power-baseline-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&directory).unwrap();
    let input = directory.join("case.c");
    let output = directory.join("case.asm");
    fs::write(&input, source).unwrap();
    let result = Command::new(compiler)
        .args(["--whole-program", "--entry", "measure"])
        .arg(input)
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "baseline compiler: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let assembly = fs::read_to_string(output).unwrap();
    fs::remove_dir_all(directory).unwrap();
    assembly
}

#[derive(Default)]
struct Cost {
    min: Option<u64>,
    max: u64,
    total: u64,
    samples: usize,
}
impl Cost {
    fn record(&mut self, native: &Native) {
        let cycles = native.cpu.last_cycles();
        self.min = Some(self.min.map_or(cycles, |old| old.min(cycles)));
        self.max = self.max.max(cycles);
        self.total += cycles;
        self.samples += 1;
    }
    fn row(&self, name: &str, variant: &str, bytes: usize) -> String {
        format!(
            "{name},{variant},{bytes},{},{},{:.3},{}\n",
            self.min.unwrap(),
            self.max,
            self.total as f64 / self.samples as f64,
            self.samples
        )
    }
}

#[test]
fn handwritten_same_abi_routines_establish_measured_size_and_cycle_comparisons() {
    let mut report =
        "expression,variant,code_bytes,cycles_min,cycles_max,cycles_mean,samples\n".to_string();
    let baseline = std::env::var_os("EIGHTBIT_POWER_BASELINE_COMPILER").map(PathBuf::from);
    for (width, signed, op, constant, hand_bytes) in [
        (1, false, Op::Mul, 8, 10),
        (1, false, Op::Div, 8, 10),
        (1, false, Op::Mod, 8, 9),
        (2, false, Op::Mul, 8, 25),
        (2, false, Op::Div, 8, 25),
        (2, false, Op::Mod, 8, 14),
        (2, true, Op::Div, 8, 50),
        (2, true, Op::Mod, 8, 36),
        (4, false, Op::Mul, 256, 24),
        (4, false, Op::Div, 256, 24),
        (4, false, Op::Mod, 256, 18),
    ] {
        let case = Case {
            name: "measure".into(),
            width,
            signed,
            op,
            constant,
            left: false,
        };
        let source = source(std::slice::from_ref(&case));
        let program = c99::compile(&source, &[], &["measure".into()], true).unwrap();
        let hand = format!(".export hand_measure, hand_end, hand_measure__arg0, hand_measure__result\nhand_measure__arg0 = measure__arg0\nhand_measure__result = measure__result\nhand_measure:\n{}hand_end:\n", handwritten(width, signed, op, constant));
        let mut native = Native::program(program.clone(), &hand);
        assert!(
            !native.assembly.contains("jsr __eb_mul")
                && !native.assembly.contains("jsr __eb_div")
                && !native.assembly.contains("jsr __eb_sdiv"),
            "power-of-two operation retained generic helper: {}",
            case.declaration()
        );
        let generated_bytes =
            usize::from(native.symbols["generated_end"] - native.symbols["measure"]);
        let measured_hand =
            usize::from(native.symbols["hand_end"] - native.symbols["hand_measure"]);
        assert_eq!(
            measured_hand,
            hand_bytes,
            "independent handwritten byte count: {}",
            case.declaration()
        );
        assert_eq!(native.code_bytes, generated_bytes + measured_hand);
        native
            .abi
            .insert("hand_measure".into(), native.abi["measure"].clone());
        let mut before = baseline
            .as_ref()
            .map(|compiler| Native::assembled(program, baseline_assembly(&source, compiler), ""));
        let mut generated_cost = Cost::default();
        let mut hand_cost = Cost::default();
        let mut baseline_cost = Cost::default();
        let values: Vec<_> = if width == 1 {
            (0..=255).collect()
        } else {
            boundary_values(width)
        };
        for value in values {
            let expected = case.expected(value).unwrap();
            assert_eq!(
                native.call("measure", &[value]),
                expected,
                "generated {} {value:#x}",
                case.declaration()
            );
            generated_cost.record(&native);
            assert_eq!(
                native.call("hand_measure", &[value]),
                expected,
                "handwritten {} {value:#x}",
                case.declaration()
            );
            hand_cost.record(&native);
            if let Some(before) = &mut before {
                assert_eq!(
                    before.call("measure", &[value]),
                    expected,
                    "baseline {} {value:#x}",
                    case.declaration()
                );
                baseline_cost.record(before);
            }
        }
        let name = format!("{} {} {constant}", case.ctype(), op.symbol());
        report.push_str(&generated_cost.row(&name, "current", generated_bytes));
        report.push_str(&hand_cost.row(&name, "handwritten", hand_bytes));
        if let Some(before) = &before {
            report.push_str(&baseline_cost.row(
                &name,
                "baseline_including_helpers",
                before.code_bytes,
            ));
            assert!(
                generated_bytes < before.code_bytes,
                "no code-size improvement for {name}"
            );
            assert!(
                generated_cost.total < baseline_cost.total,
                "no measured cycle improvement for {name}"
            );
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/power-of-two-costs.csv");
    fs::write(&path, &report).unwrap();
    eprintln!("{report}Power-of-two costs: {}", path.display());
}
