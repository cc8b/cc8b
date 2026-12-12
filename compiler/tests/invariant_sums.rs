//! Invariant-word reductions compared with ordinary C, original/optimized IR,
//! all native candidates, and independent 6502 size/speed reference routines.
mod support;
use eightbit_c::{cfg, compile_with_options, ir, mos6502, parser, CompileOptions};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use support::{Cpu, MemoryAccess};

const ADDITIONAL: &str = r#"
#include <eightbit.h>
uint16_t reordered(uint16_t poison,uint16_t increment,uint8_t count) {
    if(0u){return poison;}uint16_t total=0;
    for(uint8_t cursor=0;cursor<count;cursor++){total=total+increment;}return total;
}
uint16_t byte_step(uint8_t count,uint8_t increment,uint16_t poison) {
    if(0u){return poison;}uint16_t result=0;
    for(uint8_t i=0;i<count;i++){result=result+increment;}return result;
}
uint16_t commuted(uint8_t count,uint16_t increment) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){result=increment+result;}return result;
}
uint16_t invariant_local(uint8_t count,uint16_t increment) {
    uint16_t step=increment;uint16_t result=0;
    for(uint8_t i=0;i<count;i++){result=result+step;}return result;
}
uint16_t constant_zero(uint8_t count) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){result=result+0u;}return result;
}
uint16_t constant_255(uint8_t count) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){result=result+255u;}return result;
}
uint16_t constant_256(uint8_t count) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){result=result+256u;}return result;
}
uint16_t constant_257(uint8_t count) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){result=result+257u;}return result;
}
uint16_t constant_65535(uint8_t count) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){result=result+65535u;}return result;
}
uint16_t constant_count(uint16_t increment) {
    uint16_t result=0;for(uint8_t i=0;i<7;i++){result=result+increment;}return result;
}
uint16_t mutated_step(uint8_t count,uint16_t increment) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){result=result+increment;increment=increment+257u;}return result;
}
uint16_t byte_truncation(uint8_t count,uint16_t increment) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){result=(uint8_t)(result+increment);}return result;
}
uint16_t truncated_input(uint8_t count,uint16_t increment) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){result=result+(uint8_t)increment;}return result;
}
uint16_t seeded(uint8_t count,uint16_t increment,uint16_t seed) {
    uint16_t result=seed;for(uint8_t i=0;i<count;i++){result=result+increment;}return result;
}
uint16_t signed_step(uint8_t count,int16_t increment) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){result=result+increment;}return result;
}
int16_t signed_result(uint8_t count,int16_t increment) {
    int16_t result=0;for(uint8_t i=0;i<count;i++){result=result+increment;}return result;
}
uint16_t nonunit_counter(uint8_t count,uint16_t increment) {
    uint16_t result=0;for(uint16_t i=0;i<count;i=i+2u){result=result+increment;}return result;
}
uint16_t volatile_step(uint8_t count,uint16_t increment) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){
        result=result+peek(0x7000u);poke(0x7000u,peek(0x7000u)+increment);
    }return result;
}
uint16_t guarded_step(uint8_t count,uint16_t increment) {
    uint16_t result=0;for(uint8_t i=0;i<count;i++){
        /*@ assume(increment<256u); @*/result=result+increment;
    }return result;
}
"#;

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("invariant-sums-{}", std::process::id()));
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
            eprintln!("Retained invariant-sum artifacts: {}", self.0.display());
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
    cpu.allow_user_memory(0x7000, 1).unwrap();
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
    fn check(&mut self, function: &ir::Function, args: &[u16], expected: u16, after: u8) -> bool {
        let Some(stats) = self.stats.get(&function.name) else {
            return false;
        };
        let invariant = matches!(
            stats.selection_name.as_str(),
            "counted-invariant-sum" | "counted-invariant-sum-stack"
        );
        if invariant {
            self.cpu.memory[0x100..0x1fc].fill(0xa5);
        }
        self.cpu.memory[0x6000..0x6003].fill(0);
        self.cpu.memory[0x7000] = 5;
        self.cpu.trace_user_memory(function.name == "volatile_step");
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
        assert_eq!(
            self.cpu.memory[0x7000], after,
            "{} {} device state",
            self.name, function.name
        );
        if function.name == "volatile_step" {
            assert_eq!(
                self.cpu.memory_accesses(),
                volatile_trace(args),
                "{} volatile event order",
                self.name
            );
        }
        if invariant {
            let stack = stats.selection_name == "counted-invariant-sum-stack";
            assert_eq!(
                stats.code_bytes,
                if stack { 20 } else { 22 },
                "selected invariant loop size"
            );
            let entry = self.labels[&format!("_{}", function.name)];
            let (count, expected_cycles) =
                invariant_cycles(&function.name, args, entry, stats.code_bytes as u16, stack);
            assert_eq!(
                self.cpu.last_cycles(),
                expected_cycles,
                "{} {} exact selected timing {args:?}",
                self.name,
                function.name
            );
            assert_eq!(
                self.cpu.last_scratch_bytes(),
                if !stack && count != 0 { 1 } else { 0 }
            );
            assert!(
                self.cpu.memory[0x100..0x1fb].iter().all(|b| *b == 0xa5),
                "selected sum exceeded one hardware stack byte"
            );
            if !stack || count == 0 {
                assert_eq!(
                    self.cpu.memory[0x1fb], 0xa5,
                    "unexpected selected stack temporary"
                );
            }
        }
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
    after: u8,
}
fn volatile_result(args: &[u16]) -> (u16, u8) {
    let mut sum = 0u16;
    let mut byte = 5u8;
    for _ in 0..args[0] {
        sum = sum.wrapping_add(u16::from(byte));
        byte = byte.wrapping_add(args[1] as u8);
    }
    (sum, byte)
}
fn volatile_trace(args: &[u16]) -> Vec<MemoryAccess> {
    let mut byte = 5u8;
    let mut trace = Vec::new();
    for _ in 0..args[0] {
        trace.push(MemoryAccess::Read {
            address: 0x7000,
            value: byte,
        });
        trace.push(MemoryAccess::Read {
            address: 0x7000,
            value: byte,
        });
        byte = byte.wrapping_add(args[1] as u8);
        trace.push(MemoryAccess::Write {
            address: 0x7000,
            value: byte,
        });
    }
    trace
}
fn check_ir(program: &ir::Program, name: &str, args: &[u16], expected: u16, after: u8) {
    if name == "volatile_step" {
        let mut memory = Box::new([0u8; 65536]);
        memory[0x7000] = 5;
        let result =
            cfg::execute_program_with_memory(program, name, args, memory.as_mut()).unwrap();
        assert_eq!(result.return_value, expected, "IR {name}{args:?}");
        assert_eq!(memory[0x7000], after, "IR device state {args:?}");
    } else {
        assert_eq!(
            ir::evaluate_program(program, name, args).unwrap(),
            expected,
            "IR {name}{args:?}"
        );
    }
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
        let after = if name == "volatile_step" {
            volatile_result(args).1
        } else {
            5
        };
        check_ir(program, name, args, expected, after);
        result.push(Case {
            function: indexes[name],
            args: args.to_vec(),
            expected,
            after,
        });
    };
    // Complete increment domain at short counts, including zero trips and wrap.
    // All 256 counts are separately covered with word carry/sign boundaries.
    for increment in 0..=65535u16 {
        for count in [0u16, 1, 2, 3] {
            add(
                "accumulate",
                &[count, increment],
                count.wrapping_mul(increment),
            );
        }
    }
    let words = [
        0u16, 1, 2, 127, 128, 255, 256, 257, 511, 512, 0x5555, 0x7fff, 0x8000, 0xaaaa, 0xfeff,
        0xff00, 0xff01, 0xfffe, 0xffff,
    ];
    for count in 0..=255u16 {
        for increment in words {
            add(
                "accumulate",
                &[count, increment],
                count.wrapping_mul(increment),
            );
        }
        for increment in [0, 1, 127, 128, 254, 255] {
            add(
                "byte_step",
                &[count, increment, 0xa55a],
                count.wrapping_mul(increment),
            );
        }
        for (name, increment) in [
            ("constant_zero", 0u16),
            ("constant_255", 255),
            ("constant_256", 256),
            ("constant_257", 257),
            ("constant_65535", 65535),
        ] {
            add(name, &[count], count.wrapping_mul(increment));
        }
    }
    let counts = [0u16, 1, 2, 3, 7, 17, 127, 128, 254, 255];
    for increment in words {
        add("constant_count", &[increment], increment.wrapping_mul(7));
        add("guarded_step", &[0, increment], 0);
        for count in counts {
            let product = count.wrapping_mul(increment);
            add("reordered", &[0xa55a, increment, count], product);
            add("commuted", &[count, increment], product);
            add("invariant_local", &[count, increment], product);
            add("byte_truncation", &[count, increment], product & 255);
            add(
                "truncated_input",
                &[count, increment],
                count.wrapping_mul(increment & 255),
            );
            add(
                "seeded",
                &[count, increment, 0xfefd],
                product.wrapping_add(0xfefd),
            );
            add(
                "nonunit_counter",
                &[count, increment],
                count.div_ceil(2).wrapping_mul(increment),
            );
            let mut sum = 0u16;
            let mut step = increment;
            for _ in 0..count {
                sum = sum.wrapping_add(step);
                step = step.wrapping_add(257);
            }
            add("mutated_step", &[count, increment], sum);
            if increment < 256 {
                add("guarded_step", &[count, increment], product);
            }
        }
    }
    for increment in [
        -32768i16, -32767, -257, -256, -255, -129, -128, -1, 0, 1, 127, 128, 255, 256, 32767,
    ] {
        for count in counts {
            add(
                "signed_step",
                &[count, increment as u16],
                count.wrapping_mul(increment as u16),
            );
            let signed = i32::from(increment) * i32::from(count);
            if (-32768..=32767).contains(&signed) {
                add("signed_result", &[count, increment as u16], signed as u16);
            }
        }
    }
    for count in counts {
        for increment in [0, 1, 255, 256, 257, 65535] {
            add(
                "volatile_step",
                &[count, increment],
                volatile_result(&[count, increment]).0,
            );
        }
    }
    result
}
fn host_oracles(workspace: &Workspace, source: &str, program: &ir::Program, cases: &[Case]) {
    let mut driver=format!("#include <stdio.h>\n{source}\nint main(int argc,char **argv){{\nif(argc!=3)return 1;\nFILE *in=fopen(argv[1],\"rb\"),*out=fopen(argv[2],\"wb\");\nif(!in||!out)return 2;\nuint8_t record[7];\nwhile(fread(record,1,7,in)==7){{\nuint16_t a[3];\nfor(uint8_t i=0;i<3;i++)a[i]=(uint16_t)(record[1+2*i]|((uint16_t)record[2+2*i]<<8));\nuint16_t result=0;eightbit_memory[0x7000]=5;\nswitch(record[0]){{\n");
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
    driver+="default:return 3;}\nfputc(result&255,out);fputc(result>>8,out);fputc(eightbit_memory[0x7000],out);\n}\nif(ferror(in)||ferror(out))return 4;\nfclose(in);return fclose(out)!=0;\n}\n";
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
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let include = manifest.join("include");
    let runtime = manifest.join("runtime/memory.c");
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
                Path::new("-I"),
                &include,
                &file,
                &runtime,
                Path::new("-o"),
                &executable,
            ],
        );
        run(executable.to_str().unwrap(), &[&input, &output]);
        let bytes = fs::read(output).unwrap();
        assert_eq!(bytes.len(), cases.len() * 3);
        for (case, record) in cases.iter().zip(bytes.chunks_exact(3)) {
            assert_eq!(
                u16::from_le_bytes([record[0], record[1]]),
                case.expected,
                "{compiler} {}{:?}",
                program.functions[case.function].name,
                case.args
            );
            assert_eq!(record[2], case.after, "{compiler} device state");
        }
    }
}

