//! Scalar instruction plans used inside CFGs must preserve snapshot storage,
//! C conversions and branch execution. Independent assembly measures the gap
//! left by generic CFG allocation.
mod support;

use eightbit_c::{compile_with_options, ir, mos6502, parser, CompileOptions};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use support::Cpu;

const SOURCE: &str = r#"
#include <stdint.h>
uint16_t gated_mul3(uint16_t x,uint8_t gate) {
    if(gate){return (uint16_t)((unsigned int)x*3u);}return 7u;
}
uint16_t gated_shift(uint16_t x,uint8_t n,uint8_t gate) {
    if(gate){return x>>n;}return 7u;
}
uint16_t gated_tradeoff(uint16_t x,uint8_t gate) {
    if(gate){return (uint16_t)((unsigned int)x*32767u);}return 7u;
}
uint8_t byte_product(uint8_t x,uint8_t y,uint8_t gate) {
    if(gate){return (uint8_t)((unsigned int)x*y);}return 7;
}
uint16_t live_product(uint16_t x,uint16_t y,uint8_t gate) {
    if(gate){uint16_t p=(uint16_t)((unsigned int)x*28u);return p+(x^y);}return 7u;
}
uint16_t computed_shift(uint16_t x,uint16_t y,uint8_t gate) {
    if(gate){uint8_t n=(uint8_t)((y+3u)&15u);uint16_t q=x+257u;return (q>>n)^x;}return 7u;
}
int16_t signed_shift(int16_t x,uint16_t n,uint8_t gate) {
    if(gate){return x>>n;}return 7;
}
uint16_t truncated(uint16_t x,uint8_t n,uint8_t gate) {
    if(gate){return (uint8_t)((unsigned int)x*3u)>>n;}return 7u;
}
uint16_t count_cast(uint16_t x,uint16_t n,uint8_t gate) {
    if(gate){return x>>(uint8_t)n;}return 7u;
}
uint16_t repeated_shift(uint16_t x,uint8_t n,uint8_t gate) {
    if(gate){uint16_t first=x>>n;uint16_t next=x+1u;return first+(next>>n);}return 7u;
}
uint16_t loop_ops(uint16_t x,uint8_t n,uint8_t gate) {
    if(gate){while(n){x=(uint16_t)((unsigned int)x*3u+7u);n--;}return x;}return 7u;
}
uint16_t local_mutation(uint16_t x,uint8_t n,uint8_t gate) {
    uint16_t saved=x;
    if(gate){x=(uint16_t)((unsigned int)x*3u);uint16_t q=saved>>n;return saved+x+q;}return 7u;
}
uint16_t gated_square(uint16_t x,uint8_t gate) {
    if(gate){return (uint16_t)((unsigned int)x*x);}return 7u;
}
uint16_t word_sum(uint16_t x,uint16_t y,uint8_t gate) {
    if(gate){return x+y;}return 7u;
}
uint16_t guarded_product(uint16_t x,uint8_t gate) {
    if(gate){/*@ assume(x<256u); @*/return x*3u;}return 7u;
}
"#;

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("cfg-expressions-{}", std::process::id()));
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
            eprintln!("Retained CFG-expression artifacts: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn run(tool: &str, args: &[&Path]) {
    let result = Command::new(tool).args(args).output().unwrap();
    assert!(
        result.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}
fn assemble(
    workspace: &Workspace,
    name: &str,
    assembly: &str,
) -> (Cpu, HashMap<String, u16>, usize) {
    let source = workspace.file(&format!("{name}.s"));
    let object = workspace.file(&format!("{name}.o"));
    let binary = workspace.file(&format!("{name}.bin"));
    let symbols = workspace.file(&format!("{name}.lbl"));
    let config = workspace.file("link.cfg");
    fs::write(&source, assembly).unwrap();
    fs::write(
        &config,
        "MEMORY { RAM: start=$8000,size=$7FFE,file=%O; }\nSEGMENTS { CODE: load=RAM,type=ro; }\n",
    )
    .unwrap();
    run("ca65", &[&source, Path::new("-o"), &object]);
    let hook = workspace.file(&format!("{name}-hook.s"));
    let hook_object = workspace.file(&format!("{name}-hook.o"));
    let mut args = vec![
        Path::new("-C"),
        &config,
        Path::new("-o"),
        &binary,
        Path::new("-Ln"),
        &symbols,
        &object,
    ];
    if assembly.contains(".import __eightbit_assert_fail") {
        fs::write(&hook, ".segment \"CODE\"\n.export __eightbit_assert_fail\n.proc __eightbit_assert_fail\nsta $6000\nstx $6001\nlda #1\nsta $6002\nrts\n.endproc\n").unwrap();
        run("ca65", &[&hook, Path::new("-o"), &hook_object]);
        args.push(&hook_object);
    }
    run("ld65", &args);
    let bytes = fs::read(binary).unwrap();
    let labels = fs::read_to_string(symbols)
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
    let mut cpu = Cpu::new(&bytes, 0x8000);
    cpu.allow_user_memory(0x6000, 3).unwrap();
    (cpu, labels, bytes.len())
}

#[derive(Clone)]
struct Observed {
    calls: usize,
    min: u64,
    max: u64,
    scratch: u16,
}
impl Default for Observed {
    fn default() -> Self {
        Self {
            calls: 0,
            min: u64::MAX,
            max: 0,
            scratch: 0,
        }
    }
}
impl Observed {
    fn record(&mut self, cpu: &Cpu) {
        self.calls += 1;
        self.min = self.min.min(cpu.last_cycles());
        self.max = self.max.max(cpu.last_cycles());
        self.scratch = self.scratch.max(cpu.last_scratch_bytes());
    }
}
struct Variant {
    name: String,
    cpu: Cpu,
    labels: HashMap<String, u16>,
    stats: HashMap<String, mos6502::FunctionStats>,
    observed: HashMap<String, Observed>,
}
impl Variant {
    fn new(workspace: &Workspace, name: &str, output: mos6502::Output) -> Self {
        let (cpu, labels, length) = assemble(workspace, name, &output.assembly);
        let hook = usize::from(output.assembly.contains(".import __eightbit_assert_fail")) * 12;
        assert_eq!(
            length,
            output
                .functions
                .iter()
                .map(|f| f.code_bytes as usize)
                .sum::<usize>()
                + hook
        );
        for (index, stats) in output.functions.iter().enumerate() {
            let start = usize::from(labels[&format!("_{}", stats.name)]);
            let end = output
                .functions
                .get(index + 1)
                .map_or(0x8000 + length - hook, |next| {
                    usize::from(labels[&format!("_{}", next.name)])
                });
            assert_eq!(
                end - start,
                stats.code_bytes as usize,
                "{name} {} linked size",
                stats.name
            );
        }
        Self {
            name: name.into(),
            cpu,
            labels,
            observed: output
                .functions
                .iter()
                .map(|f| (f.name.clone(), Observed::default()))
                .collect(),
            stats: output
                .functions
                .into_iter()
                .map(|f| (f.name.clone(), f))
                .collect(),
        }
    }
    fn check(&mut self, function: &ir::Function, args: &[u16], expected: Option<u16>) -> bool {
        let Some(stats) = self.stats.get(&function.name) else {
            return false;
        };
        let mut encoded = Vec::new();
        for (value, param) in args.iter().zip(&function.params) {
            encoded.push(*value as u8);
            if param.ty.bits() == 16 {
                encoded.push((value >> 8) as u8);
            }
        }
        self.cpu.memory[0x6000..0x6003].fill(0);
        let (value, _) = self
            .cpu
            .call_guarded(
                self.labels[&format!("_{}", function.name)],
                &encoded,
                stats.scratch_bytes,
            )
            .unwrap_or_else(|error| panic!("{} {}{args:?}: {error}", self.name, function.name));
        if let Some(expected) = expected {
            assert_eq!(self.cpu.memory[0x6002], 0, "unexpected guard failure");
            assert_eq!(
                value & function.return_type.mask(),
                expected,
                "{} {}{args:?} candidate{} {}",
                self.name,
                function.name,
                stats.selected_candidate,
                stats.selection_name
            );
            if let Some(cycles) = stats.cycles {
                assert_eq!(self.cpu.last_cycles(), u64::from(cycles));
            }
            self.observed
                .get_mut(&function.name)
                .unwrap()
                .record(&self.cpu);
        } else {
            assert_eq!(self.cpu.memory[0x6002], 1, "missing debug guard failure");
        }
        true
    }
}

struct Case {
    function: usize,
    args: Vec<u16>,
    expected: u16,
}
fn cases(program: &ir::Program) -> Vec<Case> {
    let indexes: HashMap<_, _> = program
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str(), i))
        .collect();
    let mut result = Vec::new();
    let mut add = |name: &str, args: &[u16], expected: u16| {
        let actual = ir::evaluate_program(program, name, args)
            .unwrap_or_else(|error| panic!("{name}{args:?}: {error}"));
        assert_eq!(actual, expected, "independent arithmetic {name}{args:?}");
        result.push(Case {
            function: indexes[name],
            args: args.to_vec(),
            expected,
        });
    };
    for x in 0..=u16::MAX {
        add("gated_mul3", &[x, 1], x.wrapping_mul(3));
        add("gated_mul3", &[x, 0], 7);
    }
    for x in 0..=255u16 {
        for y in 0..=255u16 {
            add("byte_product", &[x, y, 1], (x * y) & 255);
        }
        add("byte_product", &[x, 255, 0], 7);
        add("guarded_product", &[x, 1], x * 3);
    }
    let mut values = vec![
        0, 1, 2, 3, 7, 15, 16, 127, 128, 254, 255, 256, 257, 511, 512, 4095, 16383, 16384, 32766,
        32767, 32768, 32769, 0x5555, 0xaaaa, 0xff00, 65533, 65534, 65535,
    ];
    let mut seed = 0x6502_c0deu32;
    for _ in 0..32 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        values.push((seed >> 16) as u16);
    }
    values.sort_unstable();
    values.dedup();
    for &x in &values {
        for gate in [0, 1] {
            add(
                "gated_tradeoff",
                &[x, gate],
                if gate == 0 { 7 } else { x.wrapping_mul(32767) },
            );
            add(
                "gated_square",
                &[x, gate],
                if gate == 0 { 7 } else { x.wrapping_mul(x) },
            );
        }
        add("guarded_product", &[x, 0], 7);
        for n in 0..16u16 {
            for (name, expected) in [
                ("gated_shift", x >> n),
                ("signed_shift", ((x as i16) >> n) as u16),
                ("truncated", (x.wrapping_mul(3) & 255) >> n),
                (
                    "repeated_shift",
                    (x >> n).wrapping_add(x.wrapping_add(1) >> n),
                ),
                (
                    "local_mutation",
                    x.wrapping_add(x.wrapping_mul(3)).wrapping_add(x >> n),
                ),
            ] {
                add(name, &[x, n, 1], expected);
                add(name, &[x, n, 0], 7);
            }
            for high in [0, 0x100, 0x8000, 0xff00] {
                add("count_cast", &[x, high | n, 1], x >> n);
            }
        }
        for n in [16, 255, 256, 65535] {
            add("count_cast", &[x, n, 0], 7);
            add("signed_shift", &[x, n, 0], 7);
        }
        for n in 0..8u16 {
            let mut expected = x;
            for _ in 0..n {
                expected = expected.wrapping_mul(3).wrapping_add(7);
            }
            add("loop_ops", &[x, n, 1], expected);
            add("loop_ops", &[x, n, 0], 7);
        }
        for &y in &values {
            let count = y.wrapping_add(3) & 15;
            for (name, expected) in [
                ("live_product", x.wrapping_mul(28).wrapping_add(x ^ y)),
                ("computed_shift", (x.wrapping_add(257) >> count) ^ x),
                ("word_sum", x.wrapping_add(y)),
            ] {
                add(name, &[x, y, 1], expected);
            }
        }
    }
    result
}

