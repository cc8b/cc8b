//! Execute compiled control flow, inlined calls, and specialized output against
//! the original parsed CFG. Host C is an additional oracle on deliberately
//! chosen domains whose 16-bit-target and host integer semantics agree.
mod support;

use eightbit_c::{cfg, compile, compile_with_options, ir, mos6502, parser, CompileOptions};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::Cpu;

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);
struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "control-flow-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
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
            eprintln!("Retained CFG test artifacts: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn run(tool: &str, arguments: &[&Path]) -> Vec<u8> {
    let output = Command::new(tool)
        .args(arguments)
        .output()
        .unwrap_or_else(|error| panic!("cannot run {tool}: {error}"));
    assert!(
        output.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}
fn host_output(source: &str, driver: &str) -> Vec<u8> {
    // Kernel data uses stdint types. Host drivers deliberately retain int main,
    // native loop counters, and printf's required int/unsigned int vararg casts.
    // In particular, host uint16_t usually promotes to int, not unsigned int.
    let workspace = Workspace::new();
    let c = workspace.file("host.c");
    let binary = workspace.file("host");
    fs::write(&c, format!(
        "#include <stdint.h>\n#include <stdio.h>\n#include <limits.h>\n\
         typedef char host_widths_must_match[(UINT16_MAX == 65535 && INT16_MIN == (-32767-1) && CHAR_BIT == 8) ? 1 : -1];\n\
         {source}\n\
         static void write_word(uint16_t n) {{ putchar(n & 255); putchar(n >> 8); }}\n\
         {driver}\n"
    )).unwrap();
    run(
        "cc",
        &[
            Path::new("-std=c99"),
            Path::new("-O2"),
            &c,
            Path::new("-o"),
            &binary,
        ],
    );
    run(binary.to_str().unwrap(), &[])
}

struct Executable {
    original: ir::Program,
    program: ir::Program,
    cpu: Cpu,
    labels: HashMap<String, u16>,
    stats: HashMap<String, mos6502::FunctionStats>,
    assembly: String,
    _workspace: Workspace,
}
impl Executable {
    fn new(source: &str, optimize: bool) -> Self {
        Self::with_roots(source, optimize, None)
    }
    fn with_roots(source: &str, optimize: bool, roots: Option<Vec<&str>>) -> Self {
        let original = parser::parse(source).unwrap_or_else(|error| panic!("{error}\n{source}"));
        let program = compile_with_options(
            source,
            &CompileOptions {
                debug_contracts: false,
                optimize,
                roots: roots.map(|roots| roots.into_iter().map(str::to_owned).collect()),
            },
        )
        .unwrap_or_else(|error| panic!("{error}\n{source}"));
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
        let workspace = Workspace::new();
        fs::write(workspace.file("source.c"), source).unwrap();
        let assembly = workspace.file("program.s");
        let object = workspace.file("program.o");
        let binary = workspace.file("program.bin");
        let labels = workspace.file("program.lbl");
        let config = workspace.file("link.cfg");
        fs::write(&assembly, &output.assembly).unwrap();
        fs::write(&config, "MEMORY { RAM: start=$8000, size=$7FFE, file=%O; }\nSEGMENTS { CODE: load=RAM, type=ro; }\n").unwrap();
        run("ca65", &[&assembly, Path::new("-o"), &object]);
        let needs_output = output.assembly.contains(".import __eightbit_putchar");
        let stub = workspace.file("putchar.s");
        let stub_object = workspace.file("putchar.o");
        if needs_output {
            fs::write(&stub, ".setcpu \"6502\"\n.segment \"CODE\"\n.export __eightbit_putchar\n__eightbit_putchar: rts\n").unwrap();
            run("ca65", &[&stub, Path::new("-o"), &stub_object]);
        }
        let mut arguments: Vec<&Path> = vec![
            Path::new("-C"),
            &config,
            Path::new("-o"),
            &binary,
            Path::new("-Ln"),
            &labels,
            &object,
        ];
        if needs_output {
            arguments.push(&stub_object);
        }
        run("ld65", &arguments);
        let bytes = fs::read(binary).unwrap();
        assert_eq!(
            bytes.len() as u32,
            output
                .functions
                .iter()
                .map(|stats| stats.code_bytes)
                .sum::<u32>()
                + u32::from(needs_output),
            "final byte metadata excludes only the test platform's one-byte RTS stub"
        );
        let labels: HashMap<_, _> = fs::read_to_string(labels)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let parts = line.split_whitespace().collect::<Vec<_>>();
                if parts.len() != 3 || parts[0] != "al" {
                    return None;
                }
                Some((
                    parts[2].trim_start_matches('.').to_owned(),
                    u16::from_str_radix(parts[1], 16).unwrap(),
                ))
            })
            .collect();
        let mut cpu = Cpu::new(&bytes, 0x8000);
        if needs_output {
            cpu.set_putchar_hook(labels["__eightbit_putchar"]);
        }
        Self {
            original,
            program,
            cpu,
            labels,
            stats: output
                .functions
                .into_iter()
                .map(|s| (s.name.clone(), s))
                .collect(),
            assembly: output.assembly,
            _workspace: workspace,
        }
    }
    fn check(&mut self, name: &str, arguments: &[u16]) -> (u16, Vec<u8>) {
        let original = cfg::execute_program(&self.original, name, arguments)
            .unwrap_or_else(|error| panic!("original {name}{arguments:?}: {error}"));
        let transformed = cfg::execute_program(&self.program, name, arguments)
            .unwrap_or_else(|error| panic!("transformed {name}{arguments:?}: {error}"));
        assert_eq!(
            transformed.return_value, original.return_value,
            "IR transformation {name}{arguments:?}"
        );
        assert_eq!(
            transformed.output, original.output,
            "IR output transformation {name}{arguments:?}"
        );
        let function = self
            .original
            .functions
            .iter()
            .find(|f| f.name == name)
            .unwrap();
        assert_eq!(arguments.len(), function.params.len());
        let mut encoded = Vec::new();
        for (value, parameter) in arguments.iter().zip(&function.params) {
            encoded.push(*value as u8);
            if parameter.ty.bits() == 16 {
                encoded.push((value >> 8) as u8);
            }
        }
        let (registers, _) = self
            .cpu
            .call_guarded(
                self.labels[&format!("_{name}")],
                &encoded,
                self.stats[name].scratch_bytes,
            )
            .unwrap_or_else(|error| panic!("native {name}{arguments:?}: {error}"));
        let actual = registers & function.return_type.mask();
        assert_eq!(
            actual, original.return_value,
            "native return {name}{arguments:?}"
        );
        assert_eq!(
            self.cpu.captured_output(),
            original.output,
            "native output {name}{arguments:?}"
        );
        (actual, self.cpu.captured_output().to_vec())
    }
}

