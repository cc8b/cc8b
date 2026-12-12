//! Ordinary C branch kernels checked against independent arithmetic, host C,
//! typed IR, every available native candidate and handwritten 6502 references.
//! The CPU model executes the generated native instructions during tests.
mod support;

use eightbit_c::{compile_with_options, ir, mos6502, parser, CompileOptions};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use support::Cpu;

const ADDITIONAL: &str = r#"
uint8_t guarded_sum(uint8_t a,uint8_t b) {
    if(a<b){return a+b;}return a-b;
}
uint8_t reverse_add(uint8_t value,uint8_t limit,uint8_t increment) {
    if(limit>value){return increment+value;}return value;
}
uint8_t add_equal(uint8_t value,uint8_t limit,uint8_t increment) {
    if(value==limit){return value+increment;}return value;
}
uint8_t add_above(uint8_t value,uint8_t limit,uint8_t increment) {
    if(value>limit){return value+increment;}return value;
}
uint8_t subtract_below(uint8_t value,uint8_t limit,uint8_t decrement) {
    if(value<limit){return value-decrement;}return value;
}
uint8_t signed_guard(int16_t value,int16_t limit,uint8_t increment) {
    if(value<limit){return (uint8_t)(value+increment);}return (uint8_t)value;
}
uint8_t mixed_compare(uint8_t value,int16_t limit,uint8_t increment) {
    if(value<limit){return value+increment;}return value;
}
uint16_t wide_result(uint8_t value,uint8_t limit,uint8_t increment) {
    if(value<limit){return value+increment;}return value;
}
uint16_t subtract_wide(uint8_t value,uint8_t limit,uint8_t decrement) {
    if(value<limit){return (uint16_t)(value-decrement);}return value;
}
uint8_t wide_condition(uint16_t value,uint16_t limit,uint8_t increment) {
    if(value<limit){return (uint8_t)(value+increment);}return (uint8_t)value;
}
uint8_t cast_word_condition(uint16_t value,uint8_t limit,uint8_t increment) {
    if((uint8_t)value<limit){return (uint8_t)value+increment;}return (uint8_t)value;
}
uint8_t cast_then_shift(uint8_t value,uint8_t limit,uint8_t increment) {
    if(value<limit){return (uint8_t)(value+increment)>>1;}return value;
}
uint8_t shared_result(uint8_t value,uint8_t limit,uint8_t increment) {
    uint8_t result=value;if(value<limit){result=value+increment;}return result^limit;
}
uint8_t nested_guard(uint8_t value,uint8_t limit,uint8_t increment) {
    if(value<limit){if(increment&1){return value+increment;}return value-increment;}return value;
}
uint8_t nested_direct(uint8_t value,uint8_t limit,uint8_t increment) {
    if(value<limit){if(increment<value){return value+increment;}return value-increment;}return value;
}
uint8_t snapshot_guard(uint8_t value,uint8_t limit,uint8_t increment) {
    uint8_t saved=value;if(value<limit){value=value+increment;return saved^value;}return value;
}
uint8_t compare_value(uint8_t value,uint8_t limit,uint8_t increment) {
    uint8_t compared=value<limit;if(compared){return compared+increment;}return value;
}
uint8_t guarded_average(uint8_t value,uint8_t limit,uint8_t increment) {
    if(value<limit){return (value+increment)>>1;}return value;
}
uint8_t guarded_call(uint8_t value,uint8_t limit,uint8_t increment) {
    if(increment&1){return add_below(value,limit,increment);}return value;
}
uint8_t guarded_contract(uint8_t value,uint8_t limit,uint8_t increment) {
    if(value<limit){/*@ assume(increment<128u); @*/return value+increment;}return value;
}
uint8_t mutated_value(uint8_t value,uint8_t limit,uint8_t increment) {
    if(value<limit){value=value+increment;}
    if(value>=limit){value=value-increment;}return value;
}
"#;

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("guarded-bytes-{}", std::process::id()));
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
            eprintln!("Retained guarded-byte artifacts: {}", self.0.display());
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
fn assemble(workspace: &Workspace, name: &str, source: &str) -> (Cpu, HashMap<String, u16>, usize) {
    let assembly = workspace.file(&format!("{name}.s"));
    let object = workspace.file(&format!("{name}.o"));
    let binary = workspace.file(&format!("{name}.bin"));
    let symbols = workspace.file(&format!("{name}.lbl"));
    let config = workspace.file("link.cfg");
    let source = if source.contains(".import __eightbit_assert_fail") {
        let source = source.replace(".import __eightbit_assert_fail\n", "");
        format!("{source}\n.segment \"CODE\"\n.export __eightbit_assert_fail\n.proc __eightbit_assert_fail\nsta $6000\nstx $6001\nlda #1\nsta $6002\nrts\n.endproc\n")
    } else {
        source.to_owned()
    };
    fs::write(&assembly, source).unwrap();
    fs::write(
        &config,
        "MEMORY { RAM: start=$8000,size=$7FFE,file=%O; }\nSEGMENTS { CODE: load=RAM,type=ro; }\n",
    )
    .unwrap();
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
    let labels = fs::read_to_string(symbols)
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
            length - hook,
            output
                .functions
                .iter()
                .map(|f| f.code_bytes as usize)
                .sum::<usize>()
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
    fn check(&mut self, function: &ir::Function, args: &[u16], expected: u16) -> bool {
        let Some(stats) = self.stats.get(&function.name) else {
            return false;
        };
        self.cpu.memory[0x6000..0x6003].fill(0);
        let (value, _) = self
            .cpu
            .call_guarded(
                self.labels[&format!("_{}", function.name)],
                &encode(function, args),
                stats.scratch_bytes,
            )
            .unwrap_or_else(|error| panic!("{} {}{args:?}: {error}", self.name, function.name));
        assert_eq!(
            self.cpu.memory[0x6002], 0,
            "unexpected assertion {} {}{args:?}",
            self.name, function.name
        );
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
        true
    }
}
fn encode(function: &ir::Function, args: &[u16]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (value, param) in args.iter().zip(&function.params) {
        bytes.push(*value as u8);
        if param.ty.bits() == 16 {
            bytes.push((value >> 8) as u8);
        }
    }
    bytes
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
        assert_eq!(
            ir::evaluate_program(program, name, args).unwrap(),
            expected,
            "original IR {name}{args:?}"
        );
        result.push(Case {
            function: indexes[name],
            args: args.to_vec(),
            expected,
        });
    };
    for a in 0..=255u16 {
        for b in 0..=255u16 {
            for c in [0, 1, 127, 128, 254, 255] {
                add(
                    "add_below",
                    &[a, b, c],
                    if a < b { (a + c) & 255 } else { a },
                );
                add(
                    "subtract_at_least",
                    &[a, b, c],
                    if a >= b { a.wrapping_sub(c) & 255 } else { a },
                );
            }
            add(
                "guarded_sum",
                &[a, b],
                if a < b { (a + b) & 255 } else { a - b },
            );
            let signed_a = i16::from(a as u8 as i8);
            let signed_b = i16::from(b as u8 as i8);
            let c = a ^ b;
            add(
                "signed_guard",
                &[signed_a as u16, signed_b as u16, c],
                if signed_a < signed_b {
                    (signed_a + c as i16) as u16 & 255
                } else {
                    a
                },
            );
            add(
                "mixed_compare",
                &[a, signed_b as u16, c],
                if (a as i16) < signed_b {
                    (a + c) & 255
                } else {
                    a
                },
            );
        }
    }
    let boundaries = [0, 1, 2, 7, 15, 63, 127, 128, 129, 254, 255];
    for a in boundaries {
        for b in boundaries {
            for c in boundaries {
                add(
                    "reverse_add",
                    &[a, b, c],
                    if a < b { (a + c) & 255 } else { a },
                );
                add(
                    "add_equal",
                    &[a, b, c],
                    if a == b { (a + c) & 255 } else { a },
                );
                add(
                    "add_above",
                    &[a, b, c],
                    if a > b { (a + c) & 255 } else { a },
                );
                add(
                    "subtract_below",
                    &[a, b, c],
                    if a < b { a.wrapping_sub(c) & 255 } else { a },
                );
                add("wide_result", &[a, b, c], if a < b { a + c } else { a });
                add(
                    "subtract_wide",
                    &[a, b, c],
                    if a < b { a.wrapping_sub(c) } else { a },
                );
                add(
                    "cast_then_shift",
                    &[a, b, c],
                    if a < b { ((a + c) & 255) >> 1 } else { a },
                );
                add(
                    "shared_result",
                    &[a, b, c],
                    (if a < b { (a + c) & 255 } else { a }) ^ b,
                );
                add(
                    "nested_guard",
                    &[a, b, c],
                    if a < b {
                        if c & 1 != 0 {
                            (a + c) & 255
                        } else {
                            a.wrapping_sub(c) & 255
                        }
                    } else {
                        a
                    },
                );
                add(
                    "nested_direct",
                    &[a, b, c],
                    if a < b {
                        if c < a {
                            (a + c) & 255
                        } else {
                            a.wrapping_sub(c) & 255
                        }
                    } else {
                        a
                    },
                );
                add(
                    "snapshot_guard",
                    &[a, b, c],
                    if a < b { a ^ ((a + c) & 255) } else { a },
                );
                add(
                    "compare_value",
                    &[a, b, c],
                    if a < b { (1 + c) & 255 } else { a },
                );
                add(
                    "guarded_average",
                    &[a, b, c],
                    if a < b { (a + c) >> 1 } else { a },
                );
                add(
                    "guarded_call",
                    &[a, b, c],
                    if c & 1 != 0 && a < b {
                        (a + c) & 255
                    } else {
                        a
                    },
                );
                if a >= b || c < 128 {
                    add(
                        "guarded_contract",
                        &[a, b, c],
                        if a < b { (a + c) & 255 } else { a },
                    );
                }
                let step = if a < b { (a + c) & 255 } else { a };
                add(
                    "mutated_value",
                    &[a, b, c],
                    if step >= b {
                        step.wrapping_sub(c) & 255
                    } else {
                        step
                    },
                );
            }
        }
    }
    let signed_words = [
        -32768i16, -32767, -257, -256, -255, -129, -128, -1, 0, 1, 127, 128, 255, 256, 32766, 32767,
    ];
    for a in signed_words {
        for b in signed_words {
            for c in [0, 1, 127, 255] {
                let sum = i32::from(a) + c;
                if a >= b || sum <= 32767 {
                    add(
                        "signed_guard",
                        &[a as u16, b as u16, c as u16],
                        if a < b {
                            sum as u16 & 255
                        } else {
                            a as u16 & 255
                        },
                    );
                }
            }
        }
        for b in boundaries {
            for c in boundaries {
                add(
                    "mixed_compare",
                    &[b, a as u16, c],
                    if (b as i16) < a { (b + c) & 255 } else { b },
                );
            }
        }
    }
    let words = [
        0, 1, 127, 128, 255, 256, 257, 32767, 32768, 65279, 65280, 65534, 65535,
    ];
    for a in words {
        for b in words {
            for c in boundaries {
                add(
                    "cast_word_condition",
                    &[a, b & 255, c],
                    if (a & 255) < (b & 255) {
                        a.wrapping_add(c) & 255
                    } else {
                        a & 255
                    },
                );
                add(
                    "wide_condition",
                    &[a, b, c],
                    if a < b {
                        a.wrapping_add(c) & 255
                    } else {
                        a & 255
                    },
                );
            }
        }
        for count in [0, 1, 2, 3, 7, 8, 127, 128, 254, 255] {
            add("accumulate", &[count, a], count.wrapping_mul(a));
        }
    }
    result
}
fn host_oracles(workspace: &Workspace, source: &str, program: &ir::Program, cases: &[Case]) {
    let mut driver=format!("#include <stdio.h>\n{source}\nint main(int argc,char **argv){{\nif(argc!=3)return 1;\nFILE *in=fopen(argv[1],\"rb\"),*out=fopen(argv[2],\"wb\");\nif(!in||!out)return 2;\nuint8_t record[7];\nwhile(fread(record,1,7,in)==7){{\nuint16_t a[3];\nfor(uint8_t i=0;i<3;i++)a[i]=(uint16_t)(record[1+2*i]|((uint16_t)record[2+2*i]<<8));\nuint16_t result=0;\nswitch(record[0]){{\n");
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
        driver += &format!("case {i}:result=(uint16_t){}({args});break;\n", f.name);
    }
    driver+="default:return 3;}\nfputc(result&255,out);fputc(result>>8,out);\n}\nif(ferror(in)||ferror(out))return 4;\nfclose(in);return fclose(out)!=0;\n}\n";
    let file = workspace.file("host.c");
    let input = workspace.file("host-input.bin");
    fs::write(&file, driver).unwrap();
    let mut records = Vec::with_capacity(cases.len() * 7);
    for case in cases {
        records.push(case.function as u8);
        for i in 0..3 {
            records.extend(case.args.get(i).copied().unwrap_or(0).to_le_bytes());
        }
    }
    fs::write(&input, records).unwrap();
    for compiler in support::host_compilers() {
        let executable = workspace.file(&format!("host-{compiler}"));
        let output = workspace.file(&format!("host-{compiler}.bin"));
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
fn guarded_byte_cfgs_match_c_ir_native_and_handwritten_costs() {
    let workspace = Workspace::new();
    // Keep the actual explorer source unchanged: no casts added to help selection.
    let source = format!(
        "{}\n{ADDITIONAL}",
        include_str!("../examples/carry_kernels.c")
    );
    let original = parser::parse(&source).unwrap();
    let cases = cases(&original);
    host_oracles(&workspace, &source, &original, &cases);
    let optimized = eightbit_c::compile(&source, true).unwrap();
    for case in &cases {
        let function = &original.functions[case.function];
        assert_eq!(
            ir::evaluate_program(&optimized, &function.name, &case.args).unwrap(),
            case.expected,
            "optimized IR {}{:?}",
            function.name,
            case.args
        );
    }
    let mut variants = Vec::new();
    let mut counts = HashMap::new();
    for (name, optimize, assembly, debug, policy) in [
        ("o0", false, false, false, mos6502::SelectionPolicy::Generic),
        (
            "o1_no_asm",
            true,
            false,
            false,
            mos6502::SelectionPolicy::Generic,
        ),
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
            &source,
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
    let (mut hand, labels, _) = assemble(
        &workspace,
        "hand",
        include_str!("fixtures/guarded_bytes_handwritten_6502.s"),
    );
    let mut hand_seen: HashMap<String, Observed> =
        ["add_below", "subtract_at_least", "guarded_sum"]
            .into_iter()
            .map(|name| (name.into(), Observed::default()))
            .collect();
    let mut native_calls = 0;
    for case in &cases {
        let function = &original.functions[case.function];
        for variant in &mut variants {
            native_calls += usize::from(variant.check(function, &case.args, case.expected));
        }
        if let Some(seen) = hand_seen.get_mut(&function.name) {
            let entry = labels[&format!("_{}", function.name)];
            let (value, _) = hand
                .call_guarded(entry, &encode(function, &case.args), 0)
                .unwrap();
            assert_eq!(
                value & 255,
                case.expected,
                "hand {}{:?}",
                function.name,
                case.args
            );
            let (taken, destination, base) = match function.name.as_str() {
                "add_below" => (
                    case.args[0] >= case.args[1],
                    entry + 8,
                    if case.args[0] >= case.args[1] { 15 } else { 17 },
                ),
                "subtract_at_least" => (
                    case.args[0] < case.args[1],
                    entry + 8,
                    if case.args[0] < case.args[1] { 15 } else { 17 },
                ),
                "guarded_sum" => (
                    case.args[0] < case.args[1],
                    entry + 9,
                    if case.args[0] < case.args[1] { 18 } else { 17 },
                ),
                _ => unreachable!(),
            };
            let page_penalty = u64::from(taken && (entry + 6) & 0xff00 != destination & 0xff00);
            assert_eq!(
                hand.last_cycles(),
                base + page_penalty,
                "independent hand timing {}{:?}",
                function.name,
                case.args
            );
            seen.record(&hand);
            native_calls += 1;
        }
    }
    let guarded = original
        .functions
        .iter()
        .find(|f| f.name == "guarded_contract")
        .unwrap();
    let debug = variants.iter_mut().find(|v| v.name == "debug").unwrap();
    for args in [[0, 1, 128], [7, 8, 255]] {
        debug.cpu.memory[0x6000..0x6003].fill(0);
        debug
            .cpu
            .call_guarded(
                debug.labels["_guarded_contract"],
                &encode(guarded, &args),
                debug.stats["guarded_contract"].scratch_bytes,
            )
            .unwrap();
        assert_eq!(debug.cpu.memory[0x6002], 1, "required debug guard was lost");
        native_calls += 1;
    }
    assert_eq!(
        labels["_add_below"] & 255,
        0xf8,
        "first hand reference must exercise taken branch page crossing"
    );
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
        if let Some(seen) = hand_seen.get(&function.name) {
            let size =
                labels[&format!("_{}_end", function.name)] - labels[&format!("_{}", function.name)];
            assert_eq!(
                size,
                if function.name == "guarded_sum" {
                    12
                } else {
                    9
                }
            );
            assert_eq!(seen.scratch, 0);
            csv += &format!(
                "{},hand,{},{},{},{},0,0,,,\n",
                function.name, seen.calls, size, seen.min, seen.max
            );
        }
    }
    let best = variants.iter().find(|v| v.name == "best").unwrap();
    for (name, bytes) in [
        ("add_below", 9),
        ("subtract_at_least", 9),
        ("guarded_sum", 12),
    ] {
        assert_eq!(
            best.stats[name].code_bytes, bytes,
            "{name} should match independent hand size"
        );
        assert_eq!(
            best.stats[name].scratch_bytes, 0,
            "{name} should need no temporary zero page"
        );
        assert_eq!(
            best.observed[name].scratch, 0,
            "{name} unexpectedly wrote scratch"
        );
    }
    let report = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/guarded-bytes-costs.csv");
    fs::write(&report, csv).unwrap();
    eprintln!("Guarded-byte comparison: {} source-defined cases, {native_calls} native executions, {} compiler images plus three independent handwritten references. Report: {}",cases.len(),variants.len(),report.display());
}