fn host_oracle(workspace: &Workspace, program: &ir::Program, cases: &[Case]) {
    let mut source = format!("#include <stdio.h>\n{SOURCE}\nint main(int argc,char **argv){{\nif(argc!=3)return 1;\nFILE *in=fopen(argv[1],\"rb\"),*out=fopen(argv[2],\"wb\");\nif(!in||!out)return 2;\nuint8_t record[7];\nwhile(fread(record,1,7,in)==7){{\nuint16_t a[3];\nfor(uint8_t i=0;i<3;i++)a[i]=(uint16_t)(record[1+2*i]|((uint16_t)record[2+2*i]<<8));\nuint16_t result=0;\nswitch(record[0]){{\n");
    for (i, f) in program.functions.iter().enumerate() {
        let args = f
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                format!(
                    "({})a[{i}]",
                    match p.ty {
                        ir::Type::U8 => "uint8_t",
                        ir::Type::U16 => "uint16_t",
                        ir::Type::I16 => "int16_t",
                        _ => unreachable!(),
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        source += &format!("case {i}:result=(uint16_t){}({args});break;\n", f.name);
    }
    source += "default:return 3;}\nfputc(result&255,out);fputc(result>>8,out);\n}\nif(ferror(in)||ferror(out))return 4;\nfclose(in);return fclose(out)!=0;\n}\n";
    let file = workspace.file("host.c");
    let input = workspace.file("input.bin");
    fs::write(&file, source).unwrap();
    let mut records = Vec::with_capacity(cases.len() * 7);
    for case in cases {
        records.push(u8::try_from(case.function).unwrap());
        for i in 0..3 {
            records.extend(case.args.get(i).copied().unwrap_or(0).to_le_bytes());
        }
    }
    fs::write(&input, records).unwrap();
    for compiler in support::host_compilers() {
        let executable = workspace.file(&format!("host-{compiler}"));
        let output = workspace.file(&format!("output-{compiler}.bin"));
        run(
            compiler,
            &[
                Path::new("-std=c99"),
                Path::new("-O2"),
                Path::new("-Wall"),
                Path::new("-Wextra"),
                Path::new("-Werror"),
                &file,
                Path::new("-o"),
                &executable,
            ],
        );
        run(executable.to_str().unwrap(), &[&input, &output]);
        let bytes = fs::read(output).unwrap();
        assert_eq!(bytes.len(), cases.len() * 2);
        for (case, bytes) in cases.iter().zip(bytes.chunks_exact(2)) {
            assert_eq!(
                u16::from_le_bytes([bytes[0], bytes[1]]),
                case.expected,
                "{compiler} {}{:?}",
                program.functions[case.function].name,
                case.args
            );
        }
    }
}

#[test]
fn cfg_expression_plans_match_c_ir_native_and_independent_assembly() {
    let workspace = Workspace::new();
    let original = parser::parse(SOURCE).unwrap();
    let cases = cases(&original);
    host_oracle(&workspace, &original, &cases);
    let optimized = eightbit_c::compile(SOURCE, true).unwrap();
    for case in &cases {
        let name = &original.functions[case.function].name;
        assert_eq!(
            ir::evaluate_program(&optimized, name, &case.args).unwrap(),
            case.expected,
            "optimized IR {name}{:?}",
            case.args
        );
    }
    assert!(
        optimized.functions.iter().all(|f| f.cfg.is_some()),
        "fixtures must keep CFG boundaries"
    );
    let mut variants = Vec::new();
    let mut counts = HashMap::new();
    for (name, optimize, assembly, debug, policy) in [
        ("o0", false, false, false, mos6502::SelectionPolicy::Generic),
        (
            "generic",
            true,
            true,
            false,
            mos6502::SelectionPolicy::Generic,
        ),
        ("best", true, true, false, mos6502::SelectionPolicy::Best),
        (
            "fastest",
            true,
            true,
            false,
            mos6502::SelectionPolicy::Fastest,
        ),
        ("debug", true, true, true, mos6502::SelectionPolicy::Best),
    ] {
        let program = compile_with_options(
            SOURCE,
            &CompileOptions {
                optimize,
                debug_contracts: debug,
                roots: None,
            },
        )
        .unwrap();
        let output = mos6502::emit_program_with_selection(&program, assembly, policy).unwrap();
        if name == "best" {
            counts = output
                .functions
                .iter()
                .map(|f| (f.name.clone(), f.selection_candidates))
                .collect();
        }
        variants.push(Variant::new(&workspace, name, output));
    }
    for candidate in 0..*counts.values().max().unwrap() {
        let program = ir::Program {
            arrays: vec![],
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
        assert!(output
            .functions
            .iter()
            .all(|f| f.selected_candidate == candidate));
        variants.push(Variant::new(
            &workspace,
            &format!("candidate-{candidate}"),
            output,
        ));
    }
    let (mut hand, hand_labels, _) = assemble(
        &workspace,
        "hand",
        include_str!("fixtures/cfg_expressions_handwritten_6502.s"),
    );
    let mut hand_observed: HashMap<String, Observed> =
        ["gated_mul3", "gated_shift", "gated_tradeoff"]
            .into_iter()
            .map(|name| (name.into(), Observed::default()))
            .collect();
    let mut native_calls = 0usize;
    for case in &cases {
        let function = &original.functions[case.function];
        for variant in &mut variants {
            native_calls += usize::from(variant.check(function, &case.args, Some(case.expected)));
        }
        if let Some(observed) = hand_observed.get_mut(&function.name) {
            let mut encoded = Vec::new();
            for (arg, param) in case.args.iter().zip(&function.params) {
                encoded.push(*arg as u8);
                if param.ty.bits() == 16 {
                    encoded.push((arg >> 8) as u8);
                }
            }
            let result = hand
                .call_guarded(hand_labels[&format!("_{}", function.name)], &encoded, 1)
                .unwrap();
            assert_eq!(
                result.0, case.expected,
                "hand {}{:?}",
                function.name, case.args
            );
            // References are page-aligned. Generated plans are measured at
            // their actual placement instead of borrowing these formulas.
            let active = *case.args.last().unwrap() != 0;
            let cycles = if !active {
                16
            } else {
                match function.name.as_str() {
                    "gated_mul3" => 45,
                    "gated_tradeoff" => 44,
                    "gated_shift" if case.args[1] == 0 => 31,
                    "gated_shift" => 29 + 12 * u64::from(case.args[1]),
                    _ => unreachable!(),
                }
            };
            assert_eq!(hand.last_cycles(), cycles, "independent hand timing");
            observed.record(&hand);
            native_calls += 1;
        }
    }
    let guarded = original
        .functions
        .iter()
        .find(|f| f.name == "guarded_product")
        .unwrap();
    for x in [256, 257, 32768, 65535] {
        assert!(variants
            .iter_mut()
            .find(|v| v.name == "debug")
            .unwrap()
            .check(guarded, &[x, 1], None));
        native_calls += 1;
    }
    let mut csv=String::from("function,mode,inputs,bytes,min_cycles,max_cycles,allocated_scratch,written_scratch,candidate,selection,available\n");
    for function in &original.functions {
        for variant in &variants {
            if let Some(stats) = variant.stats.get(&function.name) {
                let seen = &variant.observed[&function.name];
                assert!(seen.calls > 0);
                csv += &format!(
                    "{},{},{},{},{},{},{},{},{},{},{}\n",
                    function.name,
                    variant.name,
                    seen.calls,
                    stats.code_bytes,
                    seen.min,
                    seen.max,
                    stats.scratch_bytes,
                    seen.scratch,
                    stats.selected_candidate,
                    stats.selection_name,
                    stats.selection_candidates
                );
            }
        }
        if let Some(seen) = hand_observed.get(&function.name) {
            let size = hand_labels[&format!("_{}_end", function.name)]
                - hand_labels[&format!("_{}", function.name)];
            assert_eq!(
                size,
                match function.name.as_str() {
                    "gated_mul3" => 30,
                    "gated_shift" => 29,
                    "gated_tradeoff" => 32,
                    _ => unreachable!(),
                }
            );
            csv += &format!(
                "{},hand,{},{},{},{},1,{},,,\n",
                function.name, seen.calls, size, seen.min, seen.max, seen.scratch
            );
        }
    }
    let report = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/cfg-expression-costs.csv");
    fs::write(&report, csv).unwrap();
    let best = variants.iter().find(|v| v.name == "best").unwrap();
    let generic = variants.iter().find(|v| v.name == "generic").unwrap();
    assert!(
        best.stats["gated_mul3"].code_bytes < generic.stats["gated_mul3"].code_bytes,
        "constant multiplication must benefit inside a branch"
    );
    assert!(
        best.stats["gated_shift"].code_bytes < generic.stats["gated_shift"].code_bytes,
        "variable shifts must benefit inside a branch"
    );
    let fast_tradeoff = variants
        .iter()
        .find(|variant| {
            variant.name.starts_with("candidate-")
                && variant
                    .stats
                    .get("gated_tradeoff")
                    .is_some_and(|stats| stats.selection_name == "cfg-expression-speed")
        })
        .expect("the coefficient tradeoff must expose a genuine speed candidate");
    assert!(
        fast_tradeoff.stats["gated_tradeoff"].code_bytes
            > generic.stats["gated_tradeoff"].code_bytes
    );
    assert!(fast_tradeoff.observed["gated_tradeoff"].max < generic.observed["gated_tradeoff"].max);
    // Whole-CFG timing stays unknown, so Fastest's documented size fallback
    // cannot infer path frequencies from this observed validation corpus.
    assert_eq!(best.stats["gated_tradeoff"].selected_candidate, 0);
    eprintln!("CFG-expression comparison: {} source-defined transactions, {native_calls} native executions, {} compiled images plus three independent hand routines. Report: {}",cases.len(),variants.len(),report.display());
}
