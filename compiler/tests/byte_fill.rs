//! Byte-fill idiom regression tests against Rust expectations, ordinary C,
//! and an independent same-ABI 6502 page loop.
mod support;
use eightbit_c::c99::{self, ir::*};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
#[derive(Clone)]
struct Abi {
    arguments: Vec<usize>,
    result: usize,
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    abi: HashMap<String, Abi>,
    directory: PathBuf,
}

fn compile(source: &str, optimized: bool, debug: bool) -> Result<Program, String> {
    c99::compile_with_options(source, &[], None, optimized, debug)
}
fn field(manifest: &str, name: &str) -> usize {
    manifest
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|value| value.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
impl Native {
    fn new(source: &str, optimized: bool, debug: bool) -> Self {
        Self::program(compile(source, optimized, debug).unwrap(), "")
    }
    fn program(program: Program, extra: &str) -> Self {
        let assembly = c99::backend::emit(&program).unwrap();
        Self::assembly(program, assembly, extra)
    }
    fn assembly(program: Program, mut assembly: String, extra: &str) -> Self {
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(extra);
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "byte-fill-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&directory).unwrap();
        let abi = program
            .functions
            .iter()
            .map(|function| {
                (
                    function.name.clone(),
                    Abi {
                        arguments: function
                            .params
                            .iter()
                            .map(|&local| usize::from(function.locals[local].size))
                            .collect(),
                        result: function.return_type.map_or(0, |ty| usize::from(ty.size)),
                    },
                )
            })
            .collect();
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots)
            .unwrap_or_else(|error| panic!("{error}; artifacts {}", directory.display()));
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let symbols = fs::read_to_string(binary.with_extension("lbl"))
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
        let mut cpu = Cpu::new(&fs::read(&binary).unwrap(), origin as u16);
        cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        cpu.memory[0x200..origin].fill(0);
        let data = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        assert!(origin + fs::read(&binary).unwrap().len() < 0x8000);
        cpu.allow_user_memory(0x8000, 0x8000).unwrap();
        Self {
            cpu,
            symbols,
            abi,
            directory,
        }
    }
    fn execute(&mut self, entry: &str, abi_name: &str, args: &[u32]) -> Result<u32, String> {
        let abi = &self.abi[abi_name];
        assert_eq!(args.len(), abi.arguments.len());
        for (index, (&value, &width)) in args.iter().zip(&abi.arguments).enumerate() {
            let address = usize::from(self.symbols[&format!("{abi_name}__arg{index}")]);
            self.cpu.memory[address..address + width]
                .copy_from_slice(&value.to_le_bytes()[..width]);
        }
        self.cpu
            .call_with_limit(self.symbols[entry], &[], 10_000_000)?;
        let address = usize::from(self.symbols[&format!("{abi_name}__result")]);
        let mut bytes = [0; 4];
        bytes[..abi.result].copy_from_slice(&self.cpu.memory[address..address + abi.result]);
        Ok(u32::from_le_bytes(bytes))
    }
    fn call(&mut self, name: &str, args: &[u32]) -> u32 {
        self.execute(name, name, args)
            .unwrap_or_else(|error| panic!("{name}({args:?}): {error}"))
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Retained byte-fill artifacts: {}", self.directory.display());
        } else {
            fs::remove_dir_all(&self.directory).unwrap();
        }
    }
}

