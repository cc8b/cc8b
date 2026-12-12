//! Differential tests for word instruction selection. Inputs are checked
//! against the original parsed C, independent arithmetic, ordinary host C,
//! and actual assembled NMOS 6502 bytes. The CPU here is test infrastructure.
mod support;

use eightbit_c::{ir, mos6502, parser};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use support::Cpu;

const COEFFICIENTS: [u16; 31] = [
    0, 1, 2, 3, 4, 7, 8, 15, 16, 17, 28, 31, 32, 63, 64, 127, 128, 255, 256, 257, 511, 512, 1023,
    1024, 32767, 32768, 32769, 43690, 43691, 65534, 65535,
];
const KERNELS: &str = r#"
uint16_t left_constant(uint16_t a) {return (uint16_t)(28u*(unsigned int)a);}
uint16_t byte_operand(uint16_t a) {return (uint16_t)((unsigned int)(uint8_t)a*257u);}
uint8_t low_product(uint16_t a) {return (uint16_t)((unsigned int)a*257u);}
uint16_t narrow_product(uint16_t a) {return (uint8_t)((unsigned int)a*3u);}
uint16_t cast_before_shift(uint16_t a) {return (uint8_t)((unsigned int)a*28u)>>1;}
uint16_t shared_product(uint16_t a,uint16_t b) {
    uint16_t product=(uint16_t)((unsigned int)a*28u); return product+(product^b);
}
uint16_t add_product(uint16_t a,uint16_t b) {return (uint16_t)((unsigned int)a*28u)+b;}
uint16_t truncated_add(uint16_t a,uint16_t b) {return (uint8_t)((unsigned int)a*257u)+b;}
uint16_t variable_product(uint16_t a,uint16_t b) {return (uint16_t)((unsigned int)a*b);}
uint16_t square(uint16_t a) {return (uint16_t)((unsigned int)a*a);}
int16_t signed_product(int16_t a,int16_t b) {return a*b;}
uint16_t product_byte_operand(uint16_t a,uint16_t b) {return (uint16_t)((unsigned int)(uint8_t)a*b);}
uint16_t product_byte_result(uint16_t a,uint16_t b) {return (uint8_t)((unsigned int)a*b);}
uint16_t product_then_shift(uint16_t a,uint16_t b) {return (uint16_t)((unsigned int)a*b)>>1;}
uint16_t shared_variable_product(uint16_t a,uint16_t b) {
    uint16_t product=(uint16_t)((unsigned int)a*b); return product+(product^a);
}
int16_t signed_mul3(int16_t a) {return a*3;}
int16_t signed_affine(int16_t a,int16_t b) {return a*3+b;}
uint16_t tile_offset(uint8_t row,uint8_t column) {return row*28+column;}
uint16_t left16(uint16_t a,uint8_t n) {return (uint16_t)((unsigned int)a<<n);}
uint16_t right16(uint16_t a,uint8_t n) {return a>>n;}
int16_t signed_right16(int16_t a,uint8_t n) {return a>>n;}
int16_t signed_left16(int16_t a,uint8_t n) {return a<<n;}
uint16_t left_wordcount(uint16_t a,uint16_t n) {return (uint16_t)((unsigned int)a<<n);}
uint16_t signed_count(uint16_t a,int16_t n) {return a>>n;}
uint16_t complex_right(uint16_t a,uint8_t n) {return (uint16_t)(a+257u)>>n;}
uint16_t complex_count(uint16_t a,uint8_t n) {return a>>(uint8_t)(n&15);}
uint16_t count_cast(uint16_t a,uint16_t n) {return a>>(uint8_t)n;}
uint16_t narrow_shift(uint16_t a,uint8_t n) {return (uint8_t)(a>>n);}
uint16_t wide_byte_shift(uint8_t a,uint8_t n) {return (uint16_t)((unsigned int)a<<n);}
uint8_t early_cast_right(uint16_t a,uint8_t n) {return (uint8_t)a>>n;}
uint16_t signed_then_unsigned(int16_t a,uint8_t n) {return (uint16_t)a>>n;}
"#;

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("word-selection-{}", std::process::id()));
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
            eprintln!("Retained word-selection artifacts: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn run(tool: &str, arguments: &[&Path]) {
    let output = Command::new(tool).args(arguments).output().unwrap();
    assert!(
        output.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[derive(Clone)]
struct Measurement {
    calls: usize,
    min: u64,
    max: u64,
    scratch: u16,
}
impl Default for Measurement {
    fn default() -> Self {
        Self {
            calls: 0,
            min: u64::MAX,
            max: 0,
            scratch: 0,
        }
    }
}
struct Variant {
    name: String,
    cpu: Cpu,
    labels: HashMap<String, u16>,
    stats: HashMap<String, mos6502::FunctionStats>,
    observed: HashMap<String, Measurement>,
}
impl Variant {
    fn assemble(workspace: &Workspace, name: String, output: mos6502::Output) -> Self {
        assert!(
            !output.assembly.lines().any(|line| line.trim() == "cld"),
            "{name}: every word-selection candidate must use binary-mode entry"
        );
        let assembly = workspace.file(&format!("{name}.s"));
        let object = workspace.file(&format!("{name}.o"));
        let binary = workspace.file(&format!("{name}.bin"));
        let symbols = workspace.file(&format!("{name}.lbl"));
        let config = workspace.file("link.cfg");
        fs::write(&assembly, output.assembly).unwrap();
        fs::write(&config, "MEMORY { RAM: start=$8000, size=$7FFE, file=%O; }\nSEGMENTS { CODE: load=RAM, type=ro; }\n").unwrap();
        run("ca65", &[&assembly, Path::new("-o"), &object]);
        run(
            "ld65",
            &[
                Path::new("-C"),
                &config,
                Path::new("-o"),
                &binary,
                Path::new("-Ln"),
                &symbols,
                &object,
            ],
        );
        let bytes = fs::read(binary).unwrap();
        let labels: HashMap<String, u16> = fs::read_to_string(symbols)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let columns: Vec<_> = line.split_whitespace().collect();
                (columns.len() == 3 && columns[0] == "al").then(|| {
                    (
                        columns[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(columns[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        assert_eq!(
            bytes.len() as u32,
            output.functions.iter().map(|s| s.code_bytes).sum::<u32>()
        );
        for (index, stats) in output.functions.iter().enumerate() {
            let start = usize::from(labels[&format!("_{}", stats.name)]);
            let end = output
                .functions
                .get(index + 1)
                .map_or(0x8000 + bytes.len(), |next| {
                    usize::from(labels[&format!("_{}", next.name)])
                });
            assert_eq!(
                stats.code_bytes as usize,
                end - start,
                "{name} {} linked size",
                stats.name
            );
        }
        Self {
            name,
            cpu: Cpu::new(&bytes, 0x8000),
            labels,
            observed: output
                .functions
                .iter()
                .map(|s| (s.name.clone(), Measurement::default()))
                .collect(),
            stats: output
                .functions
                .into_iter()
                .map(|s| (s.name.clone(), s))
                .collect(),
        }
    }
    fn check(&mut self, function: &ir::Function, arguments: &[u16], expected: u16) -> bool {
        let Some(stats) = self.stats.get(&function.name) else {
            return false;
        };
        let mut encoded = Vec::with_capacity(4);
        for (value, parameter) in arguments.iter().zip(&function.params) {
            encoded.push(*value as u8);
            if parameter.ty.bits() == 16 {
                encoded.push((value >> 8) as u8);
            }
        }
        let result = self
            .cpu
            .call_guarded(
                self.labels[&format!("_{}", function.name)],
                &encoded,
                stats.scratch_bytes,
            )
            .unwrap_or_else(|error| {
                panic!("{} {}{arguments:?}: {error}", self.name, function.name)
            });
        assert_eq!(
            result.0 & function.return_type.mask(),
            expected,
            "{} {}{arguments:?}, candidate {} ({})",
            self.name,
            function.name,
            stats.selected_candidate,
            stats.selection_name
        );
        let cycles = self.cpu.last_cycles();
        if let Some(reported) = stats.cycles {
            assert_eq!(
                cycles,
                u64::from(reported),
                "{} {} static cycles",
                self.name,
                function.name
            );
        }
        let observed = self.observed.get_mut(&function.name).unwrap();
        observed.calls += 1;
        observed.min = observed.min.min(cycles);
        observed.max = observed.max.max(cycles);
        observed.scratch = observed.scratch.max(self.cpu.last_scratch_bytes());
        true
    }
}

struct Case {
    function: usize,
    arguments: Vec<u16>,
    expected: u16,
}
fn add_case(
    original: &ir::Program,
    cases: &mut Vec<Case>,
    name: &str,
    arguments: &[u16],
    expected: u16,
) {
    let function = original
        .functions
        .iter()
        .position(|f| f.name == name)
        .unwrap();
    let actual = ir::evaluate_program(original, name, arguments)
        .unwrap_or_else(|error| panic!("original {name}{arguments:?}: {error}"));
    assert_eq!(
        actual, expected,
        "independent arithmetic {name}{arguments:?}"
    );
    cases.push(Case {
        function,
        arguments: arguments.to_vec(),
        expected,
    });
}
fn values() -> Vec<u16> {
    let mut values = vec![
        0, 1, 2, 3, 7, 15, 16, 127, 128, 254, 255, 256, 257, 511, 512, 1023, 4095, 4096, 16383,
        16384, 32766, 32767, 32768, 32769, 0x5555, 0xaaaa, 0xff00, 65533, 65534, 65535,
    ];
    let mut seed = 0x6502_cafe_d00d_beefu64;
    for _ in 0..128 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        values.push((seed >> 32) as u16);
    }
    values.sort_unstable();
    values.dedup();
    values
}
fn cases(original: &ir::Program) -> Vec<Case> {
    let mut cases = Vec::new();
    let values = values();
    for coefficient in COEFFICIENTS {
        let name = format!("mul_{coefficient}");
        if [3, 28, 256, 65535].contains(&coefficient) {
            for a in 0..=65535u16 {
                add_case(
                    original,
                    &mut cases,
                    &name,
                    &[a],
                    a.wrapping_mul(coefficient),
                );
            }
        } else {
            for &a in &values {
                add_case(
                    original,
                    &mut cases,
                    &name,
                    &[a],
                    a.wrapping_mul(coefficient),
                );
            }
        }
    }
    for &a in &values {
        for (name, expected) in [
            ("left_constant", a.wrapping_mul(28)),
            ("byte_operand", (a & 255).wrapping_mul(257)),
            ("low_product", a.wrapping_mul(257) & 255),
            ("narrow_product", a.wrapping_mul(3) & 255),
            ("cast_before_shift", (a.wrapping_mul(28) & 255) >> 1),
            ("square", a.wrapping_mul(a)),
        ] {
            add_case(original, &mut cases, name, &[a], expected);
        }
        let signed = i32::from(a as i16);
        if (-32768..=32767).contains(&(signed * 3)) {
            add_case(
                original,
                &mut cases,
                "signed_mul3",
                &[a],
                (signed * 3) as u16,
            );
        }
        for &b in &values {
            let product = a.wrapping_mul(28);
            for (name, expected) in [
                ("shared_product", product.wrapping_add(product ^ b)),
                ("add_product", product.wrapping_add(b)),
                ("truncated_add", (a.wrapping_mul(257) & 255).wrapping_add(b)),
                ("variable_product", a.wrapping_mul(b)),
                ("product_byte_operand", (a & 255).wrapping_mul(b)),
                ("product_byte_result", a.wrapping_mul(b) & 255),
                ("product_then_shift", a.wrapping_mul(b) >> 1),
                (
                    "shared_variable_product",
                    a.wrapping_mul(b).wrapping_add(a.wrapping_mul(b) ^ a),
                ),
            ] {
                add_case(original, &mut cases, name, &[a, b], expected);
            }
            let sum = signed * 3 + i32::from(b as i16);
            if (-32768..=32767).contains(&(signed * 3)) && (-32768..=32767).contains(&sum) {
                add_case(original, &mut cases, "signed_affine", &[a, b], sum as u16);
            }
            let product = signed * i32::from(b as i16);
            if (-32768..=32767).contains(&product) {
                add_case(
                    original,
                    &mut cases,
                    "signed_product",
                    &[a, b],
                    product as u16,
                );
            }
        }
    }
    for row in 0..=255u16 {
        for column in 0..=255u16 {
            add_case(
                original,
                &mut cases,
                "tile_offset",
                &[row, column],
                row * 28 + column,
            );
            add_case(
                original,
                &mut cases,
                "variable_product",
                &[row, column],
                row * column,
            );
        }
    }
    let signed_boundaries = [
        -32768i16, -32767, -16384, -256, -182, -181, -129, -128, -127, -7, -3, -2, -1, 0, 1, 2, 3,
        7, 127, 128, 129, 181, 182, 255, 256, 16383, 32767,
    ];
    for a in signed_boundaries {
        for b in signed_boundaries {
            let product = i32::from(a) * i32::from(b);
            if (-32768..=32767).contains(&product) {
                add_case(
                    original,
                    &mut cases,
                    "signed_product",
                    &[a as u16, b as u16],
                    product as u16,
                );
            } else {
                assert!(
                    ir::evaluate_program(original, "signed_product", &[a as u16, b as u16])
                        .is_err()
                );
            }
        }
    }
    for &a in &values {
        for n in 0..16u16 {
            for (name, expected) in [
                ("left16", a.wrapping_shl(u32::from(n))),
                ("right16", a >> n),
                ("signed_right16", ((a as i16) >> n) as u16),
                ("left_wordcount", a.wrapping_shl(u32::from(n))),
                ("signed_count", a >> n),
                ("complex_right", a.wrapping_add(257) >> n),
                ("narrow_shift", (a >> n) & 255),
                ("early_cast_right", (a & 255) >> n),
                ("signed_then_unsigned", a >> n),
            ] {
                add_case(original, &mut cases, name, &[a, n], expected);
            }
            for (prefix, expected) in [
                ("constant_left", a.wrapping_shl(u32::from(n))),
                ("constant_right", a >> n),
                ("constant_signed_right", ((a as i16) >> n) as u16),
            ] {
                add_case(
                    original,
                    &mut cases,
                    &format!("{prefix}_{n}"),
                    &[a],
                    expected,
                );
            }
            // Truncation of a word count is semantically significant: 0x100
            // becomes zero, and is defined even though a direct shift is not.
            for high in [0u16, 1, 128, 255] {
                add_case(
                    original,
                    &mut cases,
                    "count_cast",
                    &[a, (high << 8) | n],
                    a >> n,
                );
            }
            for high in [0u16, 16, 128, 240] {
                add_case(
                    original,
                    &mut cases,
                    "complex_count",
                    &[a, high | n],
                    a >> n,
                );
            }
            if a <= (32767u16 >> n) {
                add_case(original, &mut cases, "signed_left16", &[a, n], a << n);
            }
        }
    }
    // All low-byte patterns at sign/carry boundary high bytes, all legal counts.
    for a in 0..=255u16 {
        for n in 0..16u16 {
            add_case(
                original,
                &mut cases,
                "wide_byte_shift",
                &[a, n],
                a.wrapping_shl(u32::from(n)),
            );
            for high in [0u16, 0x7f00, 0x8000, 0xff00] {
                let value = high | a;
                add_case(
                    original,
                    &mut cases,
                    "left16",
                    &[value, n],
                    value.wrapping_shl(u32::from(n)),
                );
                add_case(original, &mut cases, "right16", &[value, n], value >> n);
                add_case(
                    original,
                    &mut cases,
                    "signed_right16",
                    &[value, n],
                    ((value as i16) >> n) as u16,
                );
            }
        }
    }
    for n in 0..16u16 {
        let maximum = 32767u16 >> n;
        for a in [0, maximum / 2, maximum.saturating_sub(1), maximum] {
            add_case(original, &mut cases, "signed_left16", &[a, n], a << n);
        }
    }
    // These are outside the original C16 defined domain. In particular a word
    // count cast maps 256 to zero (tested above), but 511/65535 to 255, not 15.
    // No backend result on an undefined input is treated as a correctness oracle.
    for (name, counts) in [
        ("count_cast", &[16u16, 255, 511, 65535][..]),
        ("left_wordcount", &[16u16, 255, 256, 65535][..]),
        ("signed_count", &[16u16, 255, 32768, 65535][..]),
    ] {
        for &count in counts {
            assert!(ir::evaluate_program(original, name, &[0x8001, count]).is_err());
        }
    }
    cases
}

fn check_host(workspace: &Workspace, source: &str, original: &ir::Program, cases: &[Case]) {
    let mut driver = format!("#include <stdio.h>\n{source}\nint main(int argc,char **argv) {{\nif(argc!=3)return 1;\nFILE *in=fopen(argv[1],\"rb\"),*out=fopen(argv[2],\"wb\");\nif(!in||!out)return 2;\nunsigned char record[5];\nwhile(fread(record,1,5,in)==5){{\nuint16_t a=(uint16_t)(record[1]|((uint16_t)record[2]<<8));\nuint16_t b=(uint16_t)(record[3]|((uint16_t)record[4]<<8));\nuint16_t result=0;\nswitch(record[0]){{\n");
    for (index, function) in original.functions.iter().enumerate() {
        let args = function
            .params
            .iter()
            .enumerate()
            .map(|(i, param)| {
                let spelling = match param.ty {
                    ir::Type::U8 => "uint8_t",
                    ir::Type::U16 => "uint16_t",
                    ir::Type::I16 => "int16_t",
                    _ => unreachable!(),
                };
                format!("({spelling}){}", if i == 0 { "a" } else { "b" })
            })
            .collect::<Vec<_>>()
            .join(",");
        driver += &format!(
            "case {index}:result=(uint16_t){}({args});break;\n",
            function.name
        );
    }
    driver += "default:return 3;}\nfputc(result&255,out);fputc(result>>8,out);\n}\nif(ferror(in)||ferror(out))return 4;\nfclose(in);return fclose(out)!=0;\n}\n";
    let host_c = workspace.file("host.c");
    let host = workspace.file("host");
    let input = workspace.file("host-input.bin");
    let output = workspace.file("host-output.bin");
    fs::write(&host_c, driver).unwrap();
    let mut records = Vec::with_capacity(cases.len() * 5);
    for case in cases {
        records.push(u8::try_from(case.function).unwrap());
        records.extend(case.arguments[0].to_le_bytes());
        records.extend(case.arguments.get(1).copied().unwrap_or(0).to_le_bytes());
    }
    fs::write(&input, records).unwrap();
    run(
        "cc",
        &[
            Path::new("-std=c99"),
            Path::new("-O2"),
            Path::new("-Wall"),
            Path::new("-Wextra"),
            Path::new("-Werror"),
            &host_c,
            Path::new("-o"),
            &host,
        ],
    );
    run(host.to_str().unwrap(), &[&input, &output]);
    let bytes = fs::read(output).unwrap();
    assert_eq!(bytes.len(), cases.len() * 2);
    for (case, bytes) in cases.iter().zip(bytes.chunks_exact(2)) {
        assert_eq!(
            u16::from_le_bytes([bytes[0], bytes[1]]),
            case.expected,
            "host {}{:?}",
            original.functions[case.function].name,
            case.arguments
        );
    }
}

#[test]
fn word_candidates_match_original_c_host_c_and_assembled_native_execution() {
    let workspace = Workspace::new();
    let mut source = String::from("#include <stdint.h>\n");
    for coefficient in COEFFICIENTS {
        source += &format!("uint16_t mul_{coefficient}(uint16_t a){{return (uint16_t)((unsigned int)a*{coefficient}u);}}\n");
    }
    for count in 0..16 {
        source += &format!(
            "uint16_t constant_left_{count}(uint16_t a){{return (uint16_t)((unsigned int)a<<{count});}}\n\
             uint16_t constant_right_{count}(uint16_t a){{return a>>{count};}}\n\
             int16_t constant_signed_right_{count}(int16_t a){{return a>>{count};}}\n"
        );
    }
    source += KERNELS;
    let original = parser::parse(&source).unwrap();
    let cases = cases(&original);
    check_host(&workspace, &source, &original, &cases);
    let plain = eightbit_c::compile(&source, false).unwrap();
    let optimized = eightbit_c::compile(&source, true).unwrap();
    let mut variants = vec![Variant::assemble(
        &workspace,
        "o0_generic".into(),
        mos6502::emit_program_with_selection(&plain, false, mos6502::SelectionPolicy::Generic)
            .unwrap(),
    )];
    let mut counts = HashMap::new();
    for (name, policy) in [
        ("best", mos6502::SelectionPolicy::Best),
        ("fastest", mos6502::SelectionPolicy::Fastest),
        ("generic", mos6502::SelectionPolicy::Generic),
    ] {
        let output = mos6502::emit_program_with_selection(&optimized, true, policy).unwrap();
        if name == "best" {
            counts = output
                .functions
                .iter()
                .map(|s| (s.name.clone(), s.selection_candidates))
                .collect();
        }
        variants.push(Variant::assemble(&workspace, name.into(), output));
    }
    let max_candidates = *counts.values().max().unwrap();
    assert!(
        max_candidates <= 32,
        "unexpectedly unbounded selection matrix: {max_candidates}"
    );
    for candidate in 0..max_candidates {
        // A forced image contains only kernels for which that candidate exists.
        // There is no substitution of the last candidate for a missing index.
        let program = ir::Program {
            arrays: Vec::new(),
            functions: optimized
                .functions
                .iter()
                .filter(|f| counts[&f.name] > candidate)
                .cloned()
                .collect(),
        };
        let output = mos6502::emit_program_with_selection(
            &program,
            true,
            mos6502::SelectionPolicy::Candidate(candidate),
        )
        .unwrap();
        for stats in &output.functions {
            assert_eq!(stats.selected_candidate, candidate);
        }
        variants.push(Variant::assemble(
            &workspace,
            format!("candidate_{candidate}"),
            output,
        ));
    }
    let mut native_calls = 0usize;
    for case in &cases {
        let function = &original.functions[case.function];
        for variant in &mut variants {
            native_calls += usize::from(variant.check(function, &case.arguments, case.expected));
        }
    }
    let mut csv = "function,mode,inputs,bytes,cycles_min,cycles_max,scratch_declared,scratch_written,candidate,selection,available\n".to_owned();
    for function in &original.functions {
        for variant in &variants {
            if let Some(stats) = variant.stats.get(&function.name) {
                let observed = &variant.observed[&function.name];
                assert!(observed.calls > 0, "{} received no cases", function.name);
                csv += &format!(
                    "{},{},{},{},{},{},{},{},{},{},{}\n",
                    function.name,
                    variant.name,
                    observed.calls,
                    stats.code_bytes,
                    observed.min,
                    observed.max,
                    stats.scratch_bytes,
                    observed.scratch,
                    stats.selected_candidate,
                    stats.selection_name,
                    stats.selection_candidates
                );
            }
        }
    }
    let report = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/word-selection-costs.csv");
    fs::write(&report, csv).unwrap();
    eprintln!("Word-selection comparison: {} source-defined inputs, {native_calls} native executions, {} policy/candidate images. Report: {}", cases.len(), variants.len(), report.display());
}
