//! Differential validation of compiled *native* 6502 code. ca65/ld65 assemble
//! and link the backend output. A test-only CPU executes those bytes.

mod support;

use eightbit_c::{compile, ir, mos6502};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use support::Cpu;

const ORIGIN: u16 = 0x8000;
const SOURCE: &str = r#"
#include <stdint.h>
uint8_t add8(uint8_t a, uint8_t b) { return a + b; }
uint8_t sub8(uint8_t a, uint8_t b) { return a - b; }
uint8_t average8(uint8_t a, uint8_t b) { return (a + b) >> 1; }
uint8_t quarter8(uint8_t a, uint8_t b) { return (a + b) >> 2; }
uint8_t average_offset8(uint8_t a, uint8_t b) { return (a + b + 1) >> 1; }
uint8_t average_reused8(uint8_t a, uint8_t b) {
    int16_t sum = a + b;
    return (sum >> 1) + sum;
}
uint8_t mix8(uint8_t a, uint8_t b) { return (a ^ b) | ((a & b) >> 1); }
uint8_t invert8(uint8_t a) { return ~a; }
uint16_t add16(uint16_t a, uint16_t b) { return a + b; }
uint16_t sub16(uint16_t a, uint16_t b) { return a - b; }
uint16_t multiply16(uint16_t a, uint16_t b) { return (uint16_t)((unsigned int)a * b); }
uint16_t average16(uint16_t a, uint16_t b) { return (uint16_t)(a + b) >> 1; }
uint16_t left16(uint16_t a, uint8_t count) { return (uint16_t)((unsigned int)a << count); }
uint16_t right16(uint16_t a, uint8_t count) { return a >> count; }
int16_t signed_right16(int16_t a, uint8_t count) { return a >> count; }
int16_t negate16(int16_t a) { return -a; }
uint16_t mixed_args(uint8_t a, uint16_t b, uint8_t c) { return a + b + c; }
uint16_t reuse(uint16_t a, uint16_t b) {
    uint16_t x = a + b;
    uint16_t y = x ^ b;
    x = y + 1;
    return x + x;
}
"#;