/// Independent instruction accounting, including linked-page branch penalties.
/// Both references have LDA#0,TAX,LDYzp,BEQ before their loop and a final RTS.
fn hand_cycles(count: u16, entry: u16, loop_start: u16, done: u16, stack: bool) -> u64 {
    if count == 0 {
        return 16 + u64::from((entry + 7) & 0xff00 != done & 0xff00);
    }
    let per_iteration = if stack { 24 } else { 23 };
    let taken_page = u64::from(done & 0xff00 != loop_start & 0xff00);
    14 + per_iteration * u64::from(count) + u64::from(count - 1) * taken_page
}

// Derived from the source's operand widths and the two reference loop bodies.
// Immediate ADC/LDY cost two cycles; zero-page forms cost three. Placement is
// measured per linked candidate, so layout changes cannot hide branch penalties.
fn invariant_cycles(name: &str, args: &[u16], entry: u16, bytes: u16, stack: bool) -> (u16, u64) {
    let (count, operand_zp, bound_zp) = match name {
        "accumulate" | "commuted" | "invariant_local" | "signed_step" | "guarded_step" => {
            (args[0], 2u64, 1u64)
        }
        "reordered" => (args[2], 2, 1),
        "byte_step" => (args[0], 1, 1),
        "constant_zero" | "constant_255" | "constant_256" | "constant_257" | "constant_65535" => {
            (args[0], 0, 1)
        }
        "constant_count" => (7, 2, 0),
        _ => panic!("unexpected invariant recognition for {name}"),
    };
    let loop_start = entry + 7;
    let done = entry + bytes - 1;
    let cycles = if count == 0 {
        15 + bound_zp + u64::from(loop_start & 0xff00 != done & 0xff00)
    } else {
        let per_iteration = if stack { 22 } else { 21 };
        13 + bound_zp
            + (per_iteration + operand_zp) * u64::from(count)
            + u64::from(count - 1) * u64::from(done & 0xff00 != loop_start & 0xff00)
    };
    (count, cycles)
}

