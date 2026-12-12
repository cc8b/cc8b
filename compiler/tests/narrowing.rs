//! Proven narrow arithmetic must preserve the original C16 value and ABI.
//! Host C, original/optimized IR, native bytes, and independent byte routines
//! provide separate checks; debug failures are never release-domain oracles.
mod support;

use eightbit_c::{cfg, compile_with_options, ir, mos6502, parser, CompileOptions};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use support::Cpu;

const SOURCE: &str = r#"
#include <stdint.h>
uint16_t output[2];
uint16_t triple(uint16_t x) {/*@ assume(x<16u); @*/return x*3u;}
uint16_t addition(uint16_t a,uint16_t b) {
    /*@ assume(a<=100u && b<=100u); @*/return a+b;
}
uint16_t subtraction(uint16_t a,uint16_t b) {
    /*@ assume(a>=128u && a<=200u && b<128u); @*/return a-b;
}
uint16_t masked_product(uint16_t x) {return (x&15u)*3u;}
uint16_t masked_bits(uint16_t a,uint16_t b) {return (a&15u)|(b&240u);}
uint16_t bounded_shift(uint16_t x,uint8_t n) {
    /*@ assume(x<256u && n<8u); @*/return x>>n;
}
uint16_t bounded_left(uint16_t x,uint8_t n) {
    /*@ assume(x<16u && n<4u); @*/return x<<n;
}
int16_t signed_left(int16_t x,uint8_t n) {
    /*@ assume(x>=0 && x<16 && n<4u); @*/return x<<n;
}
uint16_t word_count_shift(uint16_t x,uint16_t n) {
    /*@ assume(x<256u && n<8u); @*/return x>>n;
}
uint16_t nested_shift(uint16_t x,uint8_t n) {
    /*@ assume(x<256u && n<4u); @*/return (x>>n)>>n;
}
uint16_t shared_shift(uint16_t x,uint8_t n) {
    /*@ assume(x<128u && n<4u); @*/uint16_t shifted=x>>n;return shifted+shifted;
}
uint16_t shifted_full_use(uint16_t x,uint8_t n) {
    /*@ assume(n<4u); @*/output[0]=x;uint16_t low=x&255u;return (low>>n)+(low>>n);
}
int16_t signed_shift(int16_t x,uint8_t n) {
    /*@ assume(x>=0 && x<256 && n<8u); @*/return x>>n;
}
uint16_t underflow(uint16_t a,uint16_t b) {
    /*@ assume(a<16u && b<16u); @*/return a-b;
}
uint16_t unbounded_mul(uint16_t x) {return x*3u;}
uint16_t truncated_product(uint16_t x) {return (uint8_t)(x*3u);}
uint16_t unbounded_right(uint16_t x,uint8_t n) {return x>>n;}
uint16_t truncated_right(uint16_t x,uint8_t n) {return (uint8_t)x>>n;}
uint16_t wide_count(uint16_t x,uint8_t n) {
    /*@ assume(x<256u); @*/return x>>n;
}
int16_t negative_shift(int16_t x,uint8_t n) {
    /*@ assume(n<8u); @*/return x>>n;
}
uint16_t prior_use(uint16_t x) {
    output[0]=x;
    /*@ assume(x<16u); @*/
    output[1]=0xabcdu;return x*3u;
}
uint16_t observe_full(uint16_t whole) {
    output[0]=whole;uint16_t low=whole&15u;return low*3u;
}
uint16_t reassigned(uint16_t x) {
    /*@ assume(x<16u); @*/x=x+256u;return x*3u;
}
uint16_t loop_mutates(uint16_t x,uint8_t count) {
    /*@ assume(x<16u); @*/
    while(count){x=x+128u;count--;}
    output[0]=x;return x*3u;
}
uint16_t join_scope(uint16_t x,uint8_t flag) {
    if(flag){/*@ assume(x<16u); @*/}
    output[0]=x;return x*3u;
}
uint16_t branch_assignment(uint16_t x,uint8_t flag) {
    /*@ assume(x<16u); @*/
    if(flag){x=x+256u;}return x*3u;
}
"#;