const BRANCH_SOURCE: &str = r#"
#include <stdint.h>
#include <stdio.h>
uint8_t compare(uint8_t a, uint8_t b) {
    uint8_t r=0;
    if (a==b) r=r|1;
    if (a!=b) r=r|2;
    if (a<b) r=r|4;
    if (a<=b) r=r|8;
    if (a>b) r=r|16;
    if (a>=b) r=r|32;
    return r;
}
uint8_t choose(uint8_t a, uint8_t b) {
    if (a>b) {
        if (a>127) return a-b;
        return a+b;
    } else {
        if (b==0) return 0;
        return b-a;
    }
}
"#;

#[test]
fn every_byte_pair_matches_original_cfg_machine_code_and_host_c() {
    let oracle = host_output(BRANCH_SOURCE,
        "int main(void) { for(unsigned a=0;a<256;++a) for(unsigned b=0;b<256;++b) { putchar(compare(a,b)); putchar(choose(a,b)); } return ferror(stdout); }");
    assert_eq!(oracle.len(), 65536 * 2);
    for optimize in [false, true] {
        let mut executable = Executable::new(BRANCH_SOURCE, optimize);
        for a in 0..256u16 {
            for b in 0..256u16 {
                let offset = (usize::from(a) * 256 + usize::from(b)) * 2;
                for (index, name) in ["compare", "choose"].iter().enumerate() {
                    assert_eq!(
                        executable.check(name, &[a, b]).0,
                        u16::from(oracle[offset + index])
                    );
                }
            }
        }
    }
}

