//! File-scope arrays: original C semantics, ordinary host C, and actual native
//! code agree on complete transactions. DATA resets per public call, matching
//! the evaluator; nested calls share that transaction's array state.
mod support;

use eightbit_c::{cfg, compile, ir, mos6502, parser, CompileOptions};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::Cpu;

const FUNCTIONS: &str = r#"
uint8_t byte_lookup(uint16_t index) {return byte_table[index];}
uint16_t word_lookup(uint16_t index) {return word_table[index];}
int16_t signed_lookup(uint16_t index) {return signed_table[index];}
uint16_t initializer_lookup(uint8_t index) {return initializer[index];}
uint16_t combined_lookup(uint16_t index) {return word_table[index]+byte_table[index];}
uint16_t byte_transaction(uint16_t index,uint16_t value) {
    uint8_t before=mutable_bytes[index]; mutable_bytes[index]=value;
    return ((uint16_t)before<<8)|mutable_bytes[index];
}
uint16_t word_transaction(uint16_t index,uint16_t value) {
    uint16_t before=mutable_words[index]; mutable_words[index]=value;
    return before^mutable_words[index];
}
uint16_t signed_transaction(uint8_t index,int16_t value) {
    int16_t before=signed_mutable[index]; signed_mutable[index]=value;
    return (uint16_t)before^(uint16_t)signed_mutable[index];
}
uint16_t joint_transaction(uint16_t index,uint16_t value) {
    mutable_bytes[index]=value;
    mutable_words[index]=word_table[index]+mutable_bytes[index];
    return mutable_words[index];
}
uint16_t write_helper(uint16_t index,uint16_t value) {
    mutable_words[index]=value; return value+1u;
}
uint16_t nested_transaction(uint16_t index,uint16_t value) {
    uint16_t before=mutable_words[index];
    uint16_t result=write_helper(index,value);
    return before+mutable_words[index]+result;
}
uint16_t loop_transaction(uint16_t start,uint8_t count) {
    uint16_t sum=0;
    for(uint8_t i=0;i<count;i++) {
        uint16_t index=start+i;
        mutable_words[index]=word_table[index];
        sum=sum+mutable_words[index];
    }
    return sum;
}
uint16_t short_read(uint16_t index,uint8_t flag) {
    if(flag && word_table[index]) return word_table[index];
    return 7;
}
uint16_t short_signed_read(int16_t index,uint8_t flag) {
    if(flag) {return word_table[index];}
    return 7;
}
uint16_t short_store(uint16_t index,uint8_t flag) {
    if(flag) {mutable_words[index]=7;}
    return mutable_words[0];
}
uint16_t bump(uint16_t index) {counter[0]=counter[0]+1;return index;}
uint16_t index_once(uint16_t index,uint16_t value) {
    mutable_words[bump(index)]=value; return counter[0]+mutable_words[index];
}
uint16_t unused_read_keeps_index_effect(uint16_t index) {
    uint16_t ignored=word_table[bump(index)]; return counter[0]+(ignored&0u);
}
"#;

// Independently designed full16-bit-index address formation. For word tables,
// Y saves the doubled low index and X its high half before adding the base.
// Word reads retain low in one balanced stack byte, then return A/X.
// The caller supplies binary mode (D clear), as required by the native ABI.
const HAND: &str = r#"
.segment "CODE"
.export _ref_byte_lookup, _ref_byte_lookup_end
.proc _ref_byte_lookup
    clc
    lda $20
    adc #<__eightbit_array_0
    sta $40
    lda $21
    adc #>__eightbit_array_0
    sta $41
    ldy #0
    lda ($40),y
    rts
.endproc
_ref_byte_lookup_end:
.macro word_reference entry, finish, table
    .export entry, finish
    .proc entry
        lda $20
        asl a
        tay
        lda $21
        rol a
        tax
        tya
        clc
        adc #<table
        sta $40
        txa
        adc #>table
        sta $41
        ldy #0
        lda ($40),y
        pha
        iny
        lda ($40),y
        tax
        pla
        rts
    .endproc