const HAND: &str = r#"
.setcpu "6502"
.segment "CODE"
; All ABI parameters remain words, except the count at$22. Inputs are
; immutable. The caller supplies binary mode (D clear). The independent range
; arguments make the return high byte zero.
.export _ref_triple,_ref_triple_end
.proc _ref_triple
    ; x<16: 3*x<=45. Discard no meaningful ASL carry before adding x.
    lda $20
    asl a
    clc
    adc $20
    ldx #0
    rts
.endproc
_ref_triple_end:
.export _ref_addition,_ref_addition_end
.proc _ref_addition
    ; a,b<=100: result<=200, so A holds the whole unsigned sum.
    clc
    lda $20
    adc $22
    ldx #0
    rts
.endproc
_ref_addition_end:
.export _ref_subtraction,_ref_subtraction_end
.proc _ref_subtraction
    ; 128<=a<=200 and b<128: 1<=a-b<=200. There is no borrow.
    sec
    lda $20
    sbc $22
    ldx #0
    rts
.endproc
_ref_subtraction_end:
.export _ref_masked_product,_ref_masked_product_end
.proc _ref_masked_product
    ; Preserve the masked operand while doubling it, then add it once.
    lda $20
    and #15
    sta $40
    asl a
    clc
    adc $40
    ldx #0
    rts
.endproc
_ref_masked_product_end:
.export _ref_masked_bits,_ref_masked_bits_end
.proc _ref_masked_bits
    lda $20
    and #15
    sta $40
    lda $22
    and #240
    ora $40
    ldx #0
    rts
.endproc
_ref_masked_bits_end:
.export _ref_bounded_shift,_ref_bounded_shift_end
.proc _ref_bounded_shift
    ; x<=255 and count<8. Count0 takes17cycles, otherwise15+7*count.
    lda $20
    ldx $22
    beq done
loop:
    lsr a
    dex
    bne loop
done:
    ldx #0
    rts
.endproc
_ref_bounded_shift_end:
.export _ref_bounded_left,_ref_bounded_left_end
.proc _ref_bounded_left
    ; x<16 and count<4: result<=120, so ASL never loses a meaningful bit.
    lda $20
    ldx $22
    beq done
loop:
    asl a
    dex
    bne loop
done:
    ldx #0
    rts