const EDGES: [u16; 16] = [
    0, 1, 2, 7, 15, 127, 128, 255, 256, 257, 32767, 32768, 32769, 65280, 65534, 65535,
];
#[test]
fn signed_unsigned_and_mixed_comparisons_obey_target_promotions() {
    let template = |ty: &str, name: &str| {
        format!("uint8_t {name}({ty} a,{ty} b) {{ uint8_t r=0; if(a==b)r=r|1; if(a!=b)r=r|2; if(a<b)r=r|4; if(a<=b)r=r|8; if(a>b)r=r|16; if(a>=b)r=r|32; return r; }}\n")
    };
    let source = String::from("#include <stdint.h>\n#include <stdio.h>\n")
        + &template("uint16_t", "compare_u")
        + &template("int16_t", "compare_s")
        + "uint8_t mixed(uint16_t a,int16_t b) { return a<b; }";
    let edge_literals = EDGES
        .iter()
        .map(|n| format!("{n}u"))
        .collect::<Vec<_>>()
        .join(",");
    let oracle = host_output(&source, &format!("int main(void) {{ uint16_t values[16]={{{edge_literals}}}; for(int i=0;i<16;++i) for(int j=0;j<16;++j) {{ putchar(compare_u(values[i],values[j])); putchar(compare_s((int16_t)values[i],(int16_t)values[j])); }} return ferror(stdout); }}"));
    for optimize in [false, true] {
        let mut executable = Executable::new(&source, optimize);
        let mut offset = 0;
        for a in EDGES {
            for b in EDGES {
                assert_eq!(
                    executable.check("compare_u", &[a, b]).0,
                    u16::from(oracle[offset])
                );
                assert_eq!(
                    executable.check("compare_s", &[a, b]).0,
                    u16::from(oracle[offset + 1])
                );
                // Host int32 promotions differ here. Target uint16 forces unsigned
                // comparison of both bit patterns; use that independent rule.
                assert_eq!(executable.check("mixed", &[a, b]).0, u16::from(a < b));
                offset += 2;
            }
        }
        let mut seed = 0x65c0_f10fu32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u16
        };
        let flags = |order: std::cmp::Ordering| {
            u16::from(order.is_eq())
                | (u16::from(!order.is_eq()) << 1)
                | (u16::from(order.is_lt()) << 2)
                | (u16::from(!order.is_gt()) << 3)
                | (u16::from(order.is_gt()) << 4)
                | (u16::from(!order.is_lt()) << 5)
        };
        for _ in 0..1024 {
            let a = next();
            let b = next();
            assert_eq!(executable.check("compare_u", &[a, b]).0, flags(a.cmp(&b)));
            assert_eq!(
                executable.check("compare_s", &[a, b]).0,
                flags((a as i16).cmp(&(b as i16)))
            );
            assert_eq!(executable.check("mixed", &[a, b]).0, u16::from(a < b));
        }
    }
}

const LOOP_SOURCE: &str = r#"
#include <stdint.h>
#include <stdio.h>
uint16_t loop_sum(uint8_t n) {
    uint16_t sum=0; uint16_t i=0;
    while (i<n) { i=i+1; if(i==3)continue; if(i==12)break; sum=sum+i; }
    return sum;
}
uint16_t grid(uint8_t n,uint8_t m) {
    uint16_t sum=0;
    for (uint16_t i=0;i<n;i=i+1) {
        for(uint16_t j=0;j<m;j=j+1) {
            if(j==2)continue; if(i==4)break; sum=sum+(i^j);
        }
    }
    return sum;
}
uint16_t do_once(uint8_t n) {
    uint16_t i=0;
    do { i=i+1; if(i==2)continue; if(i==4)break; } while(i<n);
    return i;
}
uint16_t scoped(uint8_t n) {
    uint16_t x=n;
    { uint16_t x=n+1; if(x>10)return x; }
    for(uint16_t x=0;x<n;x=x+1) { if(x==2)break; }
    return x;
}
"#;