const MEASURE: &str = r#"
#include <stdint.h>
void measure(uint8_t *p, uint8_t value, uint16_t count) {
    while (count != 0u) { *p++ = value; --count; }
}
"#;
const KERNELS: &str = r#"
#include <stdint.h>
uint16_t calls_seen;
void fill8(uint8_t *p, uint8_t value, uint8_t count) {
    while (count) { *p++ = value; --count; }
}
uint8_t *final_pointer(uint8_t *p, uint8_t value, uint16_t count) {
    while (count) { *p++ = value; --count; }
    return p;
}
uint16_t final_count(uint8_t *p, uint8_t value, uint16_t count) {
    while (count != 0u) { *p++ = value; --count; }
    return count;
}
uint16_t post_decrement(uint8_t *p, uint8_t value, uint16_t count) {
    while (count--) *p++ = value;
    return count;
}
void index_fill(uint8_t *p, uint8_t value, uint16_t count) {
    uint16_t i;
    for (i=0u; i<count; ++i) p[i] = value;
}
void do_fill(uint8_t *p, uint8_t value, uint8_t count) {
    do { *p++ = value; --count; } while (count);
}
uint16_t escaped_count(uint16_t count) {
    uint8_t *p = (uint8_t *)&count;
    while (count) { *p++ = 1u; --count; }
    return count;
}
void changing_value(uint8_t *p, uint8_t value, uint16_t count) {
    while (count) { *p++ = value++; --count; }
}
void feedback(uint8_t *p, uint8_t *sample, uint16_t count) {
    while (count) { *p++ = (uint8_t)(*sample + 1u); --count; }
}
void volatile_fill(volatile uint8_t *p, uint8_t value, uint16_t count) {
    while (count) { *p++ = value; --count; }
}
void two_stores(uint8_t *p, uint8_t *q, uint16_t count) {
    while (count) { *p++ = 0x31u; *q++ = 0x72u; --count; }
}
static uint8_t next_byte(void) { ++calls_seen; return (uint8_t)calls_seen; }
void effectful(uint8_t *p, uint16_t count) {
    while (count) { *p++ = next_byte(); --count; }
}
void early_exit(uint8_t *p, uint8_t value, uint16_t count) {
    while (count) {
        if (*p == 0x42u) break;
        *p++ = value;
        --count;
    }
}
"#;
fn check_fill(
    native: &mut Native,
    entry: &str,
    abi: &str,
    pointer: u16,
    value: u8,
    count: u16,
) -> u32 {
    let mut expected = vec![0xa5; 0x8000];
    let start = usize::from(pointer) - 0x8000;
    expected[start..start + usize::from(count)].fill(value);
    native.cpu.memory[0x8000..].fill(0xa5);
    let result = native
        .execute(
            entry,
            abi,
            &[u32::from(pointer), u32::from(value), u32::from(count)],
        )
        .unwrap();
    assert_eq!(
        &native.cpu.memory[0x8000..],
        expected,
        "{entry}: p={pointer:04x} v={value} n={count}"
    );
    result
}
#[test]
fn native_fill_covers_counts_values_offsets_and_largest_valid_ram_extent() {
    let source = format!("{MEASURE}\n{KERNELS}");
    for optimized in [false, true] {
        let mut native = Native::new(&source, optimized, false);
        for count in 0u16..=1023 {
            let pointer = 0x8100 + (count % 256);
            check_fill(
                &mut native,
                "measure",
                "measure",
                pointer,
                (count ^ (count >> 8)) as u8,
                count,
            );
        }
        for value in 0u8..=255 {
            for count in [0u16, 1, 255, 256, 257] {
                for pointer in [0x8100, 0x81ff, 0xfeff] {
                    check_fill(&mut native, "measure", "measure", pointer, value, count);
                }
            }
            check_fill(
                &mut native,
                "fill8",
                "fill8",
                0x81ff,
                value,
                u16::from(value),
            );
        }
        for count in [2048, 4095, 4096, 8192, 16384, 32767, 32768] {
            check_fill(&mut native, "measure", "measure", 0x8000, 0x73, count);
        }
        // A complete 65535-byte write would overwrite code and stack on this
        // flat 64KiB target. Host tests cover it; native tests use valid RAM.
        check_fill(&mut native, "measure", "measure", 0xffff, 0x19, 1);
        assert_eq!(native.call("measure", &[0, 0xa5, 0]), 0);
    }
}
#[test]
fn loop_live_outs_and_nonmatching_loop_forms_preserve_c_semantics() {
    for optimized in [false, true] {
        let mut native = Native::new(KERNELS, optimized, false);
        for count in [0u16, 1, 2, 127, 254, 255, 256, 257, 511, 1024] {
            let end = check_fill(
                &mut native,
                "final_pointer",
                "final_pointer",
                0x81ff,
                0x38,
                count,
            );
            assert_eq!(end, 0x81ff + u32::from(count));
            assert_eq!(
                check_fill(
                    &mut native,
                    "final_count",
                    "final_count",
                    0x81ff,
                    0x62,
                    count
                ),
                0
            );
            assert_eq!(
                check_fill(
                    &mut native,
                    "post_decrement",
                    "post_decrement",
                    0x81ff,
                    0x73,
                    count
                ),
                65535
            );
            check_fill(&mut native, "index_fill", "index_fill", 0x81ff, 0x84, count);
        }
        for count in 0u16..=255 {
            let length = if count == 0 { 256 } else { count };
            native.cpu.memory[0x8000..].fill(0xa5);
            native.call("do_fill", &[0x81ff, 0x95, u32::from(count)]);
            assert!(native.cpu.memory[0x81ff..0x81ff + usize::from(length)]
                .iter()
                .all(|&v| v == 0x95));
            assert_eq!(native.cpu.memory[0x81fe], 0xa5);
            assert_eq!(native.cpu.memory[0x81ff + usize::from(length)], 0xa5);
            assert_eq!(native.call("escaped_count", &[u32::from(count)]), 0);
        }
    }
}
fn data_accesses(native: &Native) -> Vec<MemoryAccess> {
    native
        .cpu
        .memory_accesses()
        .iter()
        .filter(|access| match access {
            MemoryAccess::Read { address, .. } | MemoryAccess::Write { address, .. } => {
                *address >= 0x8000
            }
        })
        .cloned()
        .collect()
}
#[test]
fn wrapped_private_fixed_fills_write_exactly_once_in_ascending_order() {
    for count in [0u16, 1, 2, 3, 4, 7, 12, 28, 127, 128, 255, 256, 257, 768] {
        let source = format!(
            "#include <stdint.h>\n\
             static void paint(uint8_t color,uint8_t *p,uint16_t length){{\
                while(length){{*p++=color; --length;}}\
             }}\n\
             void draw(uint8_t *p,uint8_t color){{paint(color,p,{count}u);}}"
        );
        let p = c99::compile(&source, &[], &["draw".into()], true).unwrap();
        let mut native = Native::program(p, "");
        let start = 0x82fcu16;
        native.cpu.trace_user_memory(true);
        native.call("draw", &[u32::from(start), 0x69]);
        let expected = (0..count)
            .map(|i| MemoryAccess::Write {
                address: start + i,
                value: 0x69,
            })
            .collect::<Vec<_>>();
        assert_eq!(data_accesses(&native), expected, "count {count}");
        if (1..=256).contains(&count) {
            assert!(!native.symbols.contains_key("paint"));
            let text = fs::read_to_string(native.directory.join("program.asm")).unwrap();
            assert!(!text.contains("__eb_fill:"), "count {count}");
        }
    }
}