.endproc
_ref_bounded_left_end:
"#;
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
struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("narrowing-{}", std::process::id()));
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
            eprintln!("Retained narrowing artifacts: {}", self.0.display());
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
) -> (Cpu, HashMap<String, u16>, Vec<u8>, usize) {
    let asm = workspace.file(&format!("{name}.s"));
    let object = workspace.file(&format!("{name}.o"));
    let binary = workspace.file(&format!("{name}.bin"));
    let symbols = workspace.file(&format!("{name}.lbl"));
    let data = workspace.file(&format!("{name}-data.bin"));
    let config = workspace.file(&format!("{name}.cfg"));
    fs::write(&asm, assembly).unwrap();
    fs::write(&config,format!("MEMORY {{ RAM: start=$8000,size=$7FFE,file=%O; VARS: start=$4000,size=$1000,file=\"{}\"; }}\nSEGMENTS {{ CODE: load=RAM,type=ro; RODATA: load=RAM,type=ro,optional=yes; DATA: load=VARS,type=rw,optional=yes; }}\n",data.display())).unwrap();
    run("ca65", &[&asm, Path::new("-o"), &object]);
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
        fs::write(&hook, HOOK).unwrap();
        run("ca65", &[&hook, Path::new("-o"), &hook_object]);
        args.push(&hook_object);
    }
    run("ld65", &args);
    let bytes = fs::read(binary).unwrap();
    let data = fs::read(data).unwrap_or_default();
    let labels = fs::read_to_string(symbols)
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
    if !data.is_empty() {
        cpu.allow_user_memory(0x4000, data.len()).unwrap();
    }
    cpu.allow_user_memory(0x6000, 3).unwrap();
    (cpu, labels, data, bytes.len())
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
    program: ir::Program,
    cpu: Cpu,
    labels: HashMap<String, u16>,
    initial: Vec<u8>,
    stats: HashMap<String, mos6502::FunctionStats>,
    observed: HashMap<String, Observed>,
    debug: bool,
}
impl Variant {
    fn new(
        workspace: &Workspace,
        name: &str,
        program: ir::Program,
        assembly_opt: bool,
        policy: mos6502::SelectionPolicy,
        debug: bool,
    ) -> Self {
        let output = mos6502::emit_program_with_selection(&program, assembly_opt, policy).unwrap();
        let hook = output.assembly.contains(".import __eightbit_assert_fail");
        if !debug {
            assert!(!hook);
        }
        let (cpu, labels, initial, len) = assemble(workspace, name, &output.assembly);
        assert_eq!(
            len,
            output
                .functions
                .iter()
                .map(|s| s.code_bytes as usize)
                .sum::<usize>()
                + if hook { 12 } else { 0 }
        );
        assert_eq!(initial, vec![0; 4]);
        assert_eq!(output.data_bytes, 4);
        for (index, stats) in output.functions.iter().enumerate() {
            let start = usize::from(labels[&format!("_{}", stats.name)]);
            let end = output
                .functions
                .get(index + 1)
                .map_or(0x8000 + len - if hook { 12 } else { 0 }, |next| {
                    usize::from(labels[&format!("_{}", next.name)])
                });
            assert_eq!(
                end - start,
                stats.code_bytes as usize,
                "{name} {} linked function size",
                stats.name
            );
        }
        Self {
            name: name.into(),
            program,
            cpu,
            labels,
            initial,
            debug,
            observed: output
                .functions
                .iter()
                .map(|s| (s.name.clone(), Observed::default()))
                .collect(),
            stats: output
                .functions
                .into_iter()
                .map(|s| (s.name.clone(), s))
                .collect(),
        }
    }
    fn call(&mut self, function: &ir::Function, args: &[u16]) -> (u16, Option<u16>) {
        self.cpu.memory[0x4000..0x4004].copy_from_slice(&self.initial);
        self.cpu.memory[0x6000..0x6003].fill(0);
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
                self.labels[&format!("_{}", function.name)],
                &encoded,
                self.stats[&function.name].scratch_bytes,
            )
            .unwrap_or_else(|e| panic!("{} {}{args:?}: {e}", self.name, function.name));
        let site = (self.cpu.memory[0x6002] != 0)
            .then(|| u16::from_le_bytes([self.cpu.memory[0x6000], self.cpu.memory[0x6001]]));
        if site.is_none() {
            if let Some(cycles) = self.stats[&function.name].cycles {
                assert_eq!(
                    self.cpu.last_cycles(),
                    u64::from(cycles),
                    "{} {} static cycles",
                    self.name,
                    function.name
                );
            }
            self.observed
                .get_mut(&function.name)
                .unwrap()
                .record(&self.cpu);
        }
        (result.0 & function.return_type.mask(), site)
    }
}
struct Case {
    name: &'static str,
    args: Vec<u16>,
    expected: u16,
}
fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    let mut add = |name, args: &[u16], expected| {
        cases.push(Case {
            name,
            args: args.to_vec(),
            expected,
        })
    };
    for x in 0..16u16 {
        add("triple", &[x], x * 3);
        add("prior_use", &[x], x * 3);
        add("reassigned", &[x], (x + 256) * 3);
        for flag in [0u16, 1, 255] {
            add(
                "branch_assignment",
                &[x, flag],
                (x + if flag != 0 { 256 } else { 0 }) * 3,
            );
            add("join_scope", &[x, flag], x * 3);
        }
        for count in 0..4u16 {
            add("loop_mutates", &[x, count], (x + 128 * count) * 3);
            add("bounded_left", &[x, count], x << count);
            add("signed_left", &[x, count], x << count);
        }
        for b in 0..16u16 {
            add("underflow", &[x, b], x.wrapping_sub(b));
        }
    }
    for a in 0..=100u16 {
        for b in 0..=100u16 {
            add("addition", &[a, b], a + b);
        }
    }
    for a in 128..=200u16 {
        for b in 0..128u16 {
            add("subtraction", &[a, b], a - b);
        }
    }
    for x in 0..=65535u16 {
        add("masked_product", &[x], (x & 15) * 3);
        add("truncated_product", &[x], x.wrapping_mul(3) & 255);
    }
    let values = [
        0u16, 1, 2, 15, 16, 127, 128, 255, 256, 257, 511, 512, 32767, 32768, 32769, 0x5555, 0xaaaa,
        65280, 65534, 65535,
    ];
    for x in values {
        add("unbounded_mul", &[x], x.wrapping_mul(3));
        add("observe_full", &[x], (x & 15) * 3);
        add("join_scope", &[x, 0], x.wrapping_mul(3));
        for n in 0..4u16 {
            add("shifted_full_use", &[x, n], ((x & 255) >> n) * 2);
        }
        for y in values {
            add("masked_bits", &[x, y], (x & 15) | (y & 240));
        }
        for n in 0..16u16 {
            add("unbounded_right", &[x, n], x >> n);
            add("truncated_right", &[x, n], (x & 255) >> n);
        }
    }
    for x in 0..256u16 {
        for n in 0..8u16 {
            add("bounded_shift", &[x, n], x >> n);
            add("signed_shift", &[x, n], x >> n);
            add("word_count_shift", &[x, n], x >> n);
        }
        for n in 0..4u16 {
            add("nested_shift", &[x, n], (x >> n) >> n);
            if x < 128 {
                add("shared_shift", &[x, n], (x >> n) * 2);
            }
        }
        for n in 0..16u16 {
            add("wide_count", &[x, n], x >> n);
        }
    }
    for x in [
        -32768i16, -32767, -256, -129, -128, -2, -1, 0, 1, 127, 128, 255, 256, 32767,
    ] {
        for n in 0..8u16 {
            add("negative_shift", &[x as u16, n], (x >> n) as u16);
        }
    }
    cases
}