#[test]
fn loops_continue_break_zero_iterations_and_scopes_match_host_c() {
    let oracle = host_output(LOOP_SOURCE, "int main(void) { for(unsigned n=0;n<256;++n) { write_word(loop_sum(n)); write_word(do_once(n)); write_word(scoped(n)); } for(unsigned n=0;n<9;++n) for(unsigned m=0;m<9;++m)write_word(grid(n,m)); return ferror(stdout); }");
    for optimize in [false, true] {
        let mut executable = Executable::new(LOOP_SOURCE, optimize);
        let mut actual = Vec::new();
        for n in 0..256 {
            for name in ["loop_sum", "do_once", "scoped"] {
                actual.extend_from_slice(&executable.check(name, &[n]).0.to_le_bytes());
            }
        }
        for n in 0..9 {
            for m in 0..9 {
                actual.extend_from_slice(&executable.check("grid", &[n, m]).0.to_le_bytes());
            }
        }
        assert_eq!(actual, oracle);
    }
}

#[test]
fn calls_inline_forward_definitions_evaluate_arguments_once_and_keep_early_returns() {
    let source = r#"
#include <stdint.h>
#include <stdio.h>
uint16_t entry(uint8_t a,uint8_t b) {
    uint16_t x=twice(mark(a));
    return x+combine(mark(b),mark(a));
}
uint16_t combine(uint16_t a,uint16_t b) { if(a==0)return b+7; return a*3u+b; }
uint16_t twice(uint16_t x) { if(x==0)return 9; return x+x; }
uint16_t mark(uint8_t x) { printf("%c",(int)x); return x; }
uint16_t dead(uint16_t x) { printf("unused:%u",(unsigned int)x); return x; }
"#;
    for optimize in [false, true] {
        let mut executable = Executable::with_roots(source, optimize, Some(vec!["entry"]));
        assert_eq!(
            executable.program.functions.len(),
            1,
            "fully inlined helpers should be shaken out"
        );
        assert!(!executable.labels.contains_key("_mark"));
        assert!(!executable.labels.contains_key("_dead"));
        for a in [0, 1, 2, 127, 128, 255] {
            for b in [0, 1, 2, 127, 128, 255] {
                let (value, output) = executable.check("entry", &[a, b]);
                assert_eq!(
                    output,
                    [a as u8, b as u8, a as u8],
                    "argument effects must occur once, left to right"
                );
                assert_eq!(
                    value,
                    if a == 0 { 9 } else { a * 2 } + if b == 0 { a + 7 } else { b * 3 + a }
                );
            }
        }
    }
}

#[test]
fn short_circuit_preserves_output_effect_order_and_skips_unneeded_calls() {
    let source = r#"
#include <stdint.h>
#include <stdio.h>
uint8_t logic(uint8_t a,uint8_t b) {
    uint8_t r=0;
    if(a && mark(65))r=r|1;
    if(b || mark(66))r=r|2;
    if(!a && !b)r=r|4;
    return r;
}

uint8_t mark(uint8_t c) { printf("%c",(int)c); return c; }
"#;
    for optimize in [false, true] {
        let mut executable = Executable::with_roots(source, optimize, Some(vec!["logic"]));
        for a in [0, 1, 128, 255] {
            for b in [0, 1, 128, 255] {
                let (value, output) = executable.check("logic", &[a, b]);
                let mut expected = Vec::new();
                if a != 0 {
                    expected.push(b'A');
                }
                if b == 0 {
                    expected.push(b'B');
                }
                assert_eq!(output, expected);
                assert_eq!(
                    value,
                    2 + u16::from(a != 0) + 4 * u16::from(a == 0 && b == 0)
                );
            }
        }
    }
}

#[test]
fn repeated_inlined_loop_calls_have_independent_locals_and_return_slots() {
    let source = r#"
#include <stdint.h>
#include <stdio.h>
uint16_t entry(uint8_t a,uint8_t b) {
    uint16_t first=worker(a);
    uint16_t second=worker(b);
    return first^(second<<1)^worker(a);
}
uint16_t worker(uint8_t n) {
    uint16_t i=0; uint16_t sum=0;
    while(i<n) { sum=sum+i; i++; }
    return sum;
}
"#;
    for optimize in [false, true] {
        let mut executable = Executable::with_roots(source, optimize, Some(vec!["entry"]));
        for a in [0, 1, 2, 3, 5, 8, 16] {
            for b in [0, 1, 2, 3, 5, 8, 16] {
                // The identical first/third calls cancel; the middle call's state
                // must neither inherit nor overwrite either neighboring call.
                assert_eq!(
                    executable.check("entry", &[a, b]).0,
                    b * b.saturating_sub(1)
                );
            }
        }
    }
}