#[test]
fn invariant_sums_match_c_ir_all_native_candidates_and_handwritten_costs() {
    let workspace = Workspace::new();
    // Use the explorer's actual C unchanged and select only its sum function.
    let source = format!(
        "{}\n{ADDITIONAL}",
        include_str!("../examples/carry_kernels.c")
    );
    let mut original = parser::parse(&source).unwrap();
    original
        .functions
        .retain(|f| f.name != "add_below" && f.name != "subtract_at_least");
    let roots: Vec<_> = original.functions.iter().map(|f| f.name.clone()).collect();
    let cases = cases(&original);
    host_oracles(&workspace, &source, &original, &cases);
    let optimized = compile_with_options(
        &source,
        &CompileOptions {
            optimize: true,
            debug_contracts: false,
            roots: Some(roots.clone()),
        },
    )
    .unwrap();
    for case in &cases {
        check_ir(
            &optimized,
            &original.functions[case.function].name,
            &case.args,
            case.expected,
            case.after,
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
                roots: Some(roots.clone()),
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
        include_str!("fixtures/invariant_sums_handwritten_6502.s"),
    );
    let mut hand_seen = [Observed::default(), Observed::default()];
    let mut native_calls = 0usize;
    for case in &cases {
        let function = &original.functions[case.function];
        for variant in &mut variants {
            native_calls +=
                usize::from(variant.check(function, &case.args, case.expected, case.after));
        }
        if function.name == "accumulate" {
            for (index, name, stack, scratch, bytes) in
                [(0, "stack", true, 0, 20), (1, "zp", false, 1, 22)]
            {
                let entry = labels[&format!("_ref_{name}")];
                let loop_start = labels[&format!("_ref_{name}_loop")];
                let done = labels[&format!("_ref_{name}_done")];
                assert_eq!(labels[&format!("_ref_{name}_end")] - entry, bytes);
                hand.memory[0x100..0x1fc].fill(0xa5);
                let (value, _) = hand
                    .call_guarded(entry, &encode(function, &case.args), scratch)
                    .unwrap();
                assert_eq!(value, case.expected, "hand {name}{:?}", case.args);
                assert_eq!(
                    hand.last_cycles(),
                    hand_cycles(case.args[0], entry, loop_start, done, stack),
                    "hand {name} independent timing"
                );
                assert_eq!(
                    hand.last_scratch_bytes(),
                    if !stack && case.args[0] != 0 { 1 } else { 0 }
                );
                assert!(
                    hand.memory[0x100..0x1fb].iter().all(|b| *b == 0xa5),
                    "hand sum exceeded one hardware stack byte"
                );
                if !stack || case.args[0] == 0 {
                    assert_eq!(
                        hand.memory[0x1fb], 0xa5,
                        "unexpected hardware stack temporary"
                    );
                }
                hand_seen[index].record(&hand);
                native_calls += 1;
            }
        }
    }
    assert_ne!(
        (labels["_ref_stack"] + 7) & 0xff00,
        labels["_ref_stack_done"] & 0xff00,
        "hand zero-trip branch must cross a page"
    );
    assert_ne!(
        labels["_ref_stack_loop"] & 0xff00,
        labels["_ref_stack_done"] & 0xff00,
        "hand loop backedge must cross a page"
    );
    let guarded = original
        .functions
        .iter()
        .find(|f| f.name == "guarded_step")
        .unwrap();
    let debug = variants.iter_mut().find(|v| v.name == "debug").unwrap();
    for args in [[1, 256], [255, 65535]] {
        debug.cpu.memory[0x6000..0x6003].fill(0);
        debug
            .cpu
            .call_guarded(
                debug.labels["_guarded_step"],
                &encode(guarded, &args),
                debug.stats["guarded_step"].scratch_bytes,
            )
            .unwrap();
        assert_eq!(debug.cpu.memory[0x6002], 1, "lost debug contract");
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
    }
    for (index, name, bytes, scratch) in [(0, "stack", 20, 0), (1, "zp", 22, 1)] {
        let seen = &hand_seen[index];
        csv += &format!(
            "accumulate,hand-{name},{},{bytes},{},{},{scratch},{},,,\n",
            seen.calls, seen.min, seen.max, seen.scratch
        );
    }
    let best = variants.iter().find(|v| v.name == "best").unwrap();
    let fastest = variants.iter().find(|v| v.name == "fastest").unwrap();
    let generic = variants.iter().find(|v| v.name == "generic").unwrap();
    assert_eq!(best.stats["accumulate"].code_bytes, 20);
    assert_eq!(best.stats["accumulate"].scratch_bytes, 0);
    assert_eq!(
        best.stats["accumulate"].selection_name,
        "counted-invariant-sum-stack"
    );
    assert_eq!(
        fastest.stats["accumulate"].selected_candidate, best.stats["accumulate"].selected_candidate,
        "unknown loop timing retains documented size fallback"
    );
    assert!(best.stats["accumulate"].code_bytes < generic.stats["accumulate"].code_bytes);
    let zp = variants
        .iter()
        .find(|v| {
            v.name.starts_with("candidate-")
                && v.stats
                    .get("accumulate")
                    .is_some_and(|s| s.selection_name == "counted-invariant-sum")
        })
        .unwrap();
    assert_eq!(zp.stats["accumulate"].code_bytes, 22);
    assert_eq!(zp.stats["accumulate"].scratch_bytes, 1);
    assert!(
        zp.observed["accumulate"].max < best.observed["accumulate"].max,
        "one zero-page byte buys a measured speed alternative"
    );
    let report = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/invariant-sums-costs.csv");
    fs::write(&report, csv).unwrap();
    eprintln!("Invariant-sum comparison: {} source-defined cases, {native_calls} native executions (including2 intentional guard failures), {} compiler images plus2 independent handwritten references. Report: {}",cases.len(),variants.len(),report.display());
}