const BYTE_ORACLES: [&str; 7] = [
    "add8",
    "sub8",
    "average8",
    "mix8",
    "quarter8",
    "average_offset8",
    "average_reused8",
];

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);
struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let name = format!(
            "codegen-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        );
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(name);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Retained compiler test artifacts: {}", self.0.display());
        } else {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn command(program: &str, arguments: &[&Path]) -> Output {
    let output = Command::new(program)
        .args(arguments)
        .output()
        .unwrap_or_else(|error| {
            panic!("Cannot run {program}: {error}; install ca65/ld65 and a C compiler")
        });
    assert!(
        output.status.success(),
        "{program} failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

struct Executable {
    program: ir::Program,
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    stats: HashMap<String, mos6502::FunctionStats>,
    _workspace: Workspace,
}

impl Executable {
    fn build(source: &str, optimize: bool) -> Self {
        Self::build_with_options(source, optimize, true)
    }

    fn build_with_options(source: &str, optimize: bool, optimize_assembly: bool) -> Self {
        Self::build_with_selection(
            source,
            optimize,
            optimize_assembly,
            mos6502::SelectionPolicy::Best,
        )
    }

    fn build_with_selection(
        source: &str,
        optimize: bool,
        optimize_assembly: bool,
        policy: mos6502::SelectionPolicy,
    ) -> Self {
        let program = compile(source, optimize).unwrap();
        let emitted =
            mos6502::emit_program_with_selection(&program, optimize_assembly, policy).unwrap();
        let workspace = Workspace::new();
        let assembly = workspace.file("program.s");
        let object = workspace.file("program.o");
        let binary = workspace.file("program.bin");
        let labels = workspace.file("program.lbl");
        let config = workspace.file("link.cfg");
        fs::write(&assembly, emitted.assembly).unwrap();
        fs::write(&config, "MEMORY { RAM: start=$8000, size=$7FFE, file=%O; }\nSEGMENTS { CODE: load=RAM, type=ro; }\n").unwrap();
        command("ca65", &[&assembly, Path::new("-o"), &object]);
        command(
            "ld65",
            &[
                Path::new("-C"),
                &config,
                Path::new("-o"),
                &binary,
                Path::new("-Ln"),
                &labels,
                &object,
            ],
        );
        let bytes = fs::read(&binary).unwrap();
        assert_eq!(
            bytes.len() as u32,
            emitted
                .functions
                .iter()
                .map(|stats| stats.code_bytes)
                .sum::<u32>(),
            "backend code-size metadata must equal actual assembled bytes"
        );
        for stats in &emitted.functions {
            assert!(stats.code_bytes <= stats.selected_code_bytes);
            if !optimize_assembly {
                assert_eq!(stats.code_bytes, stats.selected_code_bytes);
                assert_eq!(stats.assembly_instructions_removed, 0);
            }
            assert!(stats.argument_bytes <= 32, "argument ABI exceeds $20..$3f");
            assert!(stats.scratch_bytes <= 176, "scratch ABI exceeds $40..$ef");
            assert_eq!(
                stats.zero_page_bytes,
                stats.argument_bytes + stats.scratch_bytes
            );
        }
        let symbols = fs::read_to_string(labels)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let parts: Vec<_> = line.split_whitespace().collect();
                if parts.len() != 3 || parts[0] != "al" {
                    return None;
                }
                Some((
                    parts[2].trim_start_matches('.').to_owned(),
                    u16::from_str_radix(parts[1], 16).unwrap(),
                ))
            })
            .collect();
        Self {
            program,
            cpu: Cpu::new(&bytes, ORIGIN),
            symbols,
            stats: emitted
                .functions
                .into_iter()
                .map(|stats| (stats.name.clone(), stats))
                .collect(),
            _workspace: workspace,
        }
    }

    fn check(&mut self, name: &str, arguments: &[u16]) -> u16 {
        let function = self
            .program
            .functions
            .iter()
            .find(|function| function.name == name)
            .unwrap();
        let expected = ir::evaluate(function, arguments)
            .unwrap_or_else(|error| panic!("{name}{arguments:?}: interpreter error: {error}"));
        self.check_against(name, arguments, expected)
    }

    fn check_against(&mut self, name: &str, arguments: &[u16], expected: u16) -> u16 {
        let function = self
            .program
            .functions
            .iter()
            .find(|function| function.name == name)
            .unwrap();
        assert_eq!(arguments.len(), function.params.len());
        let mut encoded = Vec::new();
        for (argument, parameter) in arguments.iter().zip(&function.params) {
            encoded.push(*argument as u8);
            if parameter.ty.bits() == 16 {
                encoded.push((argument >> 8) as u8);
            }
        }
        let entry = self.symbols[&format!("_{name}")];
        let (registers, _) = self
            .cpu
            .call_guarded(entry, &encoded, self.stats[name].scratch_bytes)
            .unwrap_or_else(|error| panic!("{name}{arguments:?}: CPU execution failed: {error}"));
        let actual = registers & function.return_type.mask();
        assert_eq!(
            actual, expected,
            "{name}{arguments:?}: compiled machine code differs from typed IR"
        );
        actual
    }
}

#[test]
fn all_byte_pairs_match_ir_and_host_c_before_and_after_optimization() {
    // These expressions have identical defined semantics with a 16- or
    // 32-bit host int: all intermediates fit. Thus ordinary C is an independent
    // oracle, not a second implementation of the compiler's cast rules.
    let workspace = Workspace::new();
    let c_file = workspace.file("oracle.c");
    let executable = workspace.file("oracle");
    let output_expressions = BYTE_ORACLES
        .iter()
        .map(|name| format!("putchar({name}(a,b));"))
        .collect::<String>();
    fs::write(&c_file, format!("#include <stdint.h>\n#include <stdio.h>\n{SOURCE}\nint main(void) {{\nfor (unsigned a=0; a<256; ++a) for (unsigned b=0; b<256; ++b) {{\n{output_expressions}\n}} return ferror(stdout) ? 1 : 0; }}\n")).unwrap();
    command(
        "cc",
        &[
            Path::new("-std=c99"),
            Path::new("-O2"),
            &c_file,
            Path::new("-o"),
            &executable,
        ],
    );
    let oracle = command(executable.to_str().unwrap(), &[]).stdout;
    assert_eq!(oracle.len(), 65536 * BYTE_ORACLES.len());
    for optimize in [false, true] {
        let mut compiled = Executable::build(SOURCE, optimize);
        for a in 0..=255u16 {
            assert_eq!(compiled.check("invert8", &[a]), (!a) & 255);
            for b in 0..=255u16 {
                let offset = (usize::from(a) * 256 + usize::from(b)) * BYTE_ORACLES.len();
                for (index, name) in BYTE_ORACLES.iter().enumerate() {
                    let actual = compiled.check(name, &[a, b]);
                    assert_eq!(
                        actual,
                        u16::from(oracle[offset + index]),
                        "{name}({a},{b}), optimize={optimize}"
                    );
                }
            }
        }
        // A tempting 8-bit add-before-shift rewrite would return 72, not 200.
        assert_eq!(compiled.check("average8", &[200, 200]), 200);
    }
}

#[test]
fn word_carry_borrow_signed_shifts_and_scratch_reuse() {
    let values = [
        0, 1, 2, 127, 128, 255, 256, 257, 32767, 32768, 32769, 65280, 65534, 65535,
    ];
    for optimize in [false, true] {
        let mut compiled = Executable::build(SOURCE, optimize);
        for a in values {
            for b in values {
                assert_eq!(compiled.check("add16", &[a, b]), a.wrapping_add(b));
                assert_eq!(compiled.check("sub16", &[a, b]), a.wrapping_sub(b));
                assert_eq!(compiled.check("multiply16", &[a, b]), a.wrapping_mul(b));
                assert_eq!(compiled.check("average16", &[a, b]), a.wrapping_add(b) >> 1);
                let y = a.wrapping_add(b) ^ b;
                assert_eq!(
                    compiled.check("reuse", &[a, b]),
                    y.wrapping_add(1).wrapping_mul(2)
                );
            }
            for count in 0..16 {
                assert_eq!(compiled.check("left16", &[a, count]), a << count);
                assert_eq!(compiled.check("right16", &[a, count]), a >> count);
                assert_eq!(
                    compiled.check("signed_right16", &[a, count]),
                    ((a as i16) >> count) as u16
                );
            }
            if a != 32768 {
                assert_eq!(compiled.check("negate16", &[a]), a.wrapping_neg());
            }
            for edge in [0, 127, 128, 255] {
                assert_eq!(
                    compiled.check("mixed_args", &[edge, a, edge]),
                    a.wrapping_add(edge * 2)
                );
            }
        }
    }
}

#[test]
fn byte_products_cover_all_input_pairs() {
    for optimize in [false, true] {
        let mut compiled = Executable::build(SOURCE, optimize);
        for a in 0..=255u16 {
            for b in 0..=255u16 {
                assert_eq!(compiled.check("multiply16", &[a, b]), a * b);
            }
        }
    }
}

#[test]
fn interpreter_rejects_undefined_inputs_instead_of_making_oracle_answers() {
    let program = compile("#include <stdint.h>\nint16_t add(int16_t a, int16_t b) { return a + b; }\nint16_t negate(int16_t a) { return -a; }\nuint16_t shift(uint16_t a, uint8_t b) { return a << b; }", false).unwrap();
    assert!(ir::evaluate(&program.functions[0], &[32767, 1]).is_err());
    assert!(ir::evaluate(&program.functions[1], &[32768]).is_err());
    assert!(ir::evaluate(&program.functions[2], &[1, 16]).is_err());
}

/// Fixed xorshift32 seed: a failure reproduces without a property-test runtime
/// or network dependency. Generated source is retained with assembly on failure.
struct Generator(u32);
impl Generator {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn expression(&mut self, depth: u8) -> String {
        if depth == 0 {
            return match self.next() % 7 {
                0 => "a".into(),
                1 => "b".into(),
                2 => "w".into(),
                3 => "s".into(),
                4 => "n".into(),
                _ => format!("0x{:04x}u", self.next() as u16),
            };
        }
        let operation = self.next() % 14;
        let left = self.expression(depth - 1);
        match operation {
            0..=5 => {
                let right = self.expression(depth - 1);
                let operator = ["+", "-", "*", "&", "|", "^"][operation as usize];
                // Unsigned promotion prevents host-int overflow; the outer
                // cast preserves the target's word-width wrap at this node.
                format!(
                    "((uint16_t)((unsigned int)(uint16_t)({left}) {operator} (uint16_t)({right})))"
                )
            }
            6 | 7 => {
                let count = match self.next() % 3 {
                    0 => "(n & 15)".to_owned(),
                    1 => "(b & 7)".to_owned(),
                    _ => (self.next() % 16).to_string(),
                };
                let operator = if operation == 6 { "<<" } else { ">>" };
                format!("((uint16_t)((unsigned int)(uint16_t)({left}) {operator} {count}))")
            }
            8 => format!("((int16_t)({left}) >> (n & 15))"),
            9 => format!("((uint8_t)({left}))"),
            10 => format!("(~((uint8_t)({left})))"),
            11 => format!("(-((uint16_t)({left})))"),
            12 => {
                let right = self.expression(depth - 1);
                // Byte promotion matters: the sum can carry past bit seven.
                format!("((uint8_t)({left}) + (uint8_t)({right}))")
            }
            _ => {
                // This input-dependent signed sum deliberately has undefined
                // cases. Only the ORIGINAL IR may decide which cases to omit.
                format!("((uint16_t)(s + (int16_t)a) ^ (uint16_t)({left}))")
            }
        }
    }
}

#[test]
fn seeded_expressions_match_original_ir_with_each_optimization_pass_on_and_off() {
    const PROGRAMS: usize = 40;
    const BOUNDARIES: [u16; 16] = [
        0, 1, 2, 7, 15, 127, 128, 255, 256, 257, 32767, 32768, 32769, 65280, 65534, 65535,
    ];
    let mut generator = Generator(0xc0de_6502);
    let mut defined_total = 0;
    let mut undefined_total = 0;
    for number in 0..PROGRAMS {
        let name = format!("generated_{number}");
        let return_type = ["uint8_t", "uint16_t", "int16_t"][number % 3];
        let expression = generator.expression(3);
        let body = match number % 3 {
            0 => format!("return {expression};"),
            1 => format!("uint16_t t = {expression}; return (t ^ (t >> (n & 15))) + (uint8_t)t;"),
            _ => format!(
                "uint8_t t = {expression}; uint16_t q = t + w; \
                 t = (uint8_t)(q >> (n & 15)); return q ^ t;"
            ),
        };
        let source = format!(
            "#include <stdint.h>\n{return_type} {name}(uint8_t a, uint16_t w, uint8_t b, uint8_t n, int16_t s) \
             {{ {body} }}"
        );
        let original = compile(&source, false).unwrap_or_else(|error| {
            panic!("seeded program {number} could not compile: {error}\n{source}")
        });
        let mut variants = Vec::new();
        for optimize_ir in [false, true] {
            for optimize_assembly in [false, true] {
                let executable =
                    Executable::build_with_options(&source, optimize_ir, optimize_assembly);
                // Keep exact source next to retained machine-code artifacts.
                fs::write(executable._workspace.file("program.c"), &source).unwrap();
                variants.push((optimize_ir, optimize_assembly, executable));
            }
        }
        let mut inputs = Vec::new();
        for (index, word) in BOUNDARIES.iter().enumerate() {
            for count in 0..16 {
                inputs.push([
                    word & 255,
                    *word,
                    BOUNDARIES[(index + count) % BOUNDARIES.len()] & 255,
                    count as u16,
                    BOUNDARIES[(index * 3 + count) % BOUNDARIES.len()],
                ]);
            }
        }
        for _ in 0..128 {
            inputs.push([
                generator.next() as u8 as u16,
                generator.next() as u16,
                generator.next() as u8 as u16,
                (generator.next() & 15) as u16,
                generator.next() as u16,
            ]);
        }
        let mut defined = 0;
        for arguments in inputs {
            let expected = match ir::evaluate(&original.functions[0], &arguments) {
                Ok(value) => value,
                Err(_) => {
                    undefined_total += 1;
                    continue;
                }
            };
            defined += 1;
            for (optimize_ir, optimize_assembly, executable) in &mut variants {
                assert_eq!(
                    ir::evaluate(&executable.program.functions[0], &arguments).unwrap(),
                    expected,
                    "optimizer changed original IR result: {name}{arguments:?}, \
                     IR={optimize_ir}, assembly={optimize_assembly}\n{source}"
                );
                executable.check_against(&name, &arguments, expected);
            }
        }
        assert!(defined >= 128, "insufficient defined inputs for {source}");
        defined_total += defined;
    }
    assert!(
        undefined_total > 0,
        "signed undefined-input coverage vanished"
    );
    eprintln!(
        "seeded programs: {PROGRAMS}, defined inputs: {defined_total}, \
         excluded undefined inputs: {undefined_total}, native executions: {}",
        defined_total * 4
    );
}

#[test]
fn byte_add_ir_narrowing_reduces_generic_code_and_reported_branch_free_cost() {
    let source = "#include <stdint.h>\nuint8_t add(uint8_t a, uint8_t b) { return a + b; }";
    // Executable::build separately verifies these byte totals against ld65's
    // binary, rather than trusting the backend's cost report alone.
    // Isolate the IR pass: instruction selection can already discover a byte
    // implementation from either form, hiding the narrowing improvement.
    let mut plain =
        Executable::build_with_selection(source, false, true, mos6502::SelectionPolicy::Generic);
    let mut optimized =
        Executable::build_with_selection(source, true, true, mos6502::SelectionPolicy::Generic);
    let before = &plain.stats["add"];
    let after = &optimized.stats["add"];
    assert!(after.code_bytes < before.code_bytes);
    assert!(after.cycles.unwrap() < before.cycles.unwrap());
    assert!(after.scratch_bytes <= before.scratch_bytes);
    assert_eq!(after.argument_bytes, before.argument_bytes);
    for (a, b) in [(0, 0), (1, 255), (127, 128), (200, 200), (255, 255)] {
        let expected = (a + b) & 255;
        plain.check_against("add", &[a, b], expected);
        optimized.check_against("add", &[a, b], expected);
    }
}

#[test]
fn full_argument_block_uses_correct_byte_and_word_offsets() {
    let byte_parameters = (0..32)
        .map(|index| format!("uint8_t a{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let byte_sum = (0..32)
        .map(|index| format!("a{index}"))
        .collect::<Vec<_>>()
        .join(" + ");
    let word_parameters = (0..16)
        .map(|index| format!("uint16_t a{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let word_sum = (0..16)
        .map(|index| format!("a{index}"))
        .collect::<Vec<_>>()
        .join(" + ");
    let source = format!(
        "#include <stdint.h>\nuint8_t bytes({byte_parameters}) {{ return {byte_sum}; }}\n\
         uint16_t words({word_parameters}) {{ return {word_sum}; }}"
    );
    let mut generator = Generator(0x32ab_1ed0);
    for optimize in [false, true] {
        let mut executable = Executable::build(&source, optimize);
        assert_eq!(executable.stats["bytes"].argument_bytes, 32);
        assert_eq!(executable.stats["words"].argument_bytes, 32);
        for _ in 0..128 {
            let bytes = (0..32)
                .map(|_| generator.next() as u8 as u16)
                .collect::<Vec<_>>();
            let words = (0..16).map(|_| generator.next() as u16).collect::<Vec<_>>();
            let byte_sum = bytes.iter().sum::<u16>() & 255;
            let word_sum = words
                .iter()
                .fold(0u16, |sum, value| sum.wrapping_add(*value));
            executable.check_against("bytes", &bytes, byte_sum);
            executable.check_against("words", &words, word_sum);
        }
    }
}

#[test]
fn every_byte_multiplier_chain_matches_original_ir_and_modular_product() {
    let source = String::from("#include <stdint.h>\n")
        + &(0..256)
            .map(|coefficient| {
                format!(
        "uint8_t multiply_{coefficient}(uint8_t a) {{ return (uint16_t)a * {coefficient}u; }}\n"
    )
            })
            .collect::<String>();
    let original = compile(&source, false).unwrap();
    let mut selected = Executable::build(&source, true);
    let mut generic =
        Executable::build_with_selection(&source, true, true, mos6502::SelectionPolicy::Generic);
    for coefficient in 0..256u16 {
        let function = &original.functions[usize::from(coefficient)];
        for value in 0..256u16 {
            let expected = ir::evaluate(function, &[value]).unwrap();
            assert_eq!(expected, (coefficient * value) & 255);
            selected.check_against(&function.name, &[value], expected);
            generic.check_against(&function.name, &[value], expected);
        }
    }
    let mut forced_executions = 0;
    for coefficient in [0, 1, 2, 3, 5, 7, 15, 17, 31, 63, 127, 128, 129, 255] {
        let name = format!("multiply_{coefficient}");
        let source = format!("#include <stdint.h>\nuint8_t {name}(uint8_t a) {{ return (uint16_t)a * {coefficient}u; }}");
        let candidates = selected.stats[&name].selection_candidates;
        for candidate in 0..candidates {
            let mut executable = Executable::build_with_selection(
                &source,
                true,
                true,
                mos6502::SelectionPolicy::Candidate(candidate),
            );
            assert_eq!(executable.stats[&name].selected_candidate, candidate);
            for value in 0..256 {
                executable.check_against(&name, &[value], (coefficient * value) & 255);
                forced_executions += 1;
            }
        }
    }
    eprintln!("Multiplier-chain native executions: {} (all 256 coefficients and 256 byte inputs; plus forced alternatives)", 131072 + forced_executions);
}

#[test]
fn stdint_header_keeps_fixed_width_signatures_and_original_source_positions() {
    let source="#include <stdint.h>\n\nuint16_t widen(uint8_t a,int16_t b) { return (uint16_t)a+(uint16_t)b; }\n";
    let original = compile(source, false).unwrap();
    let function = &original.functions[0];
    assert_eq!(function.return_type, ir::Type::U16);
    assert_eq!(
        function.params.iter().map(|p| p.ty).collect::<Vec<_>>(),
        [ir::Type::U8, ir::Type::I16]
    );
    let mut executable = Executable::build(source, true);
    for a in [0u16, 1, 127, 128, 255] {
        for b in [0, 1, 32767, 32768, 65535] {
            assert_eq!(executable.check("widen", &[a, b]), a.wrapping_add(b));
        }
    }
    let broken = "#include <stdint.h>\n\nuint16_t broken(uint8_t a) {\n    return missing;\n}\n";
    let error = compile(broken, true).unwrap_err();
    assert_eq!(error.span.start, broken.find("missing").unwrap());
    assert!(
        error.render(broken).starts_with("4:12:"),
        "{}",
        error.render(broken)
    );
}