finish:
.endmacro
word_reference _ref_word_lookup, _ref_word_lookup_end, __eightbit_array_1
word_reference _ref_signed_lookup, _ref_signed_lookup_end, __eightbit_array_2
"#;

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "arrays-{}-{}",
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
            eprintln!("Retained array artifacts: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn run(tool: &str, args: &[&Path]) {
    let output = Command::new(tool).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
fn encoded_arrays(program: &ir::Program, read_only: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    for array in program.arrays.iter().filter(|a| a.read_only == read_only) {
        for value in &array.values {
            bytes.push(*value as u8);
            if array.element_type.bits() == 16 {
                bytes.push((value >> 8) as u8);
            }
        }
    }
    bytes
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
struct Image {
    program: ir::Program,
    cpu: Cpu,
    labels: HashMap<String, u16>,
    stats: HashMap<String, mos6502::FunctionStats>,
    initial_data: Vec<u8>,
    observed: HashMap<String, Observed>,
    mode: String,
    code_bytes: usize,
}
impl Image {
    fn build(
        workspace: &Workspace,
        source: &str,
        mode: &str,
        optimize: bool,
        assembly_opt: bool,
        hand: bool,
    ) -> Self {
        Self::build_with_refs(
            workspace,
            source,
            mode,
            optimize,
            assembly_opt,
            if hand { HAND } else { "" },
            if hand { 78 } else { 0 },
        )
    }
    fn build_with_refs(
        workspace: &Workspace,
        source: &str,
        mode: &str,
        optimize: bool,
        assembly_opt: bool,
        references: &str,
        hand_bytes: usize,
    ) -> Self {
        let program = compile(source, optimize).unwrap();
        let output = mos6502::emit_program_with_selection(
            &program,
            assembly_opt,
            if optimize {
                mos6502::SelectionPolicy::Best
            } else {
                mos6502::SelectionPolicy::Generic
            },
        )
        .unwrap();
        let expected_data = encoded_arrays(&program, false);
        let readonly = encoded_arrays(&program, true);
        assert_eq!(
            output.data_bytes as usize,
            expected_data.len() + readonly.len()
        );
        let mut source = output.assembly;
        source += references;
        let asm = workspace.file(&format!("{mode}.s"));
        let object = workspace.file(&format!("{mode}.o"));
        let binary = workspace.file(&format!("{mode}.bin"));
        let data = workspace.file(&format!("{mode}-data.bin"));
        let symbols = workspace.file(&format!("{mode}.lbl"));
        let config = workspace.file(&format!("{mode}.cfg"));
        fs::write(&asm, source).unwrap();
        fs::write(&config,format!("MEMORY {{ RAM: start=$8000, size=$7FFE, file=%O; VARS: start=$4000, size=$2000, file=\"{}\"; }}\nSEGMENTS {{ CODE: load=RAM, type=ro; RODATA: load=RAM, type=ro, optional=yes; DATA: load=VARS, type=rw, optional=yes; }}\n",data.display())).unwrap();
        run("ca65", &[Path::new("-g"), &asm, Path::new("-o"), &object]);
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
        let code = fs::read(binary).unwrap();
        let initial_data = fs::read(data).unwrap_or_default();
        assert_eq!(initial_data, expected_data, "{mode} initialized DATA bytes");
        let labels: HashMap<String, u16> = fs::read_to_string(symbols)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let p: Vec<_> = line.split_whitespace().collect();
                (p.len() == 3 && p[0] == "al").then(|| {
                    (
                        p[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(p[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let code_bytes = output
            .functions
            .iter()
            .map(|f| f.code_bytes as usize)
            .sum::<usize>();
        assert_eq!(
            code.len(),
            code_bytes + hand_bytes + readonly.len(),
            "{mode} linked code+RODATA size"
        );
        assert_eq!(
            &code[code_bytes + hand_bytes..],
            readonly,
            "{mode} RODATA byte order"
        );
        for (i, stats) in output.functions.iter().enumerate() {
            let start = usize::from(labels[&format!("_{}", stats.name)]);
            let end = output
                .functions
                .get(i + 1)
                .map_or(0x8000 + code_bytes, |next| {
                    usize::from(labels[&format!("_{}", next.name)])
                });
            assert_eq!(
                end - start,
                stats.code_bytes as usize,
                "{mode} {} linked code size",
                stats.name
            );
        }
        let mut cpu = Cpu::new(&code, 0x8000);
        if !initial_data.is_empty() {
            cpu.allow_user_memory(0x4000, initial_data.len()).unwrap();
        }
        Self {
            program,
            cpu,
            labels,
            initial_data,
            mode: mode.into(),
            code_bytes,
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
    fn check(&mut self, name: &str, args: &[u16], expected: u16, data: &[u8]) {
        let interpreted = cfg::execute_program(&self.program, name, args).unwrap();
        assert_eq!(
            interpreted.return_value, expected,
            "{} transformed {name}{args:?}",
            self.mode
        );
        assert!(interpreted.output.is_empty());
        self.cpu.memory[0x4000..0x4000 + self.initial_data.len()]
            .copy_from_slice(&self.initial_data);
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
            .unwrap_or_else(|e| panic!("{} {name}{args:?}: {e}", self.mode));
        assert_eq!(
            result.0 & function.return_type.mask(),
            expected,
            "{} native {name}{args:?}",
            self.mode
        );
        assert_eq!(
            &self.cpu.memory[0x4000..0x4000 + self.initial_data.len()],
            data,
            "{} full DATA snapshot {name}{args:?}",
            self.mode
        );
        if let Some(cycles) = self.stats[name].cycles {
            assert_eq!(self.cpu.last_cycles(), u64::from(cycles));
        }
        self.observed.get_mut(name).unwrap().record(&self.cpu);
    }
}

fn source() -> String {
    let mut source = String::from("#include <stdint.h>\n");
    let bytes = (0..300u16)
        .map(|i| ((i * 73 + 19) & 255).to_string())
        .collect::<Vec<_>>()
        .join(",");
    let words = (0..300u16)
        .map(|i| format!("{}u", word_value(i)))
        .collect::<Vec<_>>()
        .join(",");
    let signed = (0..300u16)
        .map(|i| {
            let value = signed_value(i);
            if value == i16::MIN {
                "(-32767-1)".to_owned()
            } else {
                value.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    source+=&format!("static const uint8_t byte_table[300]={{{bytes}}};\nstatic const uint16_t word_table[300]={{{words}}};\nstatic const int16_t signed_table[300]={{{signed}}};\n");
    source+="static const uint16_t initializer[2+4]={1+2,3*4,1u<<7,255u,0xff00u|0x5au,};\nuint8_t mutable_bytes[300]={3,5,7};\nuint16_t mutable_words[300]={0x1234u,0xffffu,0x8000u};\nuint8_t counter[1]={5};\nint16_t signed_mutable[4]={(-32767-1),-1,0,32767};\n";
    source += FUNCTIONS;
    source
}
fn word_value(index: u16) -> u16 {
    match index {
        0 => 0,
        1 => 65535,
        _ => index.wrapping_mul(257).wrapping_add(0x8001),
    }
}
fn signed_value(index: u16) -> i16 {
    match index {
        0 => -32768,
        1 => -1,
        2 => 0,
        3 => 32767,
        _ => index.wrapping_mul(509).wrapping_add(0x8000) as i16,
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
    for i in 0..300u16 {
        add("byte_lookup", &[i], (i * 73 + 19) & 255);
        add("word_lookup", &[i], word_value(i));
        add("signed_lookup", &[i], signed_value(i) as u16);
        add(
            "combined_lookup",
            &[i],
            word_value(i).wrapping_add((i * 73 + 19) & 255),
        );
        add("unused_read_keeps_index_effect", &[i], 6);
        add(
            "index_once",
            &[i, 0xfffdu16.wrapping_add(i)],
            6u16.wrapping_add(0xfffdu16.wrapping_add(i)),
        );
        for flag in [0, 1, 255] {
            add(
                "short_read",
                &[i, flag],
                if flag != 0 && word_value(i) != 0 {
                    word_value(i)
                } else {
                    7
                },
            );
            add(
                "short_store",
                &[i, flag],
                if flag != 0 && i == 0 { 7 } else { 0x1234 },
            );
        }
        add("short_signed_read", &[i, 1], word_value(i));
    }
    for (i, value) in [3, 12, 128, 255, 0xff5a, 0].into_iter().enumerate() {
        add("initializer_lookup", &[i as u16], value);
    }
    for index in [300, 32768, 65535] {
        add("short_read", &[index, 0], 7);
        add("short_store", &[index, 0], 0x1234);
        add("short_signed_read", &[index, 0], 7);
    }
    let indices = [0u16, 1, 2, 3, 126, 127, 128, 254, 255, 256, 257, 298, 299];
    let mut values = vec![
        0u16, 1, 127, 128, 255, 256, 257, 32767, 32768, 65534, 65535, 0x1234, 0xa55a,
    ];
    let mut state = 0x6502faceu32;
    for _ in 0..64 {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        values.push((state >> 8) as u16);
    }
    values.sort_unstable();
    values.dedup();
    for index in indices {
        let before_byte = match index {
            0 => 3,
            1 => 5,
            2 => 7,
            _ => 0,
        };
        let before_word = match index {
            0 => 0x1234,
            1 => 65535,
            2 => 0x8000,
            _ => 0,
        };
        for value in 0..=255u16 {
            add(
                "byte_transaction",
                &[index, 0xab00 | value],
                (before_byte << 8) | value,
            );
        }
        for &value in &values {
            add("word_transaction", &[index, value], before_word ^ value);
            add(
                "joint_transaction",
                &[index, value],
                word_value(index).wrapping_add(value & 255),
            );
            add(
                "nested_transaction",
                &[index, value],
                before_word
                    .wrapping_add(value)
                    .wrapping_add(value.wrapping_add(1)),
            );
        }
    }
    for (i, before) in [0x8000u16, 65535, 0, 32767].into_iter().enumerate() {
        for &value in &values {
            add("signed_transaction", &[i as u16, value], before ^ value);
        }
    }
    for start in [0u16, 1, 126, 127, 128, 254, 255, 256, 290, 299] {
        for count in 0..=9u16.min(300 - start) {
            let sum = (start..start + count).fold(0u16, |sum, i| sum.wrapping_add(word_value(i)));
            add("loop_transaction", &[start, count], sum);
        }
    }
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
        for (i, &value) in array.values.iter().enumerate().filter(|(_, v)| **v != 0) {
            let value = if array.element_type == ir::Type::I16 {
                (value as i16).to_string()
            } else {
                format!("{value}u")
            };
            driver += &format!("{}[{i}]={value};\n", array.name);
        }
    }
    driver+="}\nint main(int argc,char **argv){if(argc!=3)return 1;FILE *in=fopen(argv[1],\"rb\"),*out=fopen(argv[2],\"wb\");if(!in||!out)return 2;uint8_t record[5];while(fread(record,1,5,in)==5){uint16_t a=(uint16_t)(record[1]|((uint16_t)record[2]<<8)),b=(uint16_t)(record[3]|((uint16_t)record[4]<<8)),result=0;reset_arrays();switch(record[0]){\n";
    for (i, function) in original.functions.iter().enumerate() {
        let args = function
            .params
            .iter()
            .enumerate()
            .map(|(j, p)| {
                format!(
                    "({}){}",
                    match p.ty {
                        ir::Type::U8 => "uint8_t",
                        ir::Type::U16 => "uint16_t",
                        ir::Type::I16 => "int16_t",
                        _ => unreachable!(),
                    },
                    if j == 0 { "a" } else { "b" }
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        driver += &format!(
            "case {i}:result=(uint16_t){}({args});break;\n",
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
    let file = workspace.file("host.c");
    let input = workspace.file("host-input.bin");
    fs::write(&file, driver).unwrap();
    let mut records = Vec::with_capacity(cases.len() * 5);
    for case in cases {
        records.push(
            original
                .functions
                .iter()
                .position(|f| f.name == case.name)
                .unwrap() as u8,
        );
        records.extend(case.args.first().copied().unwrap_or(0).to_le_bytes());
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
                &file,
                Path::new("-o"),
                &executable,
            ],
        );
        run(executable.to_str().unwrap(), &[&input, &output]);
        let bytes = fs::read(output).unwrap();
        if let Some(expected) = &oracle {
            assert_eq!(&bytes, expected, "Clang/GNU C transaction snapshots");
        } else {
            oracle = Some(bytes);
        }
    }
    oracle.unwrap()
}

#[test]
fn native_array_transactions_match_clang_gnu_c_original_ir_and_hand_lookups() {
    let workspace = Workspace::new();
    let source = source();
    let original = parser::parse(&source).unwrap();
    let cases = cases();
    let host = host_oracle(&workspace, &source, &original, &cases);
    let data_size = encoded_arrays(&original, false).len();
    assert_eq!(host.len(), cases.len() * (2 + data_size));
    let mut images = vec![
        Image::build(&workspace, &source, "o0", false, false, true),
        Image::build(&workspace, &source, "o1_no_asm", true, false, false),
        Image::build(&workspace, &source, "o1", true, true, false),
    ];
    let mut hand: HashMap<&str, Observed> = ["byte_lookup", "word_lookup", "signed_lookup"]
        .into_iter()
        .map(|name| (name, Observed::default()))
        .collect();
    for (case, host) in cases.iter().zip(host.chunks_exact(2 + data_size)) {
        assert_eq!(
            u16::from_le_bytes([host[0], host[1]]),
            case.expected,
            "host {}{:?}",
            case.name,
            case.args
        );
        let interpreted = cfg::execute_program(&original, case.name, &case.args).unwrap();
        assert_eq!(
            interpreted.return_value, case.expected,
            "original {}{:?}",
            case.name, case.args
        );
        for image in &mut images {
            image.check(case.name, &case.args, case.expected, &host[2..]);
        }
        if let Some(measurement) = hand.get_mut(case.name) {
            let image = &mut images[0];
            let label = format!("_ref_{}", case.name);
            let end = format!("{label}_end");
            let bytes = if case.name == "byte_lookup" { 18 } else { 30 };
            assert_eq!(image.labels[&end] - image.labels[&label], bytes);
            let result = image
                .cpu
                .call_guarded(image.labels[&label], &case.args[0].to_le_bytes(), 2)
                .unwrap();
            assert_eq!(
                result.0
                    & if case.name == "byte_lookup" {
                        255
                    } else {
                        65535
                    },
                case.expected
            );
            let readonly_base = 0x8000 + image.code_bytes + 78;
            let table_base = readonly_base
                + if case.name == "word_lookup" {
                    300
                } else if case.name == "signed_lookup" {
                    900
                } else {
                    0
                };
            let crossing = case.name != "byte_lookup"
                && (table_base + usize::from(case.args[0]) * 2) & 255 == 255;
            assert_eq!(
                image.cpu.last_cycles(),
                if case.name == "byte_lookup" {
                    31
                } else {
                    59 + u64::from(crossing)
                }
            );
            measurement.record(&image.cpu);
        }
    }
    let mut csv = String::from(
        "kernel,mode,calls,code_bytes,cycles_min,cycles_max,scratch_reserved,scratch_written\n",
    );
    for name in ["byte_lookup", "word_lookup", "signed_lookup"] {
        let measured = &hand[name];
        csv += &format!(
            "{name},hand,{},{},{},{},2,{}\n",
            measured.calls,
            if name == "byte_lookup" { 18 } else { 30 },
            measured.min,
            measured.max,
            measured.scratch
        );
        for image in &images {
            let measured = &image.observed[name];
            let stats = &image.stats[name];
            // Preserve the O0 and no-assembly-optimization baselines. O1 now
            // matches these independent hand references; word reads allow
            // their actual extra indirect-Y page-cross cycle.
            let byte = name == "byte_lookup";
            let (bytes, cycles, scratch) = match (image.mode.as_str(), byte) {
                ("o0", true) => (49, 76, 7),
                ("o0", false) => (58, 94, 8),
                ("o1_no_asm", true) => (33, 52, 3),
                ("o1_no_asm", false) => (42, 70, 4),
                ("o1", true) => (18, 31, 2),
                ("o1", false) => (30, 60, 2),
                _ => unreachable!(),
            };
            assert!(
                stats.code_bytes <= bytes,
                "{name} {} code regression",
                image.mode
            );
            assert!(
                measured.max <= cycles,
                "{name} {} cycle regression",
                image.mode
            );
            assert!(
                stats.scratch_bytes <= scratch,
                "{name} {} scratch regression",
                image.mode
            );
            if image.mode == "o1" {
                assert_eq!(
                    (
                        stats.code_bytes,
                        measured.min,
                        stats.scratch_bytes,
                        measured.scratch
                    ),
                    if byte { (18, 31, 2, 2) } else { (30, 59, 2, 2) },
                    "{name} must retain the independent full-index hand cost"
                );
            }
            csv += &format!(
                "{name},{},{},{},{},{},{},{}\n",
                image.mode,
                measured.calls,
                stats.code_bytes,
                measured.min,
                measured.max,
                stats.scratch_bytes,
                measured.scratch
            );
        }
    }
    fs::write(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/array-costs.csv"),
        &csv,
    )
    .unwrap();
    let calls = cases.len() * images.len() + hand.values().map(|m| m.calls).sum::<usize>();
    eprintln!("{csv}Array transactions: {} original-defined cases, {calls} native executions, {} mutable bytes compared per call; both Clang and GNU C agree",cases.len(),data_size);
}

#[test]
fn readonly_constant_folding_and_unreachable_table_shaking_remove_storage() {
    let source="#include <stdint.h>\nstatic const uint16_t palette[4]={5,0x1234u,65535u};uint16_t f(void){return palette[1]+palette[3];}";
    let original = parser::parse(source).unwrap();
    assert_eq!(original.arrays[0].values, vec![5, 0x1234, 65535, 0]);
    let workspace = Workspace::new();
    for optimize in [false, true] {
        let mut image = Image::build(
            &workspace,
            source,
            if optimize { "folded" } else { "plain" },
            optimize,
            optimize,
            false,
        );
        assert_eq!(image.program.arrays.is_empty(), optimize);
        image.check("f", &[], 0x1234, &[]);
    }
    let source="#include <stdint.h>\nstatic const uint8_t live[3]={1,2,3};static const uint8_t dead[3]={4,5,6};uint8_t helper(uint8_t i){return dead[i];}int main(void){return live[1];}";
    let auto = compile(source, false).unwrap();
    assert_eq!(
        auto.arrays
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        vec!["live"]
    );
    let explicit = eightbit_c::compile_with_options(
        source,
        &CompileOptions {
            optimize: false,
            roots: Some(vec!["helper".into()]),
            debug_contracts: false,
        },
    )
    .unwrap();
    assert_eq!(
        explicit
            .arrays
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        vec!["dead"]
    );
    let all = eightbit_c::compile_with_options(
        source,
        &CompileOptions {
            optimize: false,
            roots: Some(vec![]),
            debug_contracts: false,
        },
    )
    .unwrap();
    assert_eq!(all.arrays.len(), 2);
    let source =
        "#include <stdint.h>\nuint16_t unused[4];uint16_t f(void){if(0){unused[1]=2;}return 9;}";
    let mut image = Image::build(&workspace, source, "dead-store", true, true, false);
    assert!(image.program.arrays.is_empty());
    image.check("f", &[], 9, &[]);
    eprintln!("Array folding/shaking: 3 native executions");
}

#[test]
fn unsupported_or_invalid_array_declarations_and_uses_diagnose() {
    for source in [
        "uint8_t a[0];uint8_t f(void){return 0;}",
        "uint16_t a[32768];uint8_t f(void){return 0;}",
        "uint8_t a[-1];uint8_t f(void){return 0;}",
        "uint8_t a[]={1,2};uint8_t f(void){return 0;}",
        "uint8_t a[2][3];uint8_t f(void){return 0;}",
        "uint8_t a[2]={1,2,3};uint8_t f(void){return 0;}",
        "uint8_t f(void){uint8_t a[2];return 0;}",
        "const uint8_t a[2]={1,2};uint8_t f(void){a[0]=3;return 0;}",
        "const uint8_t a[2]={1,2};uint8_t f(void){if(0)a[0]=3;return 0;}",
        "uint8_t a[2];uint16_t f(void){return a;}",
        "uint8_t a[2];uint16_t f(void){return &a[0];}",
        "uint8_t a[2];uint8_t f(void){return a[2];}",
        "uint8_t a[2];uint8_t f(void){return a[-1];}",
        "uint8_t a[2];uint8_t f(void){uint8_t a=0;return a[0];}",
    ] {
        assert!(
            compile(&format!("#include <stdint.h>\n{source}"), true).is_err(),
            "{source}"
        );
    }
}

// Each reference uses the argument byte as Y. The word reference doubles a
// valid 0..127 element index once, then uses adjacent absolute bases with fixed Y.
// No table is assumed page aligned; both NMOS indexed-read penalties are counted.
const SHORT_HAND: &str = r#"
.segment "CODE"
.macro byte_reference entry, finish, table
    .export entry, finish
    .proc entry
        ldy $20
        lda table,y
        rts
    .endproc
finish:
.endmacro
.macro short_word_reference entry, finish, table
    .export entry, finish
    .proc entry
        lda $20
        asl a
        tay
        lda table,y
        ldx table+1,y
        rts
    .endproc
finish:
.endmacro
byte_reference _short_short_byte_param, _short_short_byte_param_end, __eightbit_array_0
byte_reference _short_short_byte_peer, _short_short_byte_peer_end, __eightbit_array_8
short_word_reference _short_sized_word_lookup, _short_sized_word_lookup_end, __eightbit_array_10
short_word_reference _short_sized_word_peer, _short_sized_word_peer_end, __eightbit_array_12
"#;

const INDEX_FUNCTIONS: &str = r#"
uint8_t short_byte_param(uint8_t index) {return byte_table[index];}
uint8_t short_byte_peer(uint8_t index) {return byte_peer[index];}
uint8_t sized_byte_lookup(uint16_t index) {return byte_small[index];}
uint16_t sized_word_lookup(uint16_t index) {return word_small[index];}
uint16_t sized_word_peer(uint16_t index) {return word_peer[index];}
uint8_t padding_lookup(uint8_t index) {return layout_pad[index];}
uint16_t large_word_byte_index(uint8_t index) {return word_table[index];}
uint16_t byte_guard(uint16_t index) {
    if(index<256u) {return byte_small[index];}
    return index;
}
uint16_t word_guard(uint16_t index) {
    if(index<128u) {return word_small[index];}
    return index;
}
uint16_t mask_word(uint16_t whole) {return word_table[whole&127u]^whole;}
uint16_t cast_word(uint16_t whole) {return word_table[(uint8_t)whole]^whole;}
uint16_t mask_byte(uint16_t whole) {return byte_table[whole&255u]^whole;}
uint16_t promoted_sum(uint8_t a,uint8_t b) {return byte_table[a+b];}
uint8_t masked_sum(uint8_t a,uint8_t b) {return byte_table[(a+b)&255u];}
uint16_t byte_index_store(uint8_t index,uint16_t value) {
    uint8_t before=mutable_bytes[index]; mutable_bytes[index]=value;
    return ((uint16_t)before<<8)|mutable_bytes[index];
}
uint16_t small_byte_store(uint16_t index,uint16_t value) {
    uint8_t before=mutable_byte_small[index]; mutable_byte_small[index]=value;
    return ((uint16_t)before<<8)|mutable_byte_small[index];
}
uint16_t small_word_store(uint16_t index,uint16_t value) {
    uint16_t before=mutable_word_small[index]; mutable_word_small[index]=value;
    return before^mutable_word_small[index];
}
uint16_t small_write(uint16_t index,uint16_t value) {
    mutable_word_small[index]=value;return mutable_word_small[index];
}
uint16_t nested_mask_store(uint16_t whole,uint16_t value) {
    uint16_t before=mutable_word_small[whole&127u];
    uint16_t readback=small_write(whole&127u,value);
    return before^readback^whole;
}
"#;

fn index_source() -> String {
    let mut source = source();
    let bytes = (0..300u16)
        .map(|i| ((i * 29 + 173) & 255).to_string())
        .collect::<Vec<_>>()
        .join(",");
    source += &format!("\nstatic const uint8_t byte_peer[300]={{{bytes}}};\n");
    let bytes = (0..256u16)
        .map(|i| ((i * 37 + 101) & 255).to_string())
        .collect::<Vec<_>>()
        .join(",");
    source += &format!("static const uint8_t byte_small[256]={{{bytes}}};\n");
    let words = (0..128u16)
        .map(|i| format!("{}u", i.wrapping_mul(521).wrapping_add(0xa001)))
        .collect::<Vec<_>>()
        .join(",");
    source += &format!("static const uint16_t word_small[128]={{{words}}};\n");
    // Dynamic lookup keeps this three-byte spacer live. The paired word bases
    // differ by 259, so at least one incurs both read penalties at index 127.
    source += "static const uint8_t layout_pad[3]={7,8,9};\n";
    let words = (0..128u16)
        .map(|i| format!("{}u", i.wrapping_mul(733).wrapping_add(0x4567)))
        .collect::<Vec<_>>()
        .join(",");
    source += &format!("static const uint16_t word_peer[128]={{{words}}};\n");
    source += "uint8_t mutable_byte_small[256]={9,8,7};\nuint16_t mutable_word_small[128]={0x1234u,0xabcdu};\n";
    source += INDEX_FUNCTIONS;
    source
}

fn index_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    let mut add = |name, args: &[u16], expected| {
        cases.push(Case {
            name,
            args: args.to_vec(),
            expected,
        })
    };
    let replacements = [0u16, 1, 255, 256, 32768, 65535, 0xa55a];
    for index in 0..256u16 {
        add("short_byte_param", &[index], (index * 73 + 19) & 255);
        add("short_byte_peer", &[index], (index * 29 + 173) & 255);
        add("sized_byte_lookup", &[index], (index * 37 + 101) & 255);
        add("large_word_byte_index", &[index], word_value(index));
        for value in replacements {
            let before = match index {
                0 => 3,
                1 => 5,
                2 => 7,
                _ => 0,
            };
            add(
                "byte_index_store",
                &[index, value],
                (before << 8) | (value & 255),
            );
            let before = match index {
                0 => 9,
                1 => 8,
                2 => 7,
                _ => 0,
            };
            add(
                "small_byte_store",
                &[index, value],
                (before << 8) | (value & 255),
            );
        }
        for b in [0u16, 1, 127, 128, 255] {
            add(
                "masked_sum",
                &[index, b],
                (((index + b) & 255) * 73 + 19) & 255,
            );
            if index + b < 300 {
                add("promoted_sum", &[index, b], ((index + b) * 73 + 19) & 255);
            }
        }
    }
    for index in 0..128u16 {
        add(
            "sized_word_lookup",
            &[index],
            index.wrapping_mul(521).wrapping_add(0xa001),
        );
        add(
            "sized_word_peer",
            &[index],
            index.wrapping_mul(733).wrapping_add(0x4567),
        );
        for value in replacements {
            let before = match index {
                0 => 0x1234,
                1 => 0xabcd,
                _ => 0,
            };
            add("small_word_store", &[index, value], before ^ value);
        }
    }
    for index in 0..3u16 {
        add("padding_lookup", &[index], 7 + index);
    }
    let mut full_values = vec![
        0u16, 1, 2, 3, 126, 127, 128, 254, 255, 256, 257, 298, 299, 300, 511, 512, 32767, 32768,
        65534, 65535,
    ];
    full_values.extend((0..256u16).map(|i| 0xa500 | i));
    for whole in full_values {
        add(
            "byte_guard",
            &[whole],
            if whole < 256 {
                (whole * 37 + 101) & 255
            } else {
                whole
            },
        );
        add(
            "word_guard",
            &[whole],
            if whole < 128 {
                whole.wrapping_mul(521).wrapping_add(0xa001)
            } else {
                whole
            },
        );
        add("mask_word", &[whole], word_value(whole & 127) ^ whole);
        add("cast_word", &[whole], word_value(whole & 255) ^ whole);
        add(
            "mask_byte",
            &[whole],
            (((whole & 255) * 73 + 19) & 255) ^ whole,
        );
        for value in replacements {
            let before = match whole & 127 {
                0 => 0x1234,
                1 => 0xabcd,
                _ => 0,
            };
            add("nested_mask_store", &[whole, value], before ^ value ^ whole);
        }
    }
    cases
}

fn readonly_address(image: &Image, name: &str, reference_bytes: usize) -> usize {
    let mut address = 0x8000 + image.code_bytes + reference_bytes;
    for array in image.program.arrays.iter().filter(|a| a.read_only) {
        if array.name == name {
            return address;
        }
        address += array.values.len() * usize::from(array.element_type.bits() / 8);
    }
    panic!("missing readonly array {name}");
}

#[test]
fn bounded_indexes_cross_pages_without_narrowing_other_full_word_uses() {
    let workspace = Workspace::new();
    let source = index_source();
    let original = parser::parse(&source).unwrap();
    let cases = index_cases();
    let host = host_oracle(&workspace, &source, &original, &cases);
    let data_size = encoded_arrays(&original, false).len();
    assert_eq!(host.len(), cases.len() * (2 + data_size));
    let mut images = vec![
        Image::build_with_refs(
            &workspace, &source, "o0-index", false, false, SHORT_HAND, 34,
        ),
        Image::build(&workspace, &source, "o1-index-no-asm", true, false, false),
        Image::build(&workspace, &source, "o1-index", true, true, false),
    ];
    let specifications = [
        ("short_byte_param", "byte_table", false),
        ("short_byte_peer", "byte_peer", false),
        ("sized_word_lookup", "word_small", true),
        ("sized_word_peer", "word_peer", true),
    ];
    let mut hand: HashMap<&str, Observed> = specifications
        .iter()
        .map(|(name, _, _)| (*name, Observed::default()))
        .collect();
    for (case, host) in cases.iter().zip(host.chunks_exact(2 + data_size)) {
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
        for image in &mut images {
            image.check(case.name, &case.args, case.expected, &host[2..]);
        }
        if let Some((_, array, word)) = specifications
            .iter()
            .find(|(name, _, _)| *name == case.name)
        {
            let image = &mut images[0];
            let label = format!("_short_{}", case.name);
            let end = format!("{label}_end");
            assert_eq!(
                image.labels[&end] - image.labels[&label],
                if *word { 11 } else { 6 }
            );
            let index = case.args[0];
            let base = readonly_address(image, array, 34);
            let result = image
                .cpu
                .call_guarded(image.labels[&label], &index.to_le_bytes(), 0)
                .unwrap();
            assert_eq!(result.0 & if *word { 65535 } else { 255 }, case.expected);
            let offset = usize::from(index) * if *word { 2 } else { 1 };
            let crossing = u64::from((base & 255) + offset > 255)
                + u64::from(*word && ((base + 1) & 255) + offset > 255);
            assert_eq!(
                image.cpu.last_cycles(),
                if *word { 21 } else { 13 } + crossing
            );
            hand.get_mut(case.name).unwrap().record(&image.cpu);
        }
    }
    assert!(
        specifications
            .iter()
            .any(|(name, _, word)| !*word && hand[name].max == 14),
        "byte fixture must cross a page"
    );
    assert!(
        specifications
            .iter()
            .any(|(name, _, word)| *word && hand[name].max == 23),
        "word fixture must incur both page crossings"
    );
    let optimized = &images[2];
    assert!(specifications
        .iter()
        .any(|(name, _, word)| !*word && optimized.observed[*name].max == 14));
    assert!(specifications
        .iter()
        .any(|(name, _, word)| *word && optimized.observed[*name].max == 23));
    let mut csv = String::from(
        "kernel,mode,calls,code_bytes,cycles_min,cycles_max,scratch_reserved,scratch_written\n",
    );
    for (name, _, word) in specifications {
        let observed = &hand[name];
        csv += &format!(
            "{name},hand,{},{},{},{},0,{}\n",
            observed.calls,
            if word { 11 } else { 6 },
            observed.min,
            observed.max,
            observed.scratch
        );
        for image in &images {
            let observed = &image.observed[name];
            let stats = &image.stats[name];
            if image.mode == "o1-index" {
                assert_eq!(
                    (
                        stats.code_bytes,
                        observed.min,
                        stats.scratch_bytes,
                        observed.scratch
                    ),
                    if word { (11, 21, 0, 0) } else { (6, 13, 0, 0) },
                    "{name} must retain the independent direct-index hand cost"
                );
                assert!(observed.max <= if word { 23 } else { 14 });
            }
            csv += &format!(
                "{name},{},{},{},{},{},{},{}\n",
                image.mode,
                observed.calls,
                stats.code_bytes,
                observed.min,
                observed.max,
                stats.scratch_bytes,
                observed.scratch
            );
        }
    }
    fs::write(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/array-index-costs.csv"),
        &csv,
    )
    .unwrap();
    let calls = cases.len() * images.len() + hand.values().map(|o| o.calls).sum::<usize>();
    eprintln!("{csv}Bounded array indexes: {} original-defined cases, {calls} native executions, {data_size} mutable bytes checked per call",cases.len());
}
