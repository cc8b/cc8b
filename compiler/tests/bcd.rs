//! Width-specific packed-decimal helpers checked against decimal arithmetic
//! and an independent Z80 DAA table, on host C and assembled native 6502.
mod support;

use eightbit_c::c99::{
    self,
    ir::{Address, Binary, Function, Inst, Local, Program, ValueType},
};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const SOURCE: &str = r#"
#include <cc8b.h>
#include <cc8b.h>
uint8_t add8(uint8_t left,uint8_t right){return eb_bcd_add8(left,right);}
uint16_t add16(uint16_t left,uint16_t right){return eb_bcd_add16(left,right);}
uint32_t add24(uint32_t left,uint32_t right){return eb_bcd_add24(left,right);}
uint32_t add32(uint32_t left,uint32_t right){return eb_bcd_add32(left,right);}
"#;
const VOLATILE_SOURCE: &str = r#"
#include <cc8b.h>
volatile uint32_t supplied[2];
volatile uint8_t reads[2];
static uint32_t take(uint8_t index){reads[index]=(uint8_t)(reads[index]+1u);return supplied[index];}
uint8_t add8(uint8_t left,uint8_t right){(void)left;(void)right;return eb_bcd_add8((uint8_t)take(0u),(uint8_t)take(1u));}
uint16_t add16(uint16_t left,uint16_t right){(void)left;(void)right;return eb_bcd_add16((uint16_t)take(0u),(uint16_t)take(1u));}
uint32_t add24(uint32_t left,uint32_t right){(void)left;(void)right;return eb_bcd_add24(take(0u),take(1u));}
uint32_t add32(uint32_t left,uint32_t right){(void)left;(void)right;return eb_bcd_add32(take(0u),take(1u));}
"#;

fn directory(kind: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "bcd-{}-{}-{kind}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&path).unwrap();
    path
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
fn field(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|value| value.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
fn entry(width: u8) -> String {
    format!("add{}", width * 8)
}
fn roots(widths: &[u8]) -> Vec<String> {
    widths.iter().map(|&w| entry(w)).collect()
}

#[path = "support/packed_decimal.rs"]
mod packed_decimal;
use packed_decimal::{decimal_adjust, raw_add};

fn packed(mut decimal: u64) -> u32 {
    let mut value = 0;
    let mut shift = 0;
    while decimal != 0 {
        value |= ((decimal % 10) as u32) << shift;
        decimal /= 10;
        shift += 4;
    }
    value
}
fn decimal(width: u8, value: u32) -> Option<u64> {
    let mut result = 0;
    let mut place = 1;
    for digit in 0..width * 2 {
        let nibble = (value >> (digit * 4)) & 15;
        if nibble > 9 {
            return None;
        }
        result += u64::from(nibble) * place;
        place *= 10;
    }
    Some(result)
}
#[derive(Clone, Copy, Debug)]
struct Case {
    width: u8,
    left: u32,
    right: u32,
    expected: u32,
}
fn raw_case(width: u8, left: u32, right: u32) -> Case {
    let expected = raw_add(width, left, right);
    if let (Some(a), Some(b)) = (decimal(width, left), decimal(width, right)) {
        assert_eq!(expected, packed((a + b) % 100u64.pow(u32::from(width))));
    }
    Case {
        width,
        left,
        right,
        expected,
    }
}
fn numeric_case(width: u8, left: u64, right: u64) -> Case {
    let expected = packed((left + right) % 100u64.pow(u32::from(width)));
    let left = packed(left);
    let right = packed(right);
    assert_eq!(raw_add(width, left, right), expected);
    Case {
        width,
        left,
        right,
        expected,
    }
}
fn next(seed: &mut u32) -> u32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    *seed
}
fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for left in 0..=255 {
        for right in 0..=255 {
            cases.push(raw_case(1, left, right));
        }
    }
    let mut seed = 0x8bc0_6502;
    for width in 2..=4 {
        let modulus = 100u64.pow(u32::from(width));
        let mut boundaries: Vec<_> = [
            0,
            1,
            2,
            8,
            9,
            10,
            11,
            49,
            50,
            89,
            90,
            98,
            99,
            100,
            101,
            999,
            1000,
            9999,
            10000,
            99999,
            100000,
            999999,
            1000000,
            9999999,
            10000000,
            modulus - 2,
            modulus - 1,
        ]
        .into_iter()
        .filter(|&n| n < modulus)
        .collect();
        boundaries.sort_unstable();
        boundaries.dedup();
        for &a in &boundaries {
            for &b in &boundaries {
                cases.push(numeric_case(width, a, b));
            }
        }
        for _ in 0..1024 {
            cases.push(numeric_case(
                width,
                u64::from(next(&mut seed)) % modulus,
                u64::from(next(&mut seed)) % modulus,
            ));
            cases.push(raw_case(width, next(&mut seed), next(&mut seed)));
        }
        // Place every raw left byte against correction-boundary right bytes at
        // each position, with and without a carry generated by lower bytes.
        // Higher 0x99 bytes propagate that carry through the remaining width.
        for position in 0..width {
            for incoming in [false, true] {
                if incoming && position == 0 {
                    continue;
                }
                for a in 0..=255u32 {
                    for b in [0, 9, 10, 15, 0x90, 0x99, 0x9a, 0xff] {
                        let mut left = a << (position * 8);
                        let mut right = b << (position * 8);
                        for byte in position + 1..width {
                            left |= 0x99 << (byte * 8);
                        }
                        if incoming {
                            for byte in 0..position {
                                left |= 0x99 << (byte * 8);
                            }
                            right |= 1;
                        }
                        cases.push(raw_case(width, left, right));
                    }
                }
            }
        }
    }
    // The unused upper input byte of the 24-bit method must never contribute
    // to its result, including carry out of the highest significant byte.
    for upper in 0..=255u32 {
        cases.push(raw_case(
            3,
            (upper << 24) | 0x999999,
            ((255 - upper) << 24) | 1,
        ));
        cases.push(raw_case(
            3,
            (upper << 24) | 0xfa9aaf,
            ((255 - upper) << 24) | 0x8fa6c1,
        ));
    }
    cases
}