fn host_oracle(workspace: &Workspace, cases: &[Case], original: &ir::Program) -> Vec<u8> {
    let mut driver=format!("#include <stdio.h>\n{SOURCE}\nint main(int argc,char **argv){{if(argc!=3)return 1;FILE *in=fopen(argv[1],\"rb\"),*out=fopen(argv[2],\"wb\");if(!in||!out)return 2;uint8_t record[5];while(fread(record,1,5,in)==5){{uint16_t a=(uint16_t)(record[1]|((uint16_t)record[2]<<8)),b=(uint16_t)(record[3]|((uint16_t)record[4]<<8)),result=0;output[0]=0;output[1]=0;switch(record[0]){{\n");
    for (i, function) in original.functions.iter().enumerate() {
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
            "case {i}:result=(uint16_t){}({args});break;\n",
            function.name
        );
    }
    driver+="default:return 3;}fputc(result&255,out);fputc(result>>8,out);for(uint8_t i=0;i<2;i++){fputc(output[i]&255,out);fputc(output[i]>>8,out);}}if(ferror(in)||ferror(out))return 4;fclose(in);return fclose(out)!=0;}\n";
    let source = workspace.file("host.c");
    fs::write(&source, driver).unwrap();
    let input = workspace.file("host-input.bin");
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
        let executable = workspace.file(compiler);
        let output = workspace.file(&format!("{compiler}-output.bin"));
        run(
            compiler,
            &[
                Path::new("-std=c99"),
                Path::new("-O2"),
                Path::new("-Wall"),
                Path::new("-Wextra"),
                Path::new("-Werror"),
                &source,
                Path::new("-o"),
                &executable,
            ],
        );
        run(executable.to_str().unwrap(), &[&input, &output]);
        let bytes = fs::read(output).unwrap();
        if let Some(expected) = &oracle {
            assert_eq!(&bytes, expected);
        } else {
            oracle = Some(bytes);
        }
    }
    oracle.unwrap()
}