#[test]
fn direct_multi_page_fills_preserve_guards_and_exact_write_order() {
    for count in [
        31u16, 32, 33, 40, 120, 128, 248, 255, 256, 257, 258, 259, 384, 511, 512, 513, 768, 776,
        1023, 1024, 1025,
    ] {
        let source = format!(
            "#include <stdint.h>\n\
             uint8_t canvas[1040];\n\
             static void paint(uint8_t *p,uint16_t length,uint8_t color){{\
                while(length){{*p++=color; --length;}}\
             }}\n\
             void draw(uint8_t color){{paint(canvas+7u,{count}u,color);}}"
        );
        let program = c99::compile(&source, &[], &["draw".into()], true).unwrap();
        let mut native = Native::program(program, "");
        let text = fs::read_to_string(native.directory.join("program.asm")).unwrap();
        assert_eq!(text.contains("__eb_fill:"), count >= 1024, "count {count}");
        let base = native.symbols["canvas"];
        let range = base..base + 1040;
        native.cpu.memory[usize::from(base)..usize::from(base) + 1040].fill(0x31);
        native.cpu.trace_user_memory(true);
        native.call("draw", &[0x69]);
        if matches!(count, 128 | 256 | 512) {
            let cycles = native.cpu.last_cycles();
            assert!(
                cycles < u64::from(count) * 7,
                "{count}: {cycles} cycles\n{text}"
            );
        }
        let accesses = native
            .cpu
            .memory_accesses()
            .iter()
            .filter(|a| match a {
                MemoryAccess::Read { address, .. } | MemoryAccess::Write { address, .. } => {
                    range.contains(address)
                }
            })
            .cloned()
            .collect::<Vec<_>>();
        let expected = (0..count)
            .map(|i| MemoryAccess::Write {
                address: base + 7 + i,
                value: 0x69,
            })
            .collect::<Vec<_>>();
        assert_eq!(accesses, expected, "count {count}");
        assert_eq!(native.cpu.memory[usize::from(base + 6)], 0x31);
        assert_eq!(native.cpu.memory[usize::from(base + 7 + count)], 0x31);
    }
}