fn incoming_carry_cases() -> Vec<Case> {
    (0..=255)
        .flat_map(|left| {
            (0..=255).map(move |right| raw_case(2, (left << 8) | 0x99, (right << 8) | 1))
        })
        .collect()
}

struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    directory: PathBuf,
    code_bytes: usize,
}
impl Native {
    fn new(optimized: bool) -> Self {
        Self::compile(SOURCE, &roots(&[1, 2, 3, 4]), optimized, "")
    }
    fn compile(source: &str, roots: &[String], optimized: bool, extra: &str) -> Self {
        let program = c99::compile(source, &[], roots, optimized).unwrap();
        let assembly = c99::backend::emit(&program).unwrap();
        let directory = directory(if optimized { "optimized" } else { "raw" });
        fs::write(directory.join("source.c"), source).unwrap();
        Self::assembly(assembly, roots, directory, extra)
    }
    fn assembly(mut assembly: String, roots: &[String], directory: PathBuf, extra: &str) -> Self {
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(extra);
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin") as u16;
        let symbols: HashMap<String, u16> = fs::read_to_string(binary.with_extension("lbl"))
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
        let mut cpu = Cpu::new(&fs::read(binary).unwrap(), origin);
        let ram_end = field(&manifest, "bss_origin") + field(&manifest, "bss_bytes");
        cpu.allow_user_memory(0x200, ram_end - 0x200).unwrap();
        cpu.memory[0x200..ram_end].fill(0);
        let data = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        let code_bytes = usize::from(symbols["generated_end"] - origin);
        Self {
            cpu,
            symbols,
            directory,
            code_bytes,
        }
    }
    fn call(&mut self, case: Case) -> u32 {
        self.call_as(&entry(case.width), &entry(case.width), case)
    }
    fn call_as(&mut self, target: &str, name: &str, case: Case) -> u32 {
        let size = if case.width == 3 {
            4
        } else {
            usize::from(case.width)
        };
        for (index, value) in [case.left, case.right].into_iter().enumerate() {
            let at = usize::from(self.symbols[&format!("{name}__arg{index}")]);
            self.cpu.memory[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.symbols[target], &[])
            .unwrap_or_else(|error| panic!("{case:?}: {error}; {}", self.directory.display()));
        let at = usize::from(self.symbols[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..size].copy_from_slice(&self.cpu.memory[at..at + size]);
        u32::from_le_bytes(bytes)
    }
}

#[test]
fn daa_reference_table_has_one_row_for_every_add_adjustment_state() {
    for before in 0..=255 {
        for carry in [false, true] {
            for half in [false, true] {
                decimal_adjust(before, carry, half);
            }
        }
    }
}

#[test]
fn native_all_byte_pairs_and_wider_carry_chains_match_independent_references() {
    let cases = cases();
    assert_eq!(
        cases.len(),
        104_531,
        "preserve the original fallback corpus"
    );
    for optimized in [false, true] {
        let mut native = Native::new(optimized);
        let mut output = Vec::with_capacity(cases.len() * 4);
        let mut costs = [(0u64, u64::MAX, 0u64, 0u64); 4];
        for &case in &cases {
            let actual = native.call(case);
            assert_eq!(actual, case.expected, "optimized={optimized}, {case:?}");
            output.extend(actual.to_le_bytes());
            let (count, min, max, total) = &mut costs[usize::from(case.width - 1)];
            let cycles = native.cpu.last_cycles();
            *count += 1;
            *min = (*min).min(cycles);
            *max = (*max).max(cycles);
            *total += cycles;
        }
        fs::write(native.directory.join("output.bin"), output).unwrap();
        let mut report = format!("combined_code_bytes={} (all helpers plus four ABI wrappers)\nwidth,calls,min_cycles,mean_cycles,max_cycles\n",native.code_bytes);
        for (index, (count, min, max, total)) in costs.into_iter().enumerate() {
            report.push_str(&format!(
                "{},{count},{min},{},{max}\n",
                (index + 1) * 8,
                total / count
            ));
        }
        fs::write(native.directory.join("costs.csv"), &report).unwrap();
        eprintln!(
            "BCD native optimized={optimized}: {} cases; {}\n{report}",
            cases.len(),
            native.directory.display()
        );
    }
}

#[test]
fn shared_increment_handles_both_operand_orders_and_preserves_higher_bytes() {
    let source = r#"
        #include <cc8b.h>
        uint8_t add8(uint8_t a, uint8_t b) {
            (void)b;
            return eb_bcd_add8(a, 1u);
        }
        uint16_t add16(uint16_t a, uint16_t b) {
            (void)b;
            return eb_bcd_add16(0x3501u, a);
        }
    "#;
    let entries = roots(&[1, 2]);
    for (optimized, outline) in [(false, false), (true, false), (true, true)] {
        let program = c99::compile(source, &[], &entries, optimized).unwrap();
        let options = c99::backend::EmitOptions {
            outline,
            ..Default::default()
        };
        let assembly = c99::backend::emit_with_options(&program, options).unwrap();
        assert!(!assembly.contains("outlining declined"));
        let mut image = Native::assembly(assembly, &entries, directory("increment"), "");
        for low in 0..=255 {
            let byte = raw_case(1, low, 1);
            assert_eq!(image.call(byte), byte.expected, "{byte:?}");
            for high in [0, 0x64, 0x65, 0x99, 0xaa, 0xff] {
                let word = raw_case(2, (high << 8) | low, 0x3501);
                assert_eq!(image.call(word), word.expected, "{word:?}");
            }
        }
        assert!(
            !optimized || image.code_bytes <= 83,
            "{} bytes",
            image.code_bytes
        );
    }
}

#[test]
fn decimal_order_after_inline_adjustment_uses_decimal_carry() {
    let source = r#"
        #include <cc8b.h>
        uint16_t add16(uint16_t a, uint16_t b) {
            if (b > 0x9999u) return 0x5555u;
            uint16_t sum = eb_bcd_add16(a, b);
            if (sum < a) return 0x1234u;
            return 0x5678u;
        }
    "#;
    let entries = roots(&[2]);
    let program = c99::compile(source, &[], &entries, true).unwrap();
    for outline in [false, true] {
        let asm = c99::backend::emit_with_options(
            &program,
            c99::backend::EmitOptions {
                outline,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            asm.lines()
                .any(|s| s.contains("__internal") && s.ends_with("_half:")),
            !outline
        );
        let mut image = Native::assembly(asm, &entries, directory("decimal-order"), "");
        // Both outcomes of the low adjustment and both sides of high
        // binary overflow. For example $9900+$9900 ends in a binary
        // carry of zero even though decimal addition wrapped.
        for high in 0..=255 {
            for other in 0..=0x99 {
                let a = (high << 8) | if other & 1 == 0 { 0 } else { 0x99 };
                let b = (other << 8) | if other & 1 == 0 { 0x99 } else { 1 };
                let expected = if raw_add(2, a, b) < a { 0x1234 } else { 0x5678 };
                assert_eq!(image.call(raw_case(2, a, b)), expected, "{a:#x} + {b:#x}");
            }
        }
    }
}

#[test]
fn repeated_decimal_sites_share_one_bounded_expansion_allowance() {
    let entries = roots(&[2]);
    for count in [1, 4, 16] {
        let source = format!(
            "#include <cc8b.h>\nuint16_t add16(uint16_t a, uint16_t b){{ {} return a; }}",
            "a = eb_bcd_add16(a, b);".repeat(count)
        );
        let program = c99::compile(&source, &[], &entries, true).unwrap();
        for (outline, allocate) in [(false, true), (true, true), (false, false)] {
            let options = c99::backend::EmitOptions {
                outline,
                register_allocation: allocate,
                ..Default::default()
            };
            let asm = c99::backend::emit_with_options(&program, options).unwrap();
            let expanded = asm
                .lines()
                .filter(|l| l.contains("__internal") && l.ends_with("_half:"))
                .count();
            assert_eq!(expanded, usize::from(!outline && allocate), "{asm}");
            let mut native = Native::assembly(asm, &entries, directory("budget"), "");
            for (a, b) in [
                (0, 0),
                (0x9999, 1),
                (0x7f09, 0xff91),
                (0xffff, 0xffff),
                (0x5782, 0x9238),
            ] {
                let expected = (0..count).fold(a, |value, _| raw_add(2, value, b));
                assert_eq!(
                    native.call(raw_case(2, a, b)),
                    expected,
                    "{count} {outline} {allocate}"
                );
            }
        }
    }
}

#[test]
fn packed_add_streams_into_ordinary_fields_with_the_original_incoming_carry() {
    let source = r#"
        #include <cc8b.h>
        typedef struct {uint8_t guard; uint16_t total;} Amount;
        Amount receipt;
        uint16_t add16(uint16_t a, uint16_t b) {
            receipt.total = a;
            receipt.total = eb_bcd_add16(receipt.total, b);
            return receipt.total;
        }
    "#;
    let entries = roots(&[2]);
    for optimized in [false, true] {
        let program = c99::compile(source, &[], &entries, optimized).unwrap();
        let assembly = c99::backend::emit(&program).unwrap();
        let (_, store) = assembly.split_once("jsr __eb_bcd_start").unwrap();
        assert!(
            store.trim_start().starts_with("sta __eb_obj_receipt"),
            "{assembly}"
        );
        assert!(!assembly.contains("    php") && !assembly.contains("    plp"));
        let mut native = Native::assembly(assembly, &entries, directory("field-total"), "");
        for low in 0..=255 {
            for (left, right) in [
                (0x0000, 0x0001),
                (0x9900, 0x00ff),
                (0x5500, 0x4499),
                (0xff00, 0xffff),
            ] {
                let case = raw_case(2, left | low, right);
                assert_eq!(native.call(case), case.expected, "{case:?}");
            }
        }
    }
}

#[test]
fn native_all_high_byte_pairs_receive_the_low_bytes_decimal_carry() {
    let cases = incoming_carry_cases();
    assert_eq!(cases.len(), 65_536);
    for optimized in [false, true] {
        let mut native = Native::new(optimized);
        for &case in &cases {
            assert_eq!(
                native.call(case),
                case.expected,
                "optimized={optimized}, {case:?}"
            );
        }
        eprintln!(
            "BCD incoming-carry exhaustion: {} cases, optimized={optimized}; {}",
            cases.len(),
            native.directory.display()
        );
    }
}

#[test]
fn host_clang_and_gcc_match_the_same_independent_exact_stream() {
    let directory = directory("host");
    let source = directory.join("host.c");
    fs::write(
        &source,
        format!(
            r#"{SOURCE}
#include <stdio.h>
int main(void){{uint8_t input[9],out[4],i;uint32_t left,right,result;
while(fread(input,1u,9u,stdin)==9u){{left=0u;right=0u;
for(i=0u;i<4u;++i){{left|=(uint32_t)input[1u+i]<<(8u*i);right|=(uint32_t)input[5u+i]<<(8u*i);}}
switch(input[0]){{case 1u:result=add8((uint8_t)left,(uint8_t)right);break;
case 2u:result=add16((uint16_t)left,(uint16_t)right);break;
case 3u:result=add24(left,right);break;case 4u:result=add32(left,right);break;default:return 3;}}
for(i=0u;i<4u;++i)out[i]=(uint8_t)(result>>(8u*i));
if(fwrite(out,1u,4u,stdout)!=4u)return 2;}}return ferror(stdin)!=0;}}
"#
        ),
    )
    .unwrap();
    let mut cases = cases();
    cases.extend(incoming_carry_cases());
    let mut input = Vec::with_capacity(cases.len() * 9);
    let mut wanted = Vec::with_capacity(cases.len() * 4);
    for case in &cases {
        input.push(case.width);
        input.extend(case.left.to_le_bytes());
        input.extend(case.right.to_le_bytes());
        wanted.extend(case.expected.to_le_bytes());
    }
    let input_path = directory.join("input.bin");
    fs::write(&input_path, input).unwrap();
    fs::write(directory.join("expected.bin"), &wanted).unwrap();
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|name| {
            Command::new(name).arg("--version").output().is_ok_and(|v| {
                v.status.success()
                    && !String::from_utf8_lossy(&v.stdout)
                        .to_lowercase()
                        .contains("clang")
            })
        })
        .expect("independent BCD tests require GNU GCC alongside Clang");
    let mut report = String::new();
    for compiler in ["clang", gcc] {
        let binary = directory.join(compiler);
        report.push_str(&String::from_utf8_lossy(&execute(
            Command::new(compiler).arg("--version"),
        )));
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
                .arg("-I")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
                .arg(&source)
                .arg("-o")
                .arg(&binary),
        );
        let actual = execute(Command::new(binary).stdin(fs::File::open(&input_path).unwrap()));
        assert_eq!(actual.len(), wanted.len());
        for (index, (got, expected)) in actual
            .chunks_exact(4)
            .zip(wanted.chunks_exact(4))
            .enumerate()
        {
            assert_eq!(got, expected, "{compiler}: {:?}", cases[index]);
        }
        fs::write(directory.join(format!("{compiler}.bin")), actual).unwrap();
        report.push_str(&format!(
            "{compiler}: {} BCD results matched\n",
            cases.len()
        ));
    }
    fs::write(directory.join("host.log"), &report).unwrap();
    eprintln!("{report}Artifacts: {}", directory.display());
}

#[test]
fn intrinsic_ir_has_explicit_width_and_constants_fold_to_independent_results() {
    for optimized in [false, true] {
        let program = c99::compile(SOURCE, &[], &roots(&[1, 2, 3, 4]), optimized).unwrap();
        for width in 1..=4 {
            let function = program
                .functions
                .iter()
                .find(|f| f.name == entry(width))
                .unwrap();
            assert_eq!(
                function
                    .instructions
                    .iter()
                    .filter(|i| matches!(i, Inst::BcdAdd { bytes, .. } if *bytes == width))
                    .count(),
                1
            );
            assert!(!function
                .instructions
                .iter()
                .any(|i| matches!(i, Inst::Call { .. })));
        }
    }
    let examples = [
        raw_case(1, 0xff, 0xff),
        raw_case(2, 0xffff, 1),
        raw_case(3, 0xff999999, 0xa0000001),
        raw_case(4, 0xffffffff, 1),
    ];
    let mut source = "#include <cc8b.h>\n".to_owned();
    for case in examples {
        let bits = if case.width == 3 { 32 } else { case.width * 8 };
        source.push_str(&format!("uint{bits}_t {}(uint{bits}_t left,uint{bits}_t right){{(void)left;(void)right;return eb_bcd_add{}(0x{:x}u,0x{:x}u);}}\n",
            entry(case.width), case.width*8, case.left, case.right));
    }
    let program = c99::compile(&source, &[], &roots(&[1, 2, 3, 4]), true).unwrap();
    for case in examples {
        let function = program
            .functions
            .iter()
            .find(|f| f.name == entry(case.width))
            .unwrap();
        assert!(
            matches!(function.instructions.as_slice(),
            [Inst::Const { value, .. }, Inst::Return(_)] if *value == case.expected),
            "{}: {:?}",
            function.name,
            function.instructions
        );
    }
    for optimized in [false, true] {
        let mut native = Native::compile(&source, &roots(&[1, 2, 3, 4]), optimized, "");
        for case in examples {
            assert_eq!(native.call(case), case.expected);
        }
    }
}

#[test]
fn ordinary_same_named_helpers_keep_their_c_semantics() {
    let source = "#include <stdint.h>\nstatic uint8_t eb_bcd_add8(uint8_t left,uint8_t right){return (uint8_t)(left^right);}\nuint8_t add8(uint8_t left,uint8_t right){return eb_bcd_add8(left,right);}";
    for optimized in [false, true] {
        let program = c99::compile(source, &[], &roots(&[1]), optimized).unwrap();
        assert!(!program
            .functions
            .iter()
            .flat_map(|f| &f.instructions)
            .any(|i| matches!(i, Inst::BcdAdd { .. })));
        let mut native = Native::compile(source, &roots(&[1]), optimized, "");
        for left in 0..=255 {
            for right in 0..=255 {
                let case = Case {
                    width: 1,
                    left,
                    right,
                    expected: left ^ right,
                };
                assert_eq!(
                    native.call(case),
                    case.expected,
                    "optimized={optimized}, {case:?}"
                );
            }
        }
    }
}

#[test]
fn native_direct_ir_overlapping_destinations_preserve_both_operand_snapshots() {
    for width in 1..=4 {
        let size = if width == 3 { 4 } else { u16::from(width) };
        let ty = ValueType {
            size,
            signed: false,
        };
        for destination in [0, 1, 4] {
            for optimized in [false, true] {
                let function = Function {
                    name: entry(width),
                    params: vec![0, 1],
                    return_type: Some(ty),
                    locals: vec![
                        Local {
                            name: "left".into(),
                            size,
                            alignment: size as u8,
                            volatile: false,
                        },
                        Local {
                            name: "right".into(),
                            size,
                            alignment: size as u8,
                            volatile: false,
                        },
                    ],
                    values: vec![ty, ty, ValueType::WORD, ValueType::WORD, ty, ty, ty],
                    instructions: vec![
                        Inst::Address {
                            dst: 2,
                            address: Address::Local(0),
                        },
                        Inst::Load {
                            dst: 0,
                            address: 2,
                            volatile: false,
                        },
                        Inst::Address {
                            dst: 3,
                            address: Address::Local(1),
                        },
                        Inst::Load {
                            dst: 1,
                            address: 3,
                            volatile: false,
                        },
                        Inst::BcdAdd {
                            dst: destination,
                            lhs: 0,
                            rhs: 1,
                            bytes: width,
                        },
                        Inst::Const {
                            dst: 5,
                            value: 0x5a,
                        },
                        Inst::Binary {
                            dst: 6,
                            op: Binary::Xor,
                            lhs: destination,
                            rhs: 5,
                        },
                        Inst::Return(Some(6)),
                    ],
                };
                let mut program = Program {
                    functions: vec![function],
                    roots: roots(&[width]),
                    ..Program::default()
                };
                c99::verify::verify(&program).unwrap();
                if optimized {
                    c99::opt::optimize(&mut program).unwrap();
                }
                let assembly = c99::backend::emit(&program).unwrap();
                let mut native =
                    Native::assembly(assembly, &program.roots, directory("overlap"), "");
                let mut seed = 0x8cbd_1234;
                for _ in 0..1024 {
                    let case = raw_case(width, next(&mut seed), next(&mut seed));
                    assert_eq!(
                        native.call(case),
                        case.expected ^ 0x5a,
                        "width={width}, dst={destination}, optimized={optimized}, {case:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn direct_ir_rejects_unsupported_widths_and_signed_or_mismatched_storage() {
    let unsigned = ValueType {
        size: 4,
        signed: false,
    };
    let valid = Program {
        roots: vec!["invalid".into()],
        functions: vec![Function {
            name: "invalid".into(),
            params: vec![],
            return_type: Some(unsigned),
            locals: vec![],
            values: vec![unsigned; 3],
            instructions: vec![
                Inst::Const { dst: 0, value: 1 },
                Inst::Const { dst: 1, value: 2 },
                Inst::BcdAdd {
                    dst: 2,
                    lhs: 0,
                    rhs: 1,
                    bytes: 3,
                },
                Inst::Return(Some(2)),
            ],
        }],
        ..Program::default()
    };
    c99::verify::verify(&valid).unwrap();
    for bytes in [0, 5, 255] {
        let mut program = valid.clone();
        if let Inst::BcdAdd { bytes: field, .. } = &mut program.functions[0].instructions[2] {
            *field = bytes;
        }
        assert!(c99::verify::verify(&program)
            .unwrap_err()
            .contains("BCD width"));
    }
    for value in 0..3 {
        for ty in [
            ValueType::BYTE,
            ValueType::WORD,
            ValueType {
                size: 4,
                signed: true,
            },
        ] {
            let mut program = valid.clone();
            program.functions[0].values[value] = ty;
            assert!(c99::verify::verify(&program)
                .unwrap_err()
                .contains("BCD operands/result"));
        }
    }
}

#[test]
fn reserved_intrinsic_declarations_reject_wrong_types_arity_and_definitions() {
    for declaration in [
        "uint16_t __cc8b_bcd_add8(uint8_t a,uint8_t b);",
        "uint8_t __cc8b_bcd_add8(uint16_t a,uint8_t b);",
        "uint8_t __cc8b_bcd_add8(uint8_t *a,uint8_t b);",
        "uint16_t __cc8b_bcd_add16(uint16_t *a,uint16_t b);",
        "uint32_t __cc8b_bcd_add24(int32_t a,uint32_t b);",
        "uint32_t __cc8b_bcd_add32(uint32_t a);",
        "uint8_t __cc8b_bcd_add8(uint8_t a,uint8_t b){return (uint8_t)(a^b);}",
    ] {
        let source =
            format!("#include <stdint.h>\n{declaration}\nuint8_t entry(void){{return 0u;}}");
        assert!(
            c99::compile(&source, &[], &["entry".into()], true)
                .unwrap_err()
                .contains("reserved BCD intrinsic"),
            "{declaration}"
        );
    }
}

#[test]
fn shifted_frame_aliases_stage_only_when_an_earlier_write_would_clobber_a_future_read() {
    // Direct IR intentionally exposes activation storage; this is not a C
    // pointer expression. The shifted word may include one adjacent frame
    // byte, which is explicitly initialized below and remains inside mapped
    // RAM. A -1 shift aliases output byte0 with future input byte1; +1 is safe
    // for ascending writes. Exercise that physical relation on either input.
    for width in 2..=4 {
        let size = if width == 3 { 4 } else { u16::from(width) };
        let ty = ValueType {
            size,
            signed: false,
        };
        for shift in [-1i8, 1] {
            for shifted_left in [false, true] {
                for optimized in [false, true] {
                    let (lhs, rhs) = if shifted_left { (1, 0) } else { (0, 1) };
                    let function = Function {
                        name: entry(width),
                        params: vec![0, 1],
                        return_type: Some(ty),
                        locals: vec![
                            Local {
                                name: "left".into(),
                                size,
                                alignment: size as u8,
                                volatile: false,
                            },
                            Local {
                                name: "unused".into(),
                                size,
                                alignment: size as u8,
                                volatile: false,
                            },
                        ],
                        values: vec![
                            ty,
                            ty,
                            ValueType::WORD,
                            ValueType::WORD,
                            ValueType::WORD,
                            ValueType::WORD,
                            ty,
                            ty,
                            ty,
                        ],
                        instructions: vec![
                            Inst::Address {
                                dst: 2,
                                address: Address::Local(0),
                            },
                            Inst::Load {
                                dst: 0,
                                address: 2,
                                volatile: false,
                            },
                            Inst::Address {
                                dst: 3,
                                address: Address::Value(0),
                            },
                            Inst::Const { dst: 5, value: 1 },
                            Inst::Binary {
                                dst: 4,
                                op: if shift < 0 { Binary::Sub } else { Binary::Add },
                                lhs: 3,
                                rhs: 5,
                            },
                            Inst::Load {
                                dst: 1,
                                address: 4,
                                volatile: false,
                            },
                            Inst::BcdAdd {
                                dst: 0,
                                lhs,
                                rhs,
                                bytes: width,
                            },
                            Inst::Const {
                                dst: 7,
                                value: 0x5a,
                            },
                            Inst::Binary {
                                dst: 8,
                                op: Binary::Xor,
                                lhs: 0,
                                rhs: 7,
                            },
                            Inst::Return(Some(8)),
                        ],
                    };
                    let mut program = Program {
                        functions: vec![function],
                        roots: roots(&[width]),
                        ..Program::default()
                    };
                    c99::verify::verify(&program).unwrap();
                    if optimized {
                        c99::opt::optimize(&mut program).unwrap();
                    }
                    let value = program.functions[0]
                        .instructions
                        .iter()
                        .find_map(|i| match i {
                            Inst::Address {
                                address: Address::Value(value),
                                ..
                            } => Some(*value),
                            _ => None,
                        })
                        .unwrap();
                    let mut assembly = c99::backend::emit(&program).unwrap();
                    assert_eq!(assembly.contains("sta __eb_r+0"),shift<0,
                "stage only hazardous shift: width={width}, shift={shift}, left={shifted_left}, optimized={optimized}");
                    assembly.push_str(&format!("\n.export alias_value\nalias_value = {}__value{value}\n.segment \"BSS\"\n.res 8\n",entry(width)));
                    let mut native =
                        Native::assembly(assembly, &program.roots, directory("shifted-alias"), "");
                    let at = usize::from(native.symbols["alias_value"]);
                    let mut seed = 0x8bcd_6543;
                    for _ in 0..128 {
                        let left = next(&mut seed);
                        native.cpu.memory[at - 1..at + usize::from(size) + 1].fill(0xa5);
                        for (index, input) in [left, 0u32].into_iter().enumerate() {
                            let arg = usize::from(
                                native.symbols[&format!("{}__arg{index}", entry(width))],
                            );
                            native.cpu.memory[arg..arg + usize::from(size)]
                                .copy_from_slice(&input.to_le_bytes()[..usize::from(size)]);
                        }
                        let mut before = native.cpu.memory.clone();
                        before[at..at + usize::from(size)]
                            .copy_from_slice(&left.to_le_bytes()[..usize::from(size)]);
                        let source = at.checked_add_signed(isize::from(shift)).unwrap();
                        let mut bytes = [0; 4];
                        bytes[..usize::from(size)]
                            .copy_from_slice(&before[source..source + usize::from(size)]);
                        let shifted = u32::from_le_bytes(bytes);
                        let expected = raw_add(width, left, shifted) ^ 0x5a;
                        assert_eq!(native.call(Case{width,left,right:0,expected}),expected,
                    "width={width}, shift={shift}, left={shifted_left}, optimized={optimized}, value={left:08x}");
                    }
                }
            }
        }
    }
}

#[test]
fn arguments_evaluate_once_and_preserve_every_volatile_read_and_write() {
    let mut seed = 0x8bcd_6502;
    let cases: Vec<_> = (1..=4)
        .flat_map(|width| (0..256).map(move |_| width))
        .map(|width| raw_case(width, next(&mut seed), next(&mut seed)))
        .collect();
    for optimized in [false, true] {
        let mut native = Native::compile(VOLATILE_SOURCE, &roots(&[1, 2, 3, 4]), optimized, "");
        let supplied = native.symbols["supplied"];
        let reads = native.symbols["reads"];
        native.cpu.trace_user_memory(true);
        for &case in &cases {
            for (operand, value) in [case.left, case.right].into_iter().enumerate() {
                let at = usize::from(supplied) + operand * 4;
                native.cpu.memory[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
            native.cpu.memory[usize::from(reads)..usize::from(reads) + 2].copy_from_slice(&[5, 9]);
            assert_eq!(
                native.call(case),
                case.expected,
                "optimized={optimized}, {case:?}"
            );
            // C does not specify which argument is evaluated first. Each
            // argument must independently perform its counter update followed
            // by exactly one complete volatile word read, including casts to
            // byte/word and the ignored upper byte of the 24-bit operation.
            for (operand, value) in [case.left, case.right].into_iter().enumerate() {
                let counter = reads + operand as u16;
                let at = supplied + operand as u16 * 4;
                let actual: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|event| {
                        let address = match event {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => *address,
                        };
                        address == counter || (at..at + 4).contains(&address)
                    })
                    .collect();
                let before = if operand == 0 { 5 } else { 9 };
                let mut expected = vec![
                    MemoryAccess::Read {
                        address: counter,
                        value: before,
                    },
                    MemoryAccess::Write {
                        address: counter,
                        value: before + 1,
                    },
                ];
                expected.extend(value.to_le_bytes().into_iter().enumerate().map(
                    |(byte, value)| MemoryAccess::Read {
                        address: at + byte as u16,
                        value,
                    },
                ));
                assert_eq!(
                    actual, expected,
                    "operand={operand}, optimized={optimized}, {case:?}"
                );
            }
        }
    }
    let directory = directory("volatile-host");
    let source = directory.join("host.c");
    fs::write(&source,format!(r#"{VOLATILE_SOURCE}
#include <stdio.h>
int main(void){{uint8_t input[9],out[6],i;uint32_t left,right,result;
while(fread(input,1u,9u,stdin)==9u){{left=0u;right=0u;
for(i=0u;i<4u;++i){{left|=(uint32_t)input[1u+i]<<(8u*i);right|=(uint32_t)input[5u+i]<<(8u*i);}}
supplied[0]=left;supplied[1]=right;reads[0]=5u;reads[1]=9u;
switch(input[0]){{case 1u:result=add8((uint8_t)left,(uint8_t)right);break;case 2u:result=add16((uint16_t)left,(uint16_t)right);break;
case 3u:result=add24(left,right);break;case 4u:result=add32(left,right);break;default:return 3;}}
for(i=0u;i<4u;++i){{out[i]=(uint8_t)(result>>(8u*i));}}out[4]=reads[0];out[5]=reads[1];
if(fwrite(out,1u,6u,stdout)!=6u)return 2;}}return ferror(stdin)!=0;}}
"#)).unwrap();
    let mut input = Vec::new();
    let mut wanted = Vec::new();
    for case in &cases {
        input.push(case.width);
        input.extend(case.left.to_le_bytes());
        input.extend(case.right.to_le_bytes());
        wanted.extend(case.expected.to_le_bytes());
        wanted.extend([6, 10]);
    }
    let input_path = directory.join("input.bin");
    fs::write(&input_path, input).unwrap();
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
        .unwrap();
    for compiler in ["clang", gcc] {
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
                .arg("-I")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
                .arg(&source)
                .arg("-o")
                .arg(&binary),
        );
        let actual = execute(Command::new(binary).stdin(fs::File::open(&input_path).unwrap()));
        assert_eq!(
            actual, wanted,
            "{compiler} volatile argument results/counters"
        );
        fs::write(directory.join(format!("{compiler}.bin")), actual).unwrap();
    }
    eprintln!(
        "BCD argument evaluation: {} cases under Clang/GCC/raw/optimized; {}",
        cases.len(),
        directory.display()
    );
}

#[test]
fn handwritten_binary_mode_reference_and_saved_baseline_report_exact_costs() {
    let selected = roots(&[1, 2, 3, 4]);
    let mut native = Native::compile(
        SOURCE,
        &selected,
        true,
        include_str!("fixtures/bcd_handwritten_6502.s"),
    );
    for (width, size) in [(8, 64), (16, 126), (24, 193), (32, 250)] {
        assert_eq!(
            native.symbols[&format!("hand_add{width}_end")]
                - native.symbols[&format!("hand_add{width}")],
            size
        );
        assert_eq!(
            native.symbols[&format!("hand_add{width}")] & 255,
            0,
            "hand branch paths must stay within one page"
        );
    }
    let mut baseline = std::env::var_os("EIGHTBIT_BCD_BASELINE_COMPILER").map(|path| {
        let directory = directory("baseline");
        let source = directory.join("source.c");
        let assembly = directory.join("baseline.s");
        fs::write(&source, SOURCE).unwrap();
        let mut command = Command::new(path);
        command.arg("--whole-program");
        for root in &selected {
            command.arg("--entry").arg(root);
        }
        execute(command.arg(source).arg(&assembly));
        Native::assembly(
            fs::read_to_string(assembly).unwrap(),
            &selected,
            directory,
            "",
        )
    });
    let cases = cases();
    let mut report = String::from(
        "variant,width,calls,code_bytes,min_cycles,mean_cycles,max_cycles,total_cycles\n",
    );
    for variant in ["current", "handwritten", "baseline"] {
        if variant == "baseline" && baseline.is_none() {
            continue;
        }
        let mut costs = [(0u64, u64::MAX, 0u64, 0u64); 4];
        for &case in &cases {
            let (actual, cycles) = if variant == "baseline" {
                let old = baseline.as_mut().unwrap();
                let actual = old.call(case);
                (actual, old.cpu.last_cycles())
            } else {
                let actual = if variant == "handwritten" {
                    native.call_as(
                        &format!("hand_{}", entry(case.width)),
                        &entry(case.width),
                        case,
                    )
                } else {
                    native.call(case)
                };
                (actual, native.cpu.last_cycles())
            };
            assert_eq!(actual, case.expected, "{variant}, {case:?}");
            if variant == "handwritten" {
                assert_eq!(
                    cycles,
                    hand_cycles(case),
                    "hand instruction-cycle sum: {case:?}"
                );
            }
            let (count, min, max, total) = &mut costs[usize::from(case.width - 1)];
            *count += 1;
            *min = (*min).min(cycles);
            *max = (*max).max(cycles);
            *total += cycles;
        }
        for (index, (count, min, max, total)) in costs.into_iter().enumerate() {
            let width = (index + 1) * 8;
            let code = if variant == "handwritten" {
                usize::from(
                    native.symbols[&format!("hand_add{width}_end")]
                        - native.symbols[&format!("hand_add{width}")],
                )
            } else if variant == "baseline" {
                baseline.as_ref().unwrap().code_bytes
            } else {
                native.code_bytes
            };
            report.push_str(&format!(
                "{variant},{width},{count},{code},{min},{},{max},{total}\n",
                total / count
            ));
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/bcd-intrinsic-costs.csv");
    fs::write(&path, &report).unwrap();
    eprintln!("Code bytes for current/baseline include all four wrappers and shared helpers; handwritten rows count only that width, excluding alignment padding.\n{report}Costs: {}",path.display());
}

fn hand_cycles(case: Case) -> u64 {
    // Independent instruction totals for HAND_BCD_BYTE. Absolute operand/
    // destination accesses cost four, raw scratch accesses three. Every hand
    // function is page-aligned and at most250 bytes, so no branch crosses a
    // page. CLC+RTS cost eight; width24 adds LDA#0+STAabsolute (six).
    let mut total = 8 + if case.width == 3 { 6 } else { 0 };
    let mut carry = false;
    for byte in 0..case.width {
        let left = (case.left >> (byte * 8)) as u8;
        let right = (case.right >> (byte * 8)) as u8;
        let sum = u16::from(left) + u16::from(right) + u16::from(carry);
        let raw = sum as u8;
        let binary_carry = sum >= 256;
        let half = (left ^ right ^ raw) & 16 != 0;
        // Prologue13, carry capture3/4, XOR half-carry10, low correction
        // 8/14/16, high correction12/13/19, result/carry restore13.
        total += 13 + if binary_carry { 4 } else { 3 };
        total += 10
            + if half {
                8
            } else if raw & 15 >= 10 {
                16
            } else {
                14
            };
        total += if binary_carry {
            13
        } else if raw >= 0x9a {
            19
        } else {
            12
        };
        total += 13;
        carry = decimal_adjust(raw, binary_carry, half).1;
    }
    total
}

#[test]
fn unused_widths_disappear_and_byte_word_roots_need_no_32_bit_values() {
    // Tree shaking is an optimization pass; raw compilation intentionally
    // preserves the complete parsed source for differential execution.
    for selected in [&[1u8][..], &[1u8, 2][..], &[3u8][..], &[4u8][..]] {
        let program = c99::compile(SOURCE, &[], &roots(selected), true).unwrap();
        let assembly = c99::backend::emit(&program).unwrap();
        for width in 1..=4 {
            if !selected.contains(&width) {
                let names = [entry(width), format!("eb_bcd_add{}", width * 8)];
                for name in names {
                    assert!(!program.functions.iter().any(|f| f.name == name));
                    assert!(!assembly.contains(&format!("\n{name}:")));
                }
            }
        }
        if selected.iter().all(|&width| width <= 2) {
            for function in &program.functions {
                assert!(
                    function.values.iter().all(|value| value.size <= 2),
                    "{} retains wide values",
                    function.name
                );
                assert!(
                    function.locals.iter().all(|local| local.size <= 2),
                    "{} retains wide locals",
                    function.name
                );
            }
        }
        for name in roots(selected) {
            assert!(program.functions.iter().any(|f| f.name == name));
        }
    }
    let unused = c99::compile(
        "#include <cc8b.h>\nuint8_t unused(void){return 7u;}",
        &[],
        &["unused".into()],
        true,
    )
    .unwrap();
    assert_eq!(unused.functions.len(), 1);
    assert_eq!(unused.functions[0].name, "unused");
}