#[test]
fn range_narrowing_matches_original_host_native_and_independent_byte_routines() {
    let workspace = Workspace::new();
    let original = parser::parse(SOURCE).unwrap();
    let cases = cases();
    let host = host_oracle(&workspace, &cases, &original);
    assert_eq!(host.len(), cases.len() * 6);
    let mut variants = Vec::new();
    let mut optimized_release = None;
    for optimize in [false, true] {
        for debug in [false, true] {
            let program = compile_with_options(
                SOURCE,
                &CompileOptions {
                    optimize,
                    debug_contracts: debug,
                    roots: None,
                },
            )
            .unwrap();
            if optimize && !debug {
                optimized_release = Some(program.clone());
            }
            variants.push(Variant::new(
                &workspace,
                &format!(
                    "o{}-{}",
                    u8::from(optimize),
                    if debug { "debug" } else { "release" }
                ),
                program,
                optimize,
                if optimize {
                    mos6502::SelectionPolicy::Best
                } else {
                    mos6502::SelectionPolicy::Generic
                },
                debug,
            ));
        }
    }
    let optimized = optimized_release.unwrap();
    for (name, policy) in [
        ("generic", mos6502::SelectionPolicy::Generic),
        ("fastest", mos6502::SelectionPolicy::Fastest),
    ] {
        variants.push(Variant::new(
            &workspace,
            name,
            optimized.clone(),
            true,
            policy,
            false,
        ));
    }
    let counts = variants[2]
        .stats
        .iter()
        .map(|(name, s)| (name.clone(), s.selection_candidates))
        .collect::<HashMap<_, _>>();
    for candidate in 1..*counts.values().max().unwrap() {
        let program = ir::Program {
            functions: optimized
                .functions
                .iter()
                .filter(|f| counts[&f.name] > candidate)
                .cloned()
                .collect(),
            arrays: optimized.arrays.clone(),
        };
        variants.push(Variant::new(
            &workspace,
            &format!("candidate-{candidate}"),
            program,
            true,
            mos6502::SelectionPolicy::Candidate(candidate),
            false,
        ));
    }
    let (mut hand, labels, _, hand_bytes) = assemble(&workspace, "hand", HAND);
    assert_eq!(hand_bytes, 79);
    let specs = [
        ("triple", 9, 0, 18),
        ("addition", 8, 0, 16),
        ("subtraction", 8, 0, 16),
        ("masked_product", 13, 1, 23),
        ("masked_bits", 15, 1, 24),
        ("bounded_shift", 13, 0, 0),
        ("bounded_left", 13, 0, 0),
    ];
    let mut hand_observed: HashMap<&str, Observed> = specs
        .iter()
        .map(|(name, _, _, _)| (*name, Observed::default()))
        .collect();
    let mut calls = 0usize;
    for (case, host) in cases.iter().zip(host.chunks_exact(6)) {
        assert_eq!(
            u16::from_le_bytes([host[0], host[1]]),
            case.expected,
            "host {}{:?}",
            case.name,
            case.args
        );
        assert_eq!(
            cfg::execute_program(&original, case.name, &case.args)
                .unwrap()
                .return_value,
            case.expected,
            "original {}{:?}",
            case.name,
            case.args
        );
        let function = original
            .functions
            .iter()
            .find(|f| f.name == case.name)
            .unwrap();
        for variant in &mut variants {
            if !variant.stats.contains_key(case.name) {
                continue;
            }
            assert_eq!(
                cfg::execute_program(&variant.program, case.name, &case.args)
                    .unwrap()
                    .return_value,
                case.expected,
                "transformed {} {}{:?}",
                variant.name,
                case.name,
                case.args
            );
            assert_eq!(
                variant.call(function, &case.args),
                (case.expected, None),
                "native {} {}{:?}",
                variant.name,
                case.name,
                case.args
            );
            assert_eq!(
                &variant.cpu.memory[0x4000..0x4004],
                &host[2..],
                "full-width DATA {} {}{:?}",
                variant.name,
                case.name,
                case.args
            );
            if matches!(variant.name.as_str(), "o1-release" | "fastest") {
                if let Some((_, bytes, scratch, fixed)) =
                    specs.iter().find(|(name, _, _, _)| *name == case.name)
                {
                    let stats = &variant.stats[case.name];
                    assert_eq!(
                        (
                            stats.code_bytes,
                            stats.scratch_bytes,
                            variant.cpu.last_scratch_bytes()
                        ),
                        (u32::from(*bytes), *scratch, *scratch),
                        "{} {} independent hand byte/scratch cost",
                        variant.name,
                        case.name
                    );
                    let expected = if matches!(case.name, "bounded_shift" | "bounded_left") {
                        // The independent13-byte loop's taken edges connect
                        // offsets6 and10. Count0 takes the forward edge once;
                        // positive counts take the backward edge count-1 times.
                        let entry = variant.labels[&format!("_{}", case.name)];
                        let page = u64::from((entry + 6) & 0xff00 != (entry + 10) & 0xff00);
                        let count = u64::from(case.args[1]);
                        if count == 0 {
                            17 + page
                        } else {
                            15 + 7 * count + (count - 1) * page
                        }
                    } else {
                        *fixed
                    };
                    assert_eq!(
                        variant.cpu.last_cycles(),
                        expected,
                        "{} {} independent hand cycle cost {:?}",
                        variant.name,
                        case.name,
                        case.args
                    );
                }
            }
            calls += 1;
        }
        if let Some((_, bytes, scratch, fixed)) =
            specs.iter().find(|(name, _, _, _)| *name == case.name)
        {
            let label = format!("_ref_{}", case.name);
            assert_eq!(labels[&format!("{label}_end")] - labels[&label], *bytes);
            let mut encoded = Vec::new();
            for (value, param) in case.args.iter().zip(&function.params) {
                encoded.push(*value as u8);
                if param.ty.bits() == 16 {
                    encoded.push((value >> 8) as u8);
                }
            }
            let value = hand
                .call_guarded(labels[&label], &encoded, *scratch)
                .unwrap()
                .0;
            assert_eq!(value, case.expected, "hand {}{:?}", case.name, case.args);
            let expected = if matches!(case.name, "bounded_shift" | "bounded_left") {
                if case.args[1] == 0 {
                    17
                } else {
                    15 + 7 * u64::from(case.args[1])
                }
            } else {
                *fixed
            };
            assert_eq!(hand.last_cycles(), expected);
            hand_observed.get_mut(case.name).unwrap().record(&hand);
            calls += 1;
        }
    }
    let bad = [
        ("triple", vec![16]),
        ("triple", vec![256]),
        ("addition", vec![256, 1]),
        ("addition", vec![1, 101]),
        ("subtraction", vec![127, 0]),
        ("subtraction", vec![200, 128]),
        ("bounded_shift", vec![256, 0]),
        ("bounded_shift", vec![1, 8]),
        ("bounded_left", vec![16, 0]),
        ("bounded_left", vec![1, 4]),
        ("word_count_shift", vec![1, 256]),
        ("signed_left", vec![65535, 0]),
        ("nested_shift", vec![1, 4]),
        ("shared_shift", vec![128, 0]),
        ("signed_shift", vec![65535, 0]),
        ("prior_use", vec![256]),
        ("prior_use", vec![65535]),
        ("reassigned", vec![256]),
        ("loop_mutates", vec![256, 1]),
        ("join_scope", vec![256, 1]),
        ("branch_assignment", vec![256, 0]),
    ];
    for (name, args) in bad {
        assert!(cfg::execute_program(&original, name, &args).is_err());
        let function = original.functions.iter().find(|f| f.name == name).unwrap();
        for variant in variants.iter_mut().filter(|v| v.debug) {
            assert!(cfg::execute_program(&variant.program, name, &args).is_err());
            let (_, site) = variant.call(function, &args);
            assert!(
                site.is_some(),
                "invalid wide predicate {} {name}{args:?}",
                variant.name
            );
            let expected = if name == "prior_use" {
                let mut bytes = vec![0u8; 4];
                bytes[..2].copy_from_slice(&args[0].to_le_bytes());
                bytes
            } else {
                vec![0; 4]
            };
            assert_eq!(&variant.cpu.memory[0x4000..0x4004], expected);
            calls += 1;
        }
    }
    let mut csv=String::from("kernel,mode,inputs,code_bytes,cycles_min,cycles_max,scratch_reserved,scratch_written,candidate,selection\n");
    for (name, bytes, scratch, _) in specs {
        let o = &hand_observed[name];
        csv += &format!(
            "{name},hand,{},{},{},{},{},{},,\n",
            o.calls, bytes, o.min, o.max, scratch, o.scratch
        );
        for variant in &variants {
            if let Some(stats) = variant.stats.get(name) {
                let o = &variant.observed[name];
                csv += &format!(
                    "{name},{},{},{},{},{},{},{},{},{}\n",
                    variant.name,
                    o.calls,
                    stats.code_bytes,
                    o.min,
                    o.max,
                    stats.scratch_bytes,
                    o.scratch,
                    stats.selected_candidate,
                    stats.selection_name
                );
            }
        }
    }
    fs::write(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/narrowing-costs.csv"),
        &csv,
    )
    .unwrap();
    eprintln!("{csv}Arithmetic narrowing: {} original-defined cases, {calls} native executions across{} mode/candidate images; Clang/GNU C and full-width DATA agree",cases.len(),variants.len());
}