#[test]
fn aliases_changing_values_volatile_accesses_and_other_effects_keep_order() {
    for optimized in [false, true] {
        let mut native = Native::new(KERNELS, optimized, false);
        for count in [0u16, 1, 2, 17, 255, 256, 257] {
            native.cpu.memory[0x8000..].fill(0xa5);
            native.call("changing_value", &[0x81ff, 250, u32::from(count)]);
            for index in 0..usize::from(count) {
                assert_eq!(native.cpu.memory[0x81ff + index], (250 + index) as u8);
            }
            native.cpu.memory[0x8000..].fill(10);
            native.call("feedback", &[0x81ff, 0x81ff, u32::from(count)]);
            for index in 0..usize::from(count) {
                assert_eq!(
                    native.cpu.memory[0x81ff + index],
                    if index == 0 { 11 } else { 12 }
                );
            }
            let calls = usize::from(native.symbols["calls_seen"]);
            native.cpu.memory[calls..calls + 2].fill(0);
            native.call("effectful", &[0x81ff, u32::from(count)]);
            assert_eq!(
                u16::from_le_bytes(native.cpu.memory[calls..calls + 2].try_into().unwrap()),
                count
            );
            for index in 0..usize::from(count) {
                assert_eq!(native.cpu.memory[0x81ff + index], (index + 1) as u8);
            }
        }
        native.cpu.trace_user_memory(true);
        for count in 0u16..=17 {
            native.call("volatile_fill", &[0x81ff, 0x71, u32::from(count)]);
            let expected: Vec<_> = (0..count)
                .map(|i| MemoryAccess::Write {
                    address: 0x81ff + i,
                    value: 0x71,
                })
                .collect();
            assert_eq!(data_accesses(&native), expected);
            for offset in [0u16, 1, 16] {
                native.call(
                    "two_stores",
                    &[0x81ff, u32::from(0x81ff + offset), u32::from(count)],
                );
                let expected: Vec<_> = (0..count)
                    .flat_map(|i| {
                        [
                            MemoryAccess::Write {
                                address: 0x81ff + i,
                                value: 0x31,
                            },
                            MemoryAccess::Write {
                                address: 0x81ff + offset + i,
                                value: 0x72,
                            },
                        ]
                    })
                    .collect();
                assert_eq!(data_accesses(&native), expected);
            }
        }
        native.cpu.trace_user_memory(false);
        for stop in 0usize..=17 {
            native.cpu.memory[0x8000..].fill(0xa5);
            native.cpu.memory[0x81ff + stop] = 0x42;
            native.call("early_exit", &[0x81ff, 0x53, 17]);
            assert!(native.cpu.memory[0x81ff..0x81ff + stop]
                .iter()
                .all(|&v| v == 0x53));
            assert_eq!(native.cpu.memory[0x81ff + stop], 0x42);
            assert_eq!(native.cpu.memory[0x8200 + stop], 0xa5);
        }
    }
}
#[test]
fn page_fill_matches_handwritten_assembly_and_saved_compiler_costs() {
    let program = compile(MEASURE, true, false).unwrap();
    let mut current = Native::program(
        program.clone(),
        include_str!("fixtures/byte_fill_handwritten_6502.s"),
    );
    let mut baseline = std::env::var_os("EIGHTBIT_FILL_BASELINE_COMPILER").map(|baseline_path| {
        assert!(
            Path::new(&baseline_path).is_file(),
            "configured baseline is not a file"
        );
        let source = current.directory.join("measure.c");
        let output = current.directory.join("baseline.s");
        fs::write(&source, MEASURE).unwrap();
        let result = Command::new(&baseline_path)
            .arg("--whole-program")
            .arg(&source)
            .arg(&output)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        Native::assembly(program, fs::read_to_string(output).unwrap(), "")
    });
    let generated_bytes = current.symbols["generated_end"] - current.symbols["measure"];
    let hand_bytes = current.symbols["hand_fill_end"] - current.symbols["hand_fill"];
    let mut report = String::from("variant,count,code_bytes,cycles\n");
    for count in [0u16, 1, 255, 256, 257, 1024, 2016, 8192, 32768] {
        let pointer = if count == 32768 { 0x8000 } else { 0x8101 };
        check_fill(&mut current, "measure", "measure", pointer, 0x69, count);
        let generated = current.cpu.last_cycles();
        check_fill(&mut current, "hand_fill", "measure", pointer, 0x69, count);
        let hand = current.cpu.last_cycles();
        report.push_str(&format!("current,{count},{generated_bytes},{generated}\nhandwritten,{count},{hand_bytes},{hand}\n"));
        if let Some(baseline) = &mut baseline {
            check_fill(baseline, "measure", "measure", pointer, 0x69, count);
            let bytes = baseline.symbols["generated_end"] - baseline.symbols["measure"];
            report.push_str(&format!(
                "saved_baseline,{count},{bytes},{}\n",
                baseline.cpu.last_cycles()
            ));
            if count >= 255 {
                assert!(
                    generated < baseline.cpu.last_cycles(),
                    "fill must improve long loops"
                );
            }
        }
    }
    fs::write(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/byte-fill-costs.csv"),
        &report,
    )
    .unwrap();
    eprintln!("{report}");
}
#[test]
fn ordinary_clang_and_gcc_agree_with_independent_full_word_count_expectations() {
    let harness = r#"
#include <stdio.h>
static uint8_t data[65536];
int main(void) {
    static const uint16_t lengths[] = {0u,1u,2u,127u,255u,256u,257u,511u,1024u,32767u,32768u,65534u,65535u};
    uint8_t i, value;
    uint32_t j;
    for (i=0u; i<13u; ++i) {
        for (value=0u; value<3u; ++value) {
            uint8_t fill=(uint8_t)(value*127u);
            for (j=0u; j<65536u; ++j) data[j]=0xa5u;
            measure(data, fill, lengths[i]);
            if (fwrite(data,1u,sizeof data,stdout)!=sizeof data) return 2;
        }
    }
    return 0;
}
"#;
    let native = Native::new(MEASURE, true, false);
    let source = native.directory.join("host.c");
    fs::write(&source, format!("{MEASURE}\n{harness}")).unwrap();
    let mut expected = Vec::new();
    for length in [
        0usize, 1, 2, 127, 255, 256, 257, 511, 1024, 32767, 32768, 65534, 65535,
    ] {
        for value in [0u8, 127, 254] {
            expected.extend(std::iter::repeat_n(value, length));
            expected.extend(std::iter::repeat_n(0xa5, 65536 - length));
        }
    }
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|candidate| {
            Command::new(candidate)
                .arg("--version")
                .output()
                .is_ok_and(|version| {
                    version.status.success()
                        && !String::from_utf8_lossy(&version.stdout)
                            .to_lowercase()
                            .contains("clang")
                })
        })
        .expect("the independent host comparison requires GNU GCC alongside Clang");
    for compiler in ["clang", gcc] {
        let binary = native.directory.join(compiler);
        let compile = Command::new(compiler)
            .args([
                "-std=c99",
                "-O2",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-pedantic",
            ])
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let result = Command::new(binary).output().unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, expected, "{compiler}");
    }
}