#[test]
fn branches_over_large_output_blocks_preserve_live_values_and_hook_abi() {
    let text = "far-branch:".repeat(24);
    let source=format!("#include <stdint.h>\n#include <stdio.h>\nuint16_t far(uint16_t value,uint8_t flag) {{ if(flag) {{ printf(\"{text}\"); value=value+1u; }} else value=value^0xa55au; return value; }}");
    for optimize in [false, true] {
        let mut executable = Executable::new(&source, optimize);
        assert!(
            executable.stats["far"].code_bytes > 256,
            "fixture must require a non-relative long branch"
        );
        for value in EDGES {
            for flag in [0, 1, 255] {
                let (actual, output) = executable.check("far", &[value, flag]);
                assert_eq!(
                    actual,
                    if flag != 0 {
                        value.wrapping_add(1)
                    } else {
                        value ^ 0xa55a
                    }
                );
                assert_eq!(output, if flag != 0 { text.as_bytes() } else { b"" });
            }
        }
    }
}

const PRINT_SOURCE: &str = r#"
#include <stdint.h>
#include <stdio.h>
uint16_t formatted(uint16_t u,int16_t s,uint8_t c) {
    printf("u=%u x=%x X=%X d=%d i=%i c=%c %% |%05u|%7d|%07d|%04x|\n",
        (unsigned int)u,(unsigned int)u,(unsigned int)u,(int)s,(int)s,(int)c,
        (unsigned int)u,(int)s,(int)s,(unsigned int)u);
    return u+1u;
}
"#;
#[test]
fn specialized_printf_matches_host_c_signed_minimum_hex_padding_and_raw_characters() {
    let values = [0, 1, 9, 10, 99, 100, 255, 256, 32767, 32768, 65535];
    let mut cases = Vec::new();
    for (index, u) in values.iter().enumerate() {
        for s in [0, 1, 65535, 32767, 32768] {
            cases.push([*u, s, [0, 65, 127, 255][index % 4]]);
        }
    }
    let driver_calls = cases
        .iter()
        .map(|[u, s, c]| format!("write_word(formatted({u}u,(int16_t){s}u,{c}u));"))
        .collect::<String>();
    let oracle = host_output(
        PRINT_SOURCE,
        &format!("int main(void) {{{driver_calls}return ferror(stdout);}}"),
    );
    for optimize in [false, true] {
        let mut executable = Executable::new(PRINT_SOURCE, optimize);
        let mut actual = Vec::new();
        for args in &cases {
            let (value, output) = executable.check("formatted", args);
            actual.extend(output);
            actual.extend_from_slice(&value.to_le_bytes());
        }
        assert_eq!(actual, oracle);
    }
    let wide="#include <stdint.h>\n#include <stdio.h>\nuint16_t wide(uint16_t n) { printf(\"|%255u|%0255u|\",(unsigned int)n,(unsigned int)n); return n; }";
    let oracle = host_output(
        wide,
        "int main(void){wide(0);wide(65535u);return ferror(stdout);}",
    );
    let mut executable = Executable::new(wide, true);
    let mut actual = Vec::new();
    for n in [0, 65535] {
        actual.extend(executable.check("wide", &[n]).1);
    }
    assert_eq!(actual, oracle);
}

#[test]
fn every_word_pattern_formats_unsigned_and_signed_decimal_like_host_c() {
    let source = r#"#include <stdint.h>
#include <stdio.h>
    uint16_t decimal(uint16_t u,int16_t s) {
        printf("%u,%d\n",(unsigned int)u,(int)s); return u;
    }"#;
    let oracle=host_output(source,
        "int main(void) { for(unsigned n=0;n<65536;++n)decimal((uint16_t)n,(int16_t)n); return ferror(stdout); }");
    let mut executable = Executable::new(source, true);
    let mut actual = Vec::with_capacity(oracle.len());
    for n in 0..=65535u16 {
        let (value, output) = executable.check("decimal", &[n, n]);
        assert_eq!(value, n);
        actual.extend(output);
    }
    assert_eq!(actual, oracle);
}

