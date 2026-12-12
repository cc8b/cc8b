//! Contracts remain C comments to ordinary compilers. Valid inputs are checked
//! against original/compiled IR, Clang/GNU C, and native6502. Invalid assumptions
//! are tested only through debug guards, never used as release-code oracles.
mod support;

use eightbit_c::{cfg, compile_with_options, ir, mos6502, parser, CompileOptions};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};

const HOOK: &str = r#"
.segment "CODE"
.export __eightbit_assert_fail
.proc __eightbit_assert_fail
    sta $6000
    stx $6001
    lda #1
    sta $6002
    rts
.endproc
"#;
// The production ABI never returns to a failed function. This test-only hook
// is reached by JMP, so its RTS exits directly to the synthetic outer caller.
// It does not resume payload code, and the CPU still verifies stack balance.
const HOOK_BYTES: usize = 12;
static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "contracts-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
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
            eprintln!("Retained contract artifacts: {}", self.0.display());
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
fn data(program: &ir::Program, readonly: bool) -> Vec<u8> {
    let mut result = Vec::new();
    for array in program.arrays.iter().filter(|a| a.read_only == readonly) {
        for value in &array.values {
            result.push(*value as u8);
            if array.element_type.bits() == 16 {
                result.push((value >> 8) as u8);
            }
        }
    }
    result
}
fn options(optimize: bool, debug_contracts: bool) -> CompileOptions {
    CompileOptions {
        optimize,
        roots: None,
        debug_contracts,
    }
}
struct Image {
    program: ir::Program,
    cpu: Cpu,
    labels: HashMap<String, u16>,
    stats: HashMap<String, mos6502::FunctionStats>,
    initial: Vec<u8>,
    imports_assert: bool,
    assembly: String,
}
impl Image {
    fn new(workspace: &Workspace, source: &str, mode: &str, optimize: bool, debug: bool) -> Self {
        let program = compile_with_options(source, &options(optimize, debug)).unwrap();
        let output = mos6502::emit_program_with_selection(
            &program,
            optimize,
            if optimize {
                mos6502::SelectionPolicy::Best
            } else {
                mos6502::SelectionPolicy::Generic
            },
        )
        .unwrap();
        let imports_assert = output.assembly.contains(".import __eightbit_assert_fail");
        let asm = workspace.file(&format!("{mode}.s"));
        let object = workspace.file(&format!("{mode}.o"));
        let hook = workspace.file(&format!("{mode}-hook.s"));
        let hook_object = workspace.file(&format!("{mode}-hook.o"));
        let binary = workspace.file(&format!("{mode}.bin"));
        let variables = workspace.file(&format!("{mode}-data.bin"));
        let labels = workspace.file(&format!("{mode}.lbl"));
        let config = workspace.file(&format!("{mode}.cfg"));
        fs::write(&asm, &output.assembly).unwrap();
        fs::write(&config,format!("MEMORY {{ RAM: start=$8000, size=$7FFE, file=%O; VARS: start=$4000, size=$1000, file=\"{}\"; }}\nSEGMENTS {{ CODE: load=RAM,type=ro; RODATA: load=RAM,type=ro,optional=yes; DATA: load=VARS,type=rw,optional=yes; }}\n",variables.display())).unwrap();
        run("ca65", &[&asm, Path::new("-o"), &object]);
        let mut args = vec![
            Path::new("-C"),
            &config,
            Path::new("-o"),
            &binary,
            Path::new("-Ln"),
            &labels,
            &object,
        ];
        if imports_assert {
            fs::write(&hook, HOOK).unwrap();
            run("ca65", &[&hook, Path::new("-o"), &hook_object]);
            args.push(&hook_object);
        }
        run("ld65", &args);
        let bytes = fs::read(binary).unwrap();
        let initial = fs::read(variables).unwrap_or_default();
        assert_eq!(initial, data(&program, false));
        let code_bytes = output
            .functions
            .iter()
            .map(|s| s.code_bytes as usize)
            .sum::<usize>();
        assert_eq!(
            bytes.len(),
            code_bytes + data(&program, true).len() + if imports_assert { HOOK_BYTES } else { 0 }
        );
        let labels = fs::read_to_string(labels)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let c: Vec<_> = line.split_whitespace().collect();
                (c.len() == 3 && c[0] == "al").then(|| {
                    (
                        c[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(c[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let mut cpu = Cpu::new(&bytes, 0x8000);
        if !initial.is_empty() {
            cpu.allow_user_memory(0x4000, initial.len()).unwrap();
        }
        cpu.allow_user_memory(0x6000, 3).unwrap();
        cpu.trace_user_memory(true);
        Self {
            program,
            cpu,
            labels,
            initial,
            imports_assert,
            assembly: output.assembly,
            stats: output
                .functions
                .into_iter()
                .map(|s| (s.name.clone(), s))
                .collect(),
        }
    }
    fn call(&mut self, name: &str, args: &[u16]) -> (u16, Option<u16>) {
        self.cpu.memory[0x4000..0x4000 + self.initial.len()].copy_from_slice(&self.initial);
        self.cpu.memory[0x6000..0x6003].fill(0);
        let function = self
            .program
            .functions
            .iter()
            .find(|f| f.name == name)
            .unwrap();
        let mut encoded = Vec::new();
        for (value, param) in args.iter().zip(&function.params) {
            encoded.push(*value as u8);
            if param.ty.bits() == 16 {
                encoded.push((value >> 8) as u8);
            }
        }
        let result = self
            .cpu
            .call_guarded(
                self.labels[&format!("_{name}")],
                &encoded,
                self.stats[name].scratch_bytes,
            )
            .unwrap_or_else(|error| panic!("{name}{args:?}: {error}"));
        let site = (self.cpu.memory[0x6002] != 0)
            .then(|| u16::from_le_bytes([self.cpu.memory[0x6000], self.cpu.memory[0x6001]]));
        (result.0 & function.return_type.mask(), site)
    }
    fn snapshot(&self) -> &[u8] {
        &self.cpu.memory[0x4000..0x4000 + self.initial.len()]
    }
    fn body(&self, name: &str) -> &str {
        self.assembly
            .split_once(&format!(".proc _{name}\n"))
            .unwrap()
            .1
            .split_once(".endproc")
            .unwrap()
            .0
    }
}

const FUNCTIONS: &str = r#"
uint16_t bounded_word(uint16_t index,uint16_t value) {
    /*@ assume(index<128u); @*/
    output[0]=value; return word_table[index]^output[0];
}
uint16_t mask_bound(uint16_t index,uint16_t value) {
    /*@ assume((index&0xff00u)==0u); @*/
    output[0]=value; return byte_table[index]+output[0];
}
uint16_t signed_bounds(int16_t index,uint16_t value) {
    /*@ assume(index>=0 && index<128); @*/
    output[0]=value;return word_table[index]^value;
}
uint16_t conjunction(uint16_t index,uint16_t value) {
    /*@ assume(index<128u && value<=255u); @*/
    output[0]=value;return word_table[index]^value;
}
uint16_t masked_constant(uint16_t value) {
    /*@ assume((value&0xff00u)==0x1200u); @*/
    output[0]=value;return value;
}
uint16_t assigned(uint16_t index) {
    /*@ assume(index<128u); @*/
    index=index+128u;return word_table[index];
}
uint16_t assigned_byte(uint16_t index) {
    /*@ assume(index<256u); @*/
    index=index+256u;return byte_table[index];
}
uint16_t branch_scope(uint16_t index,uint8_t flag) {
    if(flag) {
        /*@ assume(index<128u); @*/
        output[0]=1;return word_table[index];
    }
    return word_table[index];
}
uint16_t loop_scope(uint16_t index,uint8_t count) {
    while(count) {
        /*@ assume(index<128u); @*/
        output[0]=output[0]+1;index=index+128u;count--;
    }
    return index;
}
uint16_t before_after(uint16_t index,uint16_t value) {
    uint16_t before=mutable_words[index];
    /*@ assume(index<128u); @*/
    mutable_words[index]=value;return before^mutable_words[index];
}
uint16_t two_guards(uint16_t index,uint16_t value) {
    /*@ assume(index<128u); @*/
    /*@ assume(value<256u); @*/
    output[0]=value;return word_table[index]+value;
}
uint16_t signed_unsigned_equal(int16_t value) {
    /*@ assume(value==65535u); @*/
    output[0]=1;return (uint16_t)value;
}
uint16_t signed_signed_equal(int16_t value) {
    /*@ assume(value==-1); @*/
    output[0]=1;return (uint16_t)value;
}
"#;
fn source() -> String {
    let bytes = (0..600u16)
        .map(|i| format!("{}", ((i * 73 + 19) ^ ((i >> 8) * 0x5b)) & 255))
        .collect::<Vec<_>>()
        .join(",");
    let words = (0..300u16)
        .map(|i| format!("{}u", i.wrapping_mul(257).wrapping_add(0x8001)))
        .collect::<Vec<_>>()
        .join(",");
    format!("#include <stdint.h>\nstatic const uint8_t byte_table[600]={{{bytes}}};\nstatic const uint16_t word_table[300]={{{words}}};\nuint16_t output[1]={{0}};\nuint16_t mutable_words[300]={{{words}}};\n{FUNCTIONS}")
}

#[test]
fn explicit_assertions_guard_release_and_debug_code_before_refinement() {
    let workspace = Workspace::new();
    let source = r#"
        #include <stdint.h>
        uint8_t output[1] = {0};
        uint16_t triple(uint16_t x) {
            /*@ assert(x < 16u); @*/
            /*@ prove(x < 16u); @*/
            output[0] = 1;
            return x * 3u;
        }
        uint8_t always_fail(void) {
            /*@ assert(0); @*/
            output[0] = 2;
            return 0;
        }
    "#;
    let known = r#"
        #include <stdint.h>
        uint8_t identity(uint8_t x) {
            /*@ assert(x < 256u); @*/
            return x;
        }
    "#;
    for optimize in [false, true] {
        for debug in [false, true] {
            let mut image = Image::new(&workspace, source, "assert", optimize, debug);
            assert!(image.imports_assert);
            for x in 0..16 {
                assert_eq!(image.call("triple", &[x]), (x * 3, None));
                assert_eq!(image.snapshot(), [1]);
            }
            for x in [16, 255, 256, 32768, 65535] {
                assert_eq!(image.call("triple", &[x]).1, Some(1));
                assert_eq!(image.snapshot(), [0]);
            }
            assert_eq!(image.call("always_fail", &[]).1, Some(3));
            assert_eq!(image.snapshot(), [0]);

            let mut proved = Image::new(&workspace, known, "known", optimize, debug);
            assert!(!proved.imports_assert);
            assert_eq!(proved.call("identity", &[255]), (255, None));
        }
    }
}

#[test]
fn debug_guard_stops_before_payload_and_release_omits_the_import() {
    let workspace = Workspace::new();
    let source = source();
    let original = parser::parse(&source).unwrap();
    for optimize in [false, true] {
        let mut release = Image::new(
            &workspace,
            &source,
            &format!("release-{optimize}"),
            optimize,
            false,
        );
        let mut debug = Image::new(
            &workspace,
            &source,
            &format!("debug-{optimize}"),
            optimize,
            true,
        );
        assert!(!release.imports_assert);
        assert!(debug.imports_assert);
        if optimize {
            assert!(
                release
                    .body("bounded_word")
                    .contains("lda a:__eightbit_array_1+$0000,y"),
                "annotation must enable bounded array addressing"
            );
            assert!(
                release.body("before_after").contains("lda ($"),
                "pre-annotation array read must keep full-width addressing"
            );
            assert!(
                release
                    .body("before_after")
                    .contains("sta a:__eightbit_array_3+$0000,y"),
                "post-annotation store should use the refined index"
            );
        }
        for index in [0u16, 1, 127] {
            let args = [index, 0xabcd];
            let expected = cfg::execute_program(&original, "bounded_word", &args)
                .unwrap()
                .return_value;
            assert_eq!(release.call("bounded_word", &args), (expected, None));
            assert_eq!(debug.call("bounded_word", &args), (expected, None));
        }
        for index in [128u16, 255, 256, 32768, 65535] {
            assert!(cfg::execute_program(&original, "bounded_word", &[index, 0xabcd]).is_err());
            assert!(
                cfg::execute_program(&debug.program, "bounded_word", &[index, 0xabcd]).is_err()
            );
            let (_, site) = debug.call("bounded_word", &[index, 0xabcd]);
            assert!(site.is_some());
            assert_eq!(debug.snapshot(), debug.initial);
        }
    }
    eprintln!("Basic debug guards: 22 native executions");
}

struct Case {
    name: &'static str,
    args: Vec<u16>,
    expected: u16,
}
fn word(index: u16) -> u16 {
    index.wrapping_mul(257).wrapping_add(0x8001)
}
fn byte(index: u16) -> u16 {
    ((index * 73 + 19) ^ ((index >> 8) * 0x5b)) & 255
}
fn valid_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    let mut add = |name, args: &[u16], expected| {
        cases.push(Case {
            name,
            args: args.to_vec(),
            expected,
        })
    };
    for index in 0..128u16 {
        for value in [0u16, 1, 255, 256, 32768, 65535, 0xa55a] {
            for name in ["bounded_word", "signed_bounds", "before_after"] {
                add(name, &[index, value], word(index) ^ value);
            }
            if value < 256 {
                add("conjunction", &[index, value], word(index) ^ value);
                add(
                    "two_guards",
                    &[index, value],
                    word(index).wrapping_add(value),
                );
            }
        }
        add("assigned", &[index], word(index + 128));
        add("loop_scope", &[index, 1], index + 128);
        add("branch_scope", &[index, 1], word(index));
    }
    for index in 0..256u16 {
        for value in [0u16, 1, 255, 256, 65535] {
            add(
                "mask_bound",
                &[index, value],
                byte(index).wrapping_add(value),
            );
        }
        add("assigned_byte", &[index], byte(index + 256));
        add("masked_constant", &[0x1200 | index], 0x1200 | index);
    }
    for index in 0..300u16 {
        add("branch_scope", &[index, 0], word(index));
    }
    for index in [0u16, 127, 128, 255, 256, 299, 32768, 65535] {
        add("loop_scope", &[index, 0], index);
    }
    add("signed_unsigned_equal", &[65535], 65535);
    add("signed_signed_equal", &[65535], 65535);
    cases
}

fn host_oracle(
    workspace: &Workspace,
    source: &str,
    original: &ir::Program,
    cases: &[Case],
) -> Vec<u8> {
    let mut driver = format!("#include <stdio.h>\n{source}\nstatic void reset_arrays(void){{\n");
    for array in original.arrays.iter().filter(|a| !a.read_only) {
        driver += &format!(
            "for(uint16_t i=0;i<{};++i){}[i]=0;\n",
            array.values.len(),
            array.name
        );
        for (i, value) in array.values.iter().enumerate().filter(|(_, v)| **v != 0) {
            driver += &format!("{}[{i}]={value}u;\n", array.name);
        }
    }
    driver+="}\nint main(int argc,char **argv){if(argc!=3)return 1;FILE *in=fopen(argv[1],\"rb\"),*out=fopen(argv[2],\"wb\");if(!in||!out)return 2;uint8_t record[5];while(fread(record,1,5,in)==5){uint16_t a=(uint16_t)(record[1]|((uint16_t)record[2]<<8)),b=(uint16_t)(record[3]|((uint16_t)record[4]<<8)),result=0;reset_arrays();switch(record[0]){\n";
    for (index, function) in original.functions.iter().enumerate() {
        let args = function
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                format!(
                    "({}){}",
                    match p.ty {
                        ir::Type::U8 => "uint8_t",
                        ir::Type::U16 => "uint16_t",
                        ir::Type::I16 => "int16_t",
                        _ => unreachable!(),
                    },
                    if i == 0 { "a" } else { "b" }
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        driver += &format!(
            "case {index}:result=(uint16_t){}({args});break;\n",
            function.name
        );
    }
    driver += "default:return 3;}fputc(result&255,out);fputc(result>>8,out);\n";
    for array in original.arrays.iter().filter(|a| !a.read_only) {
        driver += &format!(
            "for(uint16_t i=0;i<{};++i){{uint16_t value=(uint16_t){}[i];fputc(value&255,out);",
            array.values.len(),
            array.name
        );
        if array.element_type.bits() == 16 {
            driver += "fputc(value>>8,out);";
        }
        driver += "}\n";
    }
    driver += "}if(ferror(in)||ferror(out))return 4;fclose(in);return fclose(out)!=0;}\n";
    let source_file = workspace.file("host.c");
    let input = workspace.file("host-input.bin");
    let checked_source = parser::checked_c(source).unwrap();
    let checked_driver = driver.replacen(source, &checked_source, 1);
    let mut records = Vec::new();
    for case in cases {
        records.push(
            original
                .functions
                .iter()
                .position(|f| f.name == case.name)
                .unwrap() as u8,
        );
        records.extend(case.args[0].to_le_bytes());
        records.extend(case.args.get(1).copied().unwrap_or(0).to_le_bytes());
    }
    fs::write(&input, records).unwrap();
    let mut oracle = None;
    for compiler in support::host_compilers() {
        for (flavor, driver) in [("ordinary", &driver), ("checked", &checked_driver)] {
            fs::write(&source_file, driver).unwrap();
            let executable = workspace.file(&format!("{compiler}-{flavor}"));
            let output = workspace.file(&format!("{compiler}-{flavor}-output.bin"));
            run(
                compiler,
                &[
                    Path::new("-std=c99"),
                    Path::new("-O2"),
                    Path::new("-Wall"),
                    Path::new("-Wextra"),
                    Path::new("-Werror"),
                    &source_file,
                    Path::new("-o"),
                    &executable,
                ],
            );
            run(executable.to_str().unwrap(), &[&input, &output]);
            let bytes = fs::read(output).unwrap();
            if let Some(expected) = &oracle {
                assert_eq!(&bytes, expected, "Clang/GNU C valid-domain snapshots");
            } else {
                oracle = Some(bytes);
            }
        }
    }
    oracle.unwrap()
}

#[test]
fn valid_contract_domains_match_host_c_and_preserve_assignment_branch_loop_scope() {
    let workspace = Workspace::new();
    let source = source();
    let original = parser::parse(&source).unwrap();
    let cases = valid_cases();
    // Ordinary C ignores these comments. Only inputs satisfying every executed
    // assumption are sent to the host; it is not a debug-guard oracle.
    let host = host_oracle(&workspace, &source, &original, &cases);
    let data_size = data(&original, false).len();
    assert_eq!(host.len(), cases.len() * (2 + data_size));
    let mut images = Vec::new();
    for optimize in [false, true] {
        for debug in [false, true] {
            images.push(Image::new(
                &workspace,
                &source,
                &format!("{optimize}-{debug}"),
                optimize,
                debug,
            ));
        }
    }
    for (case, record) in cases.iter().zip(host.chunks_exact(2 + data_size)) {
        assert_eq!(
            u16::from_le_bytes([record[0], record[1]]),
            case.expected,
            "host {}{:?}",
            case.name,
            case.args
        );
        assert_eq!(
            cfg::execute_program(&original, case.name, &case.args)
                .unwrap()
                .return_value,
            case.expected
        );
        for image in &mut images {
            assert_eq!(
                cfg::execute_program(&image.program, case.name, &case.args)
                    .unwrap()
                    .return_value,
                case.expected,
                "transformed {}{:?}",
                case.name,
                case.args
            );
            assert_eq!(
                image.call(case.name, &case.args),
                (case.expected, None),
                "native {}{:?}",
                case.name,
                case.args
            );
            assert_eq!(
                image.snapshot(),
                &record[2..],
                "full DATA {}{:?}",
                case.name,
                case.args
            );
        }
    }
    eprintln!("Valid contract domains: {} source-defined cases, {} native executions, {data_size} DATA bytes checked per call; Clang/GNU C agree",cases.len(),cases.len()*images.len());
}

#[test]
fn failed_debug_guards_preserve_precondition_order_and_stop_each_iteration() {
    let workspace = Workspace::new();
    let source = source();
    let original = parser::parse(&source).unwrap();
    let mut calls = 0usize;
    for optimize in [false, true] {
        let mut image = Image::new(
            &workspace,
            &source,
            &format!("failed-{optimize}"),
            optimize,
            true,
        );
        let failures = [
            ("bounded_word", vec![128, 7]),
            ("bounded_word", vec![65535, 7]),
            ("mask_bound", vec![256, 7]),
            ("mask_bound", vec![0x1200, 7]),
            ("signed_bounds", vec![65535, 7]),
            ("signed_bounds", vec![0x8000, 7]),
            ("signed_bounds", vec![128, 7]),
            ("conjunction", vec![0, 256]),
            ("conjunction", vec![128, 0]),
            ("masked_constant", vec![0x1100]),
            ("masked_constant", vec![0x1300]),
            ("assigned", vec![128]),
            ("assigned_byte", vec![256]),
            ("branch_scope", vec![128, 1]),
            ("before_after", vec![200, 7]),
            ("signed_unsigned_equal", vec![0]),
            ("signed_signed_equal", vec![0]),
        ];
        for (name, args) in failures {
            assert!(cfg::execute_program(&original, name, &args).is_err());
            assert!(cfg::execute_program(&image.program, name, &args).is_err());
            let (_, site) = image.call(name, &args);
            assert!(site.is_some(), "missing failure {name}{args:?}");
            assert_eq!(
                image.snapshot(),
                image.initial,
                "guard must precede payload writes {name}{args:?}"
            );
            if name == "before_after" {
                // The read precedes the annotation and must still use the full
                // index200 (byte offset400), not the later0..127 refinement.
                let mut reads = image
                    .cpu
                    .memory_accesses()
                    .iter()
                    .filter_map(|access| match access {
                        MemoryAccess::Read { address, .. }
                            if (0x4000..0x4000 + image.initial.len())
                                .contains(&usize::from(*address)) =>
                        {
                            Some(*address)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                reads.sort_unstable();
                assert_eq!(reads, vec![0x4002 + 400, 0x4003 + 400]);
            }
            calls += 1;
        }
        for start in [0u16, 1, 127] {
            let args = [start, 2];
            assert!(cfg::execute_program(&original, "loop_scope", &args).is_err());
            let (_, site) = image.call("loop_scope", &args);
            assert!(site.is_some());
            let mut expected = image.initial.clone();
            expected[0] = 1;
            assert_eq!(image.snapshot(), expected);
            calls += 1;
        }
        let first = image.call("two_guards", &[128, 0]).1.unwrap();
        assert_eq!(image.snapshot(), image.initial);
        let second = image.call("two_guards", &[0, 256]).1.unwrap();
        assert_eq!(image.snapshot(), image.initial);
        assert_ne!(first, second, "distinct annotation sites");
        calls += 2;
    }
    assert_eq!(calls, 44);
    eprintln!("Invalid debug domains: {calls} native failure-hook executions; release UB inputs intentionally not run");
}

#[test]
fn proofs_resolve_after_inlining_and_false_or_unproved_contracts_diagnose() {
    let workspace = Workspace::new();
    let mut calls = 0usize;
    for kind in ["assume", "prove"] {
        let good=format!("#include <stdint.h>\nuint16_t helper(uint16_t index){{/*@ {kind}(index<128u); @*/return index+1u;}}\nint main(void){{return helper(127);}}");
        let bad = good.replace("helper(127)", "helper(128)");
        for optimize in [false, true] {
            for debug in [false, true] {
                let mut image = Image::new(
                    &workspace,
                    &good,
                    &format!("proof-{kind}-{optimize}-{debug}"),
                    optimize,
                    debug,
                );
                assert!(
                    !image.imports_assert,
                    "constant true call must need no runtime hook"
                );
                assert_eq!(image.call("main", &[]), (128, None));
                calls += 1;
                assert!(
                    compile_with_options(&bad, &options(optimize, debug)).is_err(),
                    "constant false {kind} at live call"
                );
            }
        }
    }
    let unknown = "#include <stdint.h>\nuint16_t f(uint16_t x){/*@ prove(x<128u); @*/return x;}";
    for optimize in [false, true] {
        for debug in [false, true] {
            let error = compile_with_options(unknown, &options(optimize, debug)).unwrap_err();
            assert!(error.render(unknown).starts_with("2:"));
        }
    }
    let good = "#include <stdint.h>\nuint8_t f(uint8_t x){/*@ prove(x<=255u); @*/return x;}";
    for optimize in [false, true] {
        let mut image = Image::new(
            &workspace,
            good,
            &format!("byte-proof-{optimize}"),
            optimize,
            true,
        );
        assert!(!image.imports_assert);
        for value in [0u16, 1, 127, 128, 255] {
            assert_eq!(image.call("f", &[value]), (value, None));
            calls += 1;
        }
    }
    assert_eq!(calls, 18);
    eprintln!("Proved/inlined contracts: {calls} native executions without runtime checks");
}

#[test]
fn contract_predicates_reject_side_effects_calls_and_memory_reads() {
    for body in [
        "/*@ assume(missing<8u); @*/return x;",
        "/*@ assume(helper(x)<8u); @*/return x;",
        "/*@ assume(values[x]<8u); @*/return x;",
        "/*@ assume(x++<8u); @*/return x;",
        "/*@ assume((x=1)<8u); @*/return x;",
    ] {
        let source=format!("#include <stdint.h>\nuint16_t values[16];uint16_t helper(uint16_t x){{return x;}}uint16_t f(uint16_t x){{{body}}}");
        assert!(
            compile_with_options(&source, &options(true, true)).is_err(),
            "{body}"
        );
    }
}

#[test]
fn checked_host_c_preserves_c16_signed_comparisons_and_reports_native_sites() {
    let source = r#"
#include <stdint.h>
uint8_t payload[1];
uint16_t unsigned_predicate(int16_t value) {
    /*@ assume(value==65535u); @*/
    payload[0]=1;return (uint16_t)value;
}
uint16_t signed_predicate(int16_t value) {
    /*@ assume(value==-1); @*/
    payload[0]=1;return (uint16_t)value;
}
"#;
    let workspace = Workspace::new();
    let mut native = Image::new(&workspace, source, "signed-checks", true, true);
    let mut observations = Vec::new();
    for (selector, name) in [(0, "unsigned_predicate"), (1, "signed_predicate")] {
        for value in [65535u16, 0, 32768] {
            let result = native.call(name, &[value]);
            if value == 65535 {
                assert_eq!(result, (65535, None));
                assert_eq!(native.snapshot(), &[1]);
            } else {
                assert!(result.1.is_some());
                assert_eq!(native.snapshot(), &[0]);
            }
            observations.push((selector, value, result.1));
        }
    }
    let mut checked = parser::checked_c(source).unwrap();
    checked += r#"
int main(int argc,char **argv) {
    if(argc!=3) {return 2;}
    uint16_t value=(uint16_t)strtoul(argv[2],0,0);
    uint16_t result=argv[1][0]=='0'?unsigned_predicate((int16_t)value):signed_predicate((int16_t)value);
    printf("%u %u\n",(unsigned int)result,(unsigned int)payload[0]);
    return 0;
}
"#;
    let file = workspace.file("checked.c");
    fs::write(&file, checked).unwrap();
    for compiler in support::host_compilers() {
        let executable = workspace.file(compiler);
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
        for &(selector, value, site) in &observations {
            let result = Command::new(&executable)
                .args([selector.to_string(), value.to_string()])
                .output()
                .unwrap();
            if let Some(site) = site {
                assert!(
                    !result.status.success(),
                    "checked host must fail before payload for {selector}/{value}"
                );
                assert!(result.stdout.is_empty());
                assert!(String::from_utf8_lossy(&result.stderr)
                    .contains(&format!("contract assertion {site} failed")));
            } else {
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
                assert_eq!(String::from_utf8(result.stdout).unwrap(), "65535 1\n");
            }
        }
    }
    eprintln!("Checked host C: 6 native executions and12 Clang/GNU checked-runtime cases, including target signed/unsigned promotions");
}