#[test]
fn recognized_effects_are_typed_and_effectful_loop_variants_stay_general() {
    let program = compile(&format!("{MEASURE}\n{KERNELS}"), true, false).unwrap();
    for function in &program.functions {
        let fills: Vec<_> = function
            .instructions
            .iter()
            .filter(|inst| matches!(inst, Inst::Fill { .. }))
            .collect();
        let recognized = matches!(
            function.name.as_str(),
            "measure" | "fill8" | "final_pointer" | "final_count"
        );
        assert_eq!(
            fills.len(),
            usize::from(recognized),
            "{}: {:?}",
            function.name,
            function.instructions
        );
        for inst in fills {
            let Inst::Fill {
                address,
                value,
                count,
            } = inst
            else {
                unreachable!()
            };
            assert_eq!(function.values[*address], ValueType::WORD);
            assert_eq!(function.values[*value], ValueType::BYTE);
            assert_eq!(function.values[*count], ValueType::WORD);
        }
    }
    let raw = compile(MEASURE, false, false).unwrap();
    assert!(!raw
        .functions
        .iter()
        .flat_map(|f| &f.instructions)
        .any(|i| matches!(i, Inst::Fill { .. })));
}

#[test]
fn final_header_values_are_not_replaced_by_first_iteration_snapshots() {
    // Ordinary C usually reloads a local after the loop. This valid mutable IR
    // instead observes the final header evaluation directly, so replacing the
    // backedge with an exit jump would return the initial count/condition.
    for boolean in [false, true] {
        let function = Function {
            name: "header_liveout".into(),
            params: vec![0, 1],
            return_type: Some(if boolean {
                ValueType::BYTE
            } else {
                ValueType::WORD
            }),
            locals: vec![
                Local {
                    name: "p".into(),
                    size: 2,
                    alignment: 2,
                    volatile: false,
                },
                Local {
                    name: "n".into(),
                    size: 2,
                    alignment: 2,
                    volatile: false,
                },
            ],
            values: vec![
                ValueType::WORD,
                ValueType::WORD,
                ValueType::WORD,
                ValueType::BYTE,
                ValueType::WORD,
                ValueType::WORD,
                ValueType::WORD,
                ValueType::WORD,
                ValueType::BYTE,
            ],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Local(0),
                },
                Inst::Address {
                    dst: 1,
                    address: Address::Local(1),
                },
                Inst::Const { dst: 2, value: 1 },
                Inst::Const {
                    dst: 3,
                    value: 0x67,
                },
                Inst::Label(0),
                Inst::Load {
                    dst: 4,
                    address: 1,
                    volatile: false,
                },
                Inst::Cast {
                    dst: 8,
                    src: 4,
                    boolean: true,
                },
                Inst::Branch {
                    condition: 8,
                    yes: 1,
                    no: 2,
                },
                Inst::Label(1),
                Inst::Load {
                    dst: 5,
                    address: 0,
                    volatile: false,
                },
                Inst::Store {
                    address: 5,
                    src: 3,
                    volatile: false,
                },
                Inst::Binary {
                    dst: 6,
                    op: Binary::Add,
                    lhs: 5,
                    rhs: 2,
                },
                Inst::Store {
                    address: 0,
                    src: 6,
                    volatile: false,
                },
                Inst::Binary {
                    dst: 7,
                    op: Binary::Sub,
                    lhs: 4,
                    rhs: 2,
                },
                Inst::Store {
                    address: 1,
                    src: 7,
                    volatile: false,
                },
                Inst::Jump(0),
                Inst::Label(2),
                Inst::Return(Some(if boolean { 8 } else { 4 })),
            ],
        };
        for optimized in [false, true] {
            let mut program = Program {
                functions: vec![function.clone()],
                roots: vec!["header_liveout".into()],
                ..Program::default()
            };
            c99::verify::verify(&program).unwrap();
            if optimized {
                c99::opt::optimize(&mut program).unwrap();
            }
            assert!(!program.functions[0]
                .instructions
                .iter()
                .any(|inst| matches!(inst, Inst::Fill { .. })));
            let mut native = Native::program(program, "");
            for count in 0u16..=511 {
                native.cpu.memory[0x8100..0x8300].fill(0xa5);
                assert_eq!(
                    native.call("header_liveout", &[0x8100, u32::from(count)]),
                    0
                );
                assert!(native.cpu.memory[0x8100..0x8100 + usize::from(count)]
                    .iter()
                    .all(|&v| v == 0x67));
                assert_eq!(native.cpu.memory[0x8100 + usize::from(count)], 0xa5);
            }
        }
    }
}