#[test]
fn explicit_roots_main_defaults_and_dead_output_remove_dependencies() {
    let source="#include <stdint.h>\n#include <stdio.h>\nint main(void){if(0){printf(\"dead\");}return helper(3);}\nuint16_t helper(uint16_t x){return x+4u;}\nuint16_t unused(void){printf(\"unused\");return 99;}";
    let mut default = Executable::new(source, true);
    assert_eq!(
        default
            .program
            .functions
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        ["main"]
    );
    assert!(!default.assembly.contains("__eightbit_putchar"));
    assert_eq!(default.check("main", &[]), (7, Vec::new()));
    let mut explicit = Executable::with_roots(source, true, Some(vec!["helper"]));
    assert!(!explicit.labels.contains_key("_main"));
    assert!(!explicit.labels.contains_key("_unused"));
    assert_eq!(explicit.check("helper", &[65535]).0, 3);
    let mut all = Executable::with_roots(source, true, Some(vec![]));
    for name in ["main", "helper", "unused"] {
        assert!(all.labels.contains_key(&format!("_{name}")));
    }
    assert_eq!(all.check("unused", &[]), (99, b"unused".to_vec()));
    assert!(compile_with_options(
        source,
        &CompileOptions {
            debug_contracts: false,
            optimize: true,
            roots: Some(vec!["missing".into()])
        }
    )
    .is_err());
}

#[test]
fn constant_call_specialization_and_extra_printf_arguments_keep_effects() {
    let source = r#"
#include <stdint.h>
#include <stdio.h>
int main(void) {
    printf("outer:%04x", mark(7), mark(8));
    printf("A\0ignored", mark(9));
    return choose(5);
}
uint16_t mark(uint16_t x) { printf("<%u>",(unsigned int)x); return x; }
uint16_t choose(uint16_t x) { if(x==5)return 0xabu; return x; }
"#;
    let mut executable = Executable::new(source, true);
    assert_eq!(
        executable.check("main", &[]),
        (0xab, b"<7><8>outer:0007<9>A".to_vec())
    );
    assert_eq!(executable.program.functions.len(), 1);
    let body = cfg::Body::from_function(&executable.program.functions[0]);
    for block in &body.blocks {
        for instruction in &block.instructions {
            assert!(!matches!(instruction,cfg::Inst::Call{..}|cfg::Inst::Printf{..}|cfg::Inst::PrintNumber{..}),
            "constant call arguments and formatting should specialize completely: {instruction:?}");
        }
    }
}

#[test]
fn malformed_control_flow_calls_and_unsupported_printf_are_diagnostics() {
    for source in [
        "uint16_t f(void){break;return 0;}",
        "uint16_t f(void){continue;return 0;}",
        "uint16_t f(uint16_t x){if(x)return 1;}",
        "uint16_t f(uint16_t x){uint16_t y;if(x)y=1;return y;}",
        "uint16_t f(void){return missing(1);}",
        "uint16_t f(void){return g(1,2);} uint16_t g(uint16_t x){return x;}",
        "uint16_t f(void){return f();}",
        "uint16_t f(void){return g();} uint16_t g(void){return f();}",
        "uint16_t f(void){printf(\"%s\",\"x\");return 0;}",
        "uint16_t f(void){printf(\"%f\",1);return 0;}",
        "uint16_t f(void){printf(\"%n\",1);return 0;}",
        "uint16_t f(void){printf(\"%256u\",1u);return 0;}",
        "uint16_t f(void){printf(\"%.2u\",1u);return 0;}",
        "uint16_t f(void){printf(\"%ld\",1);return 0;}",
        "uint16_t f(void){printf(\"%4c\",1);return 0;}",
        "uint16_t f(void){printf(\"%\");return 0;}",
        "uint16_t f(uint16_t format){printf(format,1);return 0;}",
        "uint16_t f(void){return printf(\"x\");}",
        "long f(void){return 1;}",
        "double f(void){return 1;}",
    ] {
        let source = format!("#include <stdint.h>\n#include <stdio.h>\n{source}");
        for optimize in [false, true] {
            let error = compile(&source, optimize).expect_err(&source);
            assert!(
                error.span.start <= error.span.end && error.span.end <= source.len(),
                "diagnostic must reference original source: {error}"
            );
        }
    }
}