#[test]
fn filling_memory_keeps_prior_snapshots_and_invalidates_later_load_facts() {
    let source = r#"
#include <stdint.h>
uint16_t remembered(uint8_t *p, uint16_t count) {
    uint8_t before=*p;
    uint8_t *start=p;
    while(count) { *p++=0x7eu; --count; }
    return (uint16_t)((uint16_t)before*256u + *start);
}
uint8_t initialized(uint8_t *p, uint16_t count) {
    uint8_t *start=p;
    *p=0x63u;
    while(count) { *p++=0x27u; --count; }
    return *start;
}
"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, optimized, false);
        for count in [0u16, 1, 255, 256, 257] {
            for value in 0u8..=255 {
                native.cpu.memory[0x81ff] = value;
                assert_eq!(
                    native.call("remembered", &[0x81ff, u32::from(count)]),
                    u32::from(value) * 256 + if count == 0 { u32::from(value) } else { 0x7e }
                );
                assert_eq!(
                    native.call("initialized", &[0x81ff, u32::from(count)]),
                    if count == 0 { 0x63 } else { 0x27 }
                );
            }
        }
    }
}

#[test]
fn fill_verifier_requires_word_address_count_and_a_defined_byte_value() {
    let program = compile(MEASURE, true, false).unwrap();
    let position = program.functions[0]
        .instructions
        .iter()
        .position(|inst| matches!(inst, Inst::Fill { .. }))
        .unwrap();
    let Inst::Fill {
        address,
        value,
        count,
    } = program.functions[0].instructions[position]
    else {
        unreachable!()
    };
    for invalid in [
        Inst::Fill {
            address: value,
            value,
            count,
        },
        Inst::Fill {
            address,
            value: count,
            count,
        },
        Inst::Fill {
            address,
            value,
            count: value,
        },
    ] {
        let mut bad = program.clone();
        bad.functions[0].instructions[position] = invalid;
        assert!(c99::verify::verify(&bad)
            .unwrap_err()
            .contains("fill requires"));
    }
    let mut bad = program;
    let undefined = bad.functions[0].values.len();
    bad.functions[0].values.push(ValueType::BYTE);
    bad.functions[0].instructions[position] = Inst::Fill {
        address,
        value: undefined,
        count,
    };
    assert!(c99::verify::verify(&bad).is_err());
}
