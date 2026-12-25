//! Bounded indexed addressing: native/host parity, alias fallbacks and page crossings.
mod support;
use eightbit_c::c99::{
    self,
    backend::EmitOptions,
    ir::{Object, Program},
};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
const BASE: usize = 0x9000;
const EXTENT: usize = 1024;

fn directory(kind: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "addressing-bounds-{}-{}-{kind}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&p).unwrap();
    p
}
fn run(command: &mut Command) -> Vec<u8> {
    let r = command.output().unwrap();
    assert!(
        r.status.success(),
        "{command:?}: {}\n{}",
        String::from_utf8_lossy(&r.stdout),
        String::from_utf8_lossy(&r.stderr)
    );
    r.stdout
}
fn field(s: &str, key: &str) -> usize {
    s.lines()
        .find_map(|s| {
            s.trim()
                .strip_prefix(&format!("\"{key}\": "))
                .map(|s| s.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    program: Program,
    assembly: String,
    code: usize,
}
impl Native {
    fn new(program: &Program, extra: &str) -> Self {
        let assembly = c99::backend::emit_with_options(program, EmitOptions::default()).unwrap();
        Self::link(program, assembly, extra)
    }
    fn link(program: &Program, assembly: String, extra: &str) -> Self {
        let linked = format!(
            "{assembly}\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n{extra}"
        );
        let dir = directory("native");
        let binary = dir.join("program.bin");
        c99::link::build(&linked, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let symbols: HashMap<String, u16> = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|s| {
                let w: Vec<_> = s.split_whitespace().collect();
                (w.len() == 3 && w[0] == "al").then(|| {
                    (
                        w[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(w[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let image = fs::read(binary).unwrap();
        assert!(origin + image.len() < BASE);
        let mut cpu = Cpu::new(&image, origin as u16);
        let end = field(&manifest, "bss_origin") + field(&manifest, "bss_bytes");
        // A flat all-scalar fixture can fit entirely in zero page.
        if end != 0x200 {
            cpu.allow_user_memory(0x200, end - 0x200).unwrap();
        }
        cpu.memory[0x200..end].fill(0);
        let data = fs::read(dir.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        cpu.allow_user_memory(BASE as u16, EXTENT).unwrap();
        let code = usize::from(symbols["generated_end"]) - origin;
        Self {
            cpu,
            symbols,
            program: program.clone(),
            assembly,
            code,
        }
    }
    fn call(&mut self, entry: &str, name: &str, args: &[u32]) -> u32 {
        let function = self
            .program
            .functions
            .iter()
            .find(|f| f.name == name)
            .unwrap();
        assert_eq!(function.params.len(), args.len());
        for (index, (&value, &local)) in args.iter().zip(&function.params).enumerate() {
            let at = usize::from(self.symbols[&format!("{name}__arg{index}")]);
            let size = usize::from(function.locals[local].size);
            self.cpu.memory[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
        self.cpu.call(self.symbols[entry], &[]).unwrap();
        let width = function.return_type.map_or(0, |t| usize::from(t.size));
        let at = usize::from(self.symbols[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..width].copy_from_slice(&self.cpu.memory[at..at + width]);
        u32::from_le_bytes(bytes)
    }
}

const SOURCE: &str = r#"
#include <stdint.h>
typedef struct { uint8_t low,high; } pair_t;
pair_t input[6],output[6];
volatile uint8_t watched;
uint8_t other;
uint8_t pair_copy(uint8_t index) { if(index>=6u)return 0u;output[index]=input[index];return 1u; }
uint16_t sum(uint8_t count) {
    uint8_t i; uint16_t result=0u;
    if(count>6u)count=6u;
    for(i=0u;i<count;++i) result=(uint16_t)(result+input[i].low+input[i].high);
    return result;
}
uint8_t ordinary(uint8_t index) {if(index>=6u)return 0xffu;return input[index].low;}
uint8_t observed(uint8_t index) {if(index>=6u)return 0xffu;return ((volatile uint8_t *)input)[(uint8_t)(index<<1)];}
uint8_t mutable_index(uint8_t index,uint8_t replacement,uint8_t mode) {
    uint8_t *where=mode!=0u?&index:&other;
    if(index>=6u)return 0xffu;
    *where=replacement;
    return input[index].low;
}
uint8_t observed_index(void) {if(watched>=6u)return 0xffu;return input[watched].low;}
"#;

fn padded_program(source: &str, padding: usize) -> Program {
    let mut program = c99::compile(source, &[], &[], true).unwrap();
    program.objects.insert(
        0,
        Object {
            placement: Default::default(),
            name: "test_padding".into(),
            data: vec![0; padding],
            relocations: vec![],
            read_only: false,
            alignment: 1,
        },
    );
    program
}
fn body<'a>(assembly: &'a str, name: &str) -> &'a str {
    assembly
        .split_once(&format!("__eb_fn_{name}:\n"))
        .unwrap()
        .1
        .split("__eb_fn_")
        .next()
        .unwrap()
}

#[test]
fn long_byte_loop_preserves_column_writes_and_the_exit_index() {
    // The body spans more than a relative branch, even with zero-page slots.
    let mut source = String::from(
        r#"
        #include <stdint.h>
        volatile uint8_t display[25];
        uint8_t send(uint8_t seed, uint8_t stop) {
            uint8_t i;
            for (i = 0; i < 17; ++i) {
                uint8_t value = seed + i;
    "#,
    );
    for column in 0..25 {
        source.push_str(&format!("display[{column}] = value ^ {column};\n"));
    }
    source.push_str("if (i == stop) break; } return seed ^ i; }");
    let program = c99::compile(&source, &[], &["send".into()], true).unwrap();
    let assembly =
        c99::backend::emit_flat_with_profile(&program, EmitOptions::default(), &Default::default())
            .unwrap();
    let mut image = Native::link(&program, assembly, "");
    let display = image.symbols["display"];
    image.cpu.trace_user_memory(true);
    for seed in [0u8, 1, 127, 240, 255] {
        for stop in (0..=17u8).chain([255]) {
            let actual = image.call("send", "send", &[seed.into(), stop.into()]);
            assert_eq!(actual, u32::from(seed ^ stop.min(17)));
            let expected: Vec<_> = (0..=stop.min(16))
                .flat_map(|i| {
                    (0..25u8).map(move |x| MemoryAccess::Write {
                        address: display + u16::from(x),
                        value: seed.wrapping_add(i) ^ x,
                    })
                })
                .collect();
            assert_eq!(image.cpu.memory_accesses(), expected);
        }
    }
}

#[test]
fn long_scans_keep_the_loop_guard_without_truncating_a_wide_record_offset() {
    let source = r#"
        #include <stdint.h>
        typedef struct { uint8_t a, b, c; } row;
        row records[87];
        uint8_t scan(void) {
            uint8_t i;
            for (i = 0; i < 86u; ++i)
                if (records[i].c) return i;
            return 255;
        }
        uint8_t wide(void) {
            uint8_t i;
            for (i = 0; i < 87u; ++i)
                if (records[i].c) return i;
            return 255;
        }
    "#;
    let program = c99::compile(source, &[], &[], true).unwrap();
    let mut native = Native::new(&program, "");
    assert!(body(&native.assembly, "scan").contains("__eb_obj_records+2+0,y"));
    assert!(!body(&native.assembly, "wide").contains("__eb_obj_records+2+0,y"));
    let base = usize::from(native.symbols["records"]);
    for i in 0..=87 {
        native.cpu.memory[base..base + 261].fill(0);
        if i < 87 {
            native.cpu.memory[base + 3 * i + 2] = 1;
        }
        for (entry, end) in [("scan", 86), ("wide", 87)] {
            let expected = if i < end { i as u32 } else { 255 };
            assert_eq!(native.call(entry, entry, &[]), expected);
        }
    }
}

#[test]
fn guarded_pairs_and_counted_loop_match_hosts_across_native_pages() {
    let mut expected = Vec::new();
    for padding in [238usize, 250] {
        let program = padded_program(SOURCE, padding);
        let mut native = Native::new(&program, "");
        let input = usize::from(native.symbols["input"]);
        let output = usize::from(native.symbols["output"]);
        assert!(
            [input & 255, output & 255].contains(&250),
            "layout {input:04x}/{output:04x}"
        );
        assert!(body(&native.assembly, "ordinary").contains("__eb_obj_input+0+0,y"));
        assert!(!body(&native.assembly, "observed").contains("__eb_obj_input+0+0,y"));
        assert!(!body(&native.assembly, "mutable_index").contains("__eb_obj_input+0+0,y"));
        assert!(!body(&native.assembly, "observed_index").contains("__eb_obj_input+0+0,y"));
        for seed in 0u32..256 {
            let initial: Vec<_> = (0..12u8)
                .map(|i| i.wrapping_mul(37).wrapping_add(seed as u8))
                .collect();
            native.cpu.memory[input..input + 12].copy_from_slice(&initial);
            for index in 0u32..256 {
                native.cpu.memory[output..output + 12].fill(0xa5);
                let valid = index < 6;
                let mut bytes = vec![0xa5; 12];
                if valid {
                    let at = index as usize * 2;
                    bytes[at..at + 2].copy_from_slice(&initial[at..at + 2]);
                }
                assert_eq!(
                    native.call("pair_copy", "pair_copy", &[index]),
                    u32::from(valid)
                );
                assert_eq!(&native.cpu.memory[output..output + 12], bytes);
                let sum: u16 = initial[..index.min(6) as usize * 2]
                    .iter()
                    .map(|&b| u16::from(b))
                    .sum();
                assert_eq!(native.call("sum", "sum", &[index]), u32::from(sum));
                if padding == 238 {
                    expected.push(u8::from(valid));
                    expected.extend(bytes);
                    expected.extend(sum.to_le_bytes());
                }
            }
            assert_eq!(&native.cpu.memory[input..input + 12], initial);
        }
        eprintln!(
            "bounded addressing layout input=${input:04x} output=${output:04x}: {} CODE bytes",
            native.code
        );
    }
    for actual in hosts(&format!(
        r#"{SOURCE}
#include <stdio.h>
int main(void) {{uint16_t seed,index,i,result;for(seed=0;seed<256u;++seed){{
 for(i=0;i<6u;++i){{input[i].low=(uint8_t)(i*74u+seed);input[i].high=(uint8_t)(i*74u+37u+seed);}}
 for(index=0;index<256u;++index){{for(i=0;i<6u;++i)output[i].low=output[i].high=0xa5u;
 putchar(pair_copy((uint8_t)index));for(i=0;i<6u;++i){{putchar(output[i].low);putchar(output[i].high);}}
 result=sum((uint8_t)index);putchar((uint8_t)result);putchar((uint8_t)(result>>8));}}
}}return 0;}}
"#
    )) {
        assert_eq!(actual, expected);
    }
}

#[test]
fn later_mutations_and_volatile_reloads_do_not_inherit_stale_guard_bounds() {
    let program = padded_program(SOURCE, 250);
    let mut native = Native::new(
        &program,
        include_str!("fixtures/addressing_bounds_handwritten_6502.s"),
    );
    native.cpu.trace_user_memory(true);
    let input = usize::from(native.symbols["input"]);
    let watched = native.symbols["watched"];
    let mut expected = Vec::new();
    for seed in [0u8, 1, 127, 255] {
        for i in 0..12 {
            native.cpu.memory[input + i] = (i as u8).wrapping_mul(37).wrapping_add(seed);
        }
        for index in 0u32..256 {
            for replacement in 0u32..6 {
                for mode in 0u32..2 {
                    let at = if mode == 0 { index } else { replacement };
                    let answer = if index < 6 {
                        native.cpu.memory[input + at as usize * 2]
                    } else {
                        255
                    };
                    assert_eq!(
                        native.call(
                            "mutable_index",
                            "mutable_index",
                            &[index, replacement, mode]
                        ),
                        u32::from(answer)
                    );
                    expected.push(answer);
                }
            }
            let answer = if index < 6 {
                native.cpu.memory[input + index as usize * 2]
            } else {
                255
            };
            for name in ["ordinary", "observed"] {
                assert_eq!(native.call(name, name, &[index]), u32::from(answer));
            }
            assert_eq!(
                native.call("hand_ordinary", "ordinary", &[index]),
                u32::from(answer)
            );
            native.cpu.memory[usize::from(watched)] = index as u8;
            assert_eq!(
                native.call("observed_index", "observed_index", &[]),
                u32::from(answer)
            );
            let accesses: Vec<_> = native
                .cpu
                .memory_accesses()
                .iter()
                .copied()
                .filter(|access| {
                    let at = match access {
                        MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. } => usize::from(*address),
                    };
                    at == usize::from(watched) || (input..input + 12).contains(&at)
                })
                .collect();
            let mut wanted = vec![MemoryAccess::Read {
                address: watched,
                value: index as u8,
            }];
            if index < 6 {
                wanted.extend([
                    MemoryAccess::Read {
                        address: watched,
                        value: index as u8,
                    },
                    MemoryAccess::Read {
                        address: (input + index as usize * 2) as u16,
                        value: answer,
                    },
                ]);
            }
            assert_eq!(accesses, wanted);
        }
    }
    assert_eq!(
        native.symbols["hand_ordinary_end"] - native.symbols["hand_ordinary"],
        22
    );
    for actual in hosts(&format!(
        r#"{SOURCE}
#include <stdio.h>
int main(void){{static const uint8_t seeds[4]={{0,1,127,255}};uint16_t index;uint8_t s,i,r,m;
for(s=0;s<4u;++s){{for(i=0;i<6u;++i){{input[i].low=(uint8_t)(i*74u+seeds[s]);input[i].high=(uint8_t)(i*74u+37u+seeds[s]);}}
for(index=0;index<256u;++index)for(r=0;r<6u;++r)for(m=0;m<2u;++m)putchar(mutable_index((uint8_t)index,r,m));}}
return 0;}}
"#
    )) {
        assert_eq!(actual, expected);
    }
}

const AFFINE_SOURCE: &str = r#"
uint8_t field_high(uint8_t index) {
    if(index>=6u)return 0xffu;
    return input[index].high;
}
uint8_t field_arithmetic(uint8_t index,uint8_t seed) {
    pair_t *p; uint8_t value;
    if(index>=6u)return 0xffu;
    p=&input[index];value=(uint8_t)(seed*3u);
    return (uint8_t)(p->high+value);
}
uint8_t field_reverse(uint8_t index) {
    uint8_t *p;
    if(index>=6u)return 0xffu;
    p=(uint8_t *)input+((uint16_t)index<<1)+2u;
    return *(p-1u);
}
uint8_t field_alias(uint8_t index,uint8_t value,uint8_t *alias,uint8_t mode) {
    pair_t *p;
    if(index>=6u)return 0xffu;
    p=&input[index];if(mode!=0u)*alias=value;
    return p->high;
}
uint8_t field_observed(uint8_t index) {
    volatile pair_t *p;
    if(index>=6u)return 0xffu;
    p=&input[index];return (uint8_t)(p->low+p->high);
}
uint8_t field_index;
uint8_t field_global(uint8_t replacement) {
    uint8_t old=field_index;pair_t *p;
    if(old>=6u)return 0xffu;
    p=&input[old];field_index=replacement;
    return p->high;
}
"#;

#[test]
fn affine_fields_match_handwritten_and_hosts_with_captured_indices_and_page_crossings() {
    let source = format!("{SOURCE}\n{AFFINE_SOURCE}");
    let mut expected = Vec::new();
    for padding in [238usize, 250] {
        let mut program = c99::compile(&source, &[], &[], true).unwrap();
        program.objects.insert(
            0,
            Object {
                placement: Default::default(),
                name: "affine_padding".into(),
                data: vec![0; padding],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            },
        );
        let mut native = Native::new(
            &program,
            include_str!("fixtures/addressing_fields_handwritten_6502.s"),
        );
        let input = usize::from(native.symbols["input"]);
        assert!(body(&native.assembly, "field_high").contains("__eb_obj_input+1+0,y"));
        assert!(!body(&native.assembly, "field_alias").contains("__eb_obj_input+1+0,y"));
        assert!(!body(&native.assembly, "field_observed").contains("__eb_obj_input+1+0,y"));
        for seed in 0u32..256 {
            for i in 0..12 {
                native.cpu.memory[input + i] = (i as u8).wrapping_mul(37).wrapping_add(seed as u8);
            }
            for index in 0u32..256 {
                let value = if index < 6 {
                    native.cpu.memory[input + index as usize * 2 + 1]
                } else {
                    255
                };
                for name in ["field_high", "field_reverse"] {
                    assert_eq!(native.call(name, name, &[index]), u32::from(value));
                }
                assert_eq!(
                    native.call("hand_field_high", "field_high", &[index]),
                    u32::from(value)
                );
                let arithmetic = if index < 6 {
                    value.wrapping_add((seed as u8).wrapping_mul(3))
                } else {
                    255
                };
                assert_eq!(
                    native.call("field_arithmetic", "field_arithmetic", &[index, seed]),
                    u32::from(arithmetic)
                );
                if padding == 238 {
                    expected.extend([value, value, arithmetic]);
                }
            }
        }
        for index in 0u32..8 {
            for alias in 0..12 {
                for mode in 0u32..2 {
                    for value in [0u8, 1, 127, 255] {
                        native.cpu.memory[input..input + 12].fill(42);
                        let answer = if index >= 6 {
                            255
                        } else if mode != 0 && alias == index as usize * 2 + 1 {
                            value
                        } else {
                            42
                        };
                        assert_eq!(
                            native.call(
                                "field_alias",
                                "field_alias",
                                &[index, u32::from(value), (input + alias) as u32, mode]
                            ),
                            u32::from(answer)
                        );
                        assert_eq!(
                            native.cpu.memory[input + alias],
                            if index < 6 && mode != 0 { value } else { 42 }
                        );
                    }
                }
            }
        }
        let captured = usize::from(native.symbols["field_index"]);
        for index in 0u32..8 {
            for replacement in 0u32..256 {
                for i in 0..12 {
                    native.cpu.memory[input + i] = (i as u8).wrapping_mul(17);
                }
                native.cpu.memory[captured] = index as u8;
                let answer = if index < 6 {
                    native.cpu.memory[input + index as usize * 2 + 1]
                } else {
                    255
                };
                assert_eq!(
                    native.call("field_global", "field_global", &[replacement]),
                    u32::from(answer)
                );
                assert_eq!(
                    native.cpu.memory[captured],
                    if index < 6 {
                        replacement as u8
                    } else {
                        index as u8
                    }
                );
                if padding == 238 {
                    expected.extend([answer, native.cpu.memory[captured]]);
                }
            }
        }
        native.cpu.trace_user_memory(true);
        for index in 0u32..8 {
            native.cpu.memory[input..input + 12].fill(37);
            assert_eq!(
                native.call("field_observed", "field_observed", &[index]),
                if index < 6 { 74 } else { 255 }
            );
            let reads: Vec<_> = native
                .cpu
                .memory_accesses()
                .iter()
                .copied()
                .filter(|access| {
                    let at = match access {
                        MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. } => usize::from(*address),
                    };
                    (input..input + 12).contains(&at)
                })
                .collect();
            let wanted = if index < 6 {
                (0..2)
                    .map(|offset| MemoryAccess::Read {
                        address: (input + index as usize * 2 + offset) as u16,
                        value: 37,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            assert_eq!(reads, wanted);
        }
        assert_eq!(
            native.symbols["hand_field_high_end"] - native.symbols["hand_field_high"],
            22
        );
        eprintln!(
            "affine field layout input=${input:04x}: handwritten22 bytes; generated {} CODE bytes",
            native.code
        );
    }
    for actual in hosts(&format!(
        r#"{source}
#include <stdio.h>
int main(void){{uint16_t seed,index;uint8_t i;for(seed=0;seed<256u;++seed){{
for(i=0;i<6u;++i){{input[i].low=(uint8_t)(i*74u+seed);input[i].high=(uint8_t)(i*74u+37u+seed);}}
for(index=0;index<256u;++index){{putchar(field_high((uint8_t)index));putchar(field_reverse((uint8_t)index));putchar(field_arithmetic((uint8_t)index,(uint8_t)seed));}}}}
for(index=0;index<8u;++index)for(seed=0;seed<256u;++seed){{for(i=0;i<6u;++i){{input[i].low=(uint8_t)(i*34u);input[i].high=(uint8_t)(i*34u+17u);}}field_index=(uint8_t)index;putchar(field_global((uint8_t)seed));putchar(field_index);}}
return 0;}}
"#
    )) {
        assert_eq!(actual, expected);
    }
}
fn hosts(source: &str) -> Vec<Vec<u8>> {
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|c| {
            Command::new(c).arg("--version").output().is_ok_and(|r| {
                r.status.success()
                    && !String::from_utf8_lossy(&r.stdout)
                        .to_lowercase()
                        .contains("clang")
            })
        })
        .expect("independent addressing tests require GNU GCC and Clang");
    let dir = directory("host");
    let c = dir.join("program.c");
    fs::write(&c, source).unwrap();
    ["clang", gcc]
        .into_iter()
        .map(|compiler| {
            let out = dir.join(compiler);
            run(Command::new(compiler)
                .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
                .arg(&c)
                .arg("-o")
                .arg(&out));
            run(&mut Command::new(out))
        })
        .collect()
}

#[path = "support/record_scan.rs"]
mod record_scan;

#[test]
fn counted_record_scan_preserves_skips_reads_and_exit_index() {
    for (stride, source) in record_scan::cases() {
        let p = c99::compile(&source, &[], &["scan".into()], true).unwrap();
        let assembly =
            c99::backend::emit_flat_with_profile(&p, EmitOptions::default(), &Default::default())
                .unwrap();
        let mut image = Native::link(&p, assembly, "");
        let base = image.symbols["rows"];
        let start = usize::from(base);
        image.cpu.trace_user_memory(true);
        let clocks = record_scan::exercise(stride, |rows, stop, seed, expected, reads| {
            image.cpu.memory[start..start + rows.len()].copy_from_slice(rows);
            let value = image.call("scan", "scan", &[stop.into(), seed.into()]);
            assert_eq!(value, u32::from(expected));
            let accesses = image.cpu.memory_accesses();
            assert_eq!(accesses.len(), reads.len());
            for (&access, &offset) in accesses.iter().zip(reads) {
                assert_eq!(
                    access,
                    MemoryAccess::Read {
                        address: base + offset as u16,
                        value: rows[offset]
                    }
                );
            }
            image.cpu.last_cycles()
        });
        // Independent multiplies took 118 bytes and 3,792 clocks per complete scan.
        assert!(image.code <= 96 && clocks <= 1_100 * 65_536);
        println!(
            "NMOS record scan, stride {stride}, {} bytes, {clocks} clocks",
            image.code
        );
    }
}

#[path = "support/record_fields.rs"]
mod record_fields;

#[test]
fn record_offsets_can_wrap_only_after_the_last_access() {
    let source = include_str!("fixtures/record_step.c");
    for count in [2usize, 12, 13, 14, 26] {
        let source = source.replace("13", &count.to_string());
        let p = c99::compile(&source, &[], &["place".into()], true).unwrap();
        let assembly =
            c99::backend::emit_flat_with_profile(&p, EmitOptions::default(), &Default::default())
                .unwrap();
        let mut image = Native::link(&p, assembly, "");
        let start = usize::from(image.symbols["rows"]);
        let range = start..start + 21 * count;
        image.cpu.trace_user_memory(true);
        for seed in [0u8, 1, 13, 127, 128, 245, 255] {
            image.cpu.memory[range.clone()].fill(0xa5);
            let mut expected = vec![0xa5; range.len()];
            let mut writes = Vec::new();
            for i in 0..count {
                for (field, value) in [
                    (0, seed.wrapping_add(i as u8)),
                    (20, (i as u8).wrapping_sub(seed)),
                ] {
                    let at = 21 * i + field;
                    expected[at] = value;
                    writes.push(MemoryAccess::Write {
                        address: (start + at) as u16,
                        value,
                    });
                }
            }
            assert_eq!(image.call("place", "place", &[seed.into()]), count as u32);
            assert_eq!(&image.cpu.memory[range.clone()], expected);
            assert_eq!(image.cpu.memory_accesses(), writes.as_slice());
        }
    }
}

#[test]
fn scaled_subscript_can_serve_two_updates_without_reordering_memory() {
    let p = c99::compile(record_fields::SOURCE, &[], &["bench".into()], true).unwrap();
    let assembly =
        c99::backend::emit_flat_with_profile(&p, EmitOptions::default(), &Default::default())
            .unwrap();
    let mut image = Native::link(&p, assembly, "");
    let start = usize::from(image.symbols["rows"]);
    let range = start..start + record_fields::BYTES;
    image.cpu.trace_user_memory(true);
    let clocks = record_fields::exercise(|i, rows, expected, offsets| {
        image.cpu.memory[range.clone()].copy_from_slice(rows);
        image.call("bench", "bench", &[i.into()]);
        assert_eq!(&image.cpu.memory[range.clone()], expected);
        let accesses = image.cpu.memory_accesses();
        assert_eq!(accesses.len(), offsets.len());
        for (n, (&access, &offset)) in accesses.iter().zip(offsets).enumerate() {
            let address = (start + offset) as u16;
            let expected = if n % 3 == 2 {
                MemoryAccess::Write {
                    address,
                    value: expected[offset],
                }
            } else {
                MemoryAccess::Read {
                    address,
                    value: rows[offset],
                }
            };
            assert_eq!(access, expected);
        }
        image.cpu.last_cycles()
    });
    // Separate scaled products took 107 bytes and 173 clocks per update.
    assert!(image.code <= 60 && clocks <= 92 * 256);
    println!("NMOS record fields: {} bytes, {clocks} clocks", image.code);
}

#[path = "support/byte_distance.rs"]
mod byte_distance;

#[test]
fn unsigned_distance_uses_one_subtraction_for_both_orders() {
    let roots = &byte_distance::NAMES.map(String::from);
    let p = c99::compile(byte_distance::SOURCE, &[], roots, true).unwrap();
    let mut image = Native::new(&p, "");
    for name in byte_distance::NAMES {
        byte_distance::exercise(name, |a, b| image.call(name, name, &[a, b]));
    }
    assert_eq!(
        image.assembly.matches("    sbc ").count(),
        byte_distance::NAMES.len()
    );
    assert!(image.code <= 60, "{} bytes", image.code);
}

#[test]
fn clamped_differences_preserve_equality_and_borrow() {
    let roots = &byte_distance::CLAMPED.map(String::from);
    let p = c99::compile(byte_distance::SOURCE, &[], roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let mut clocks = 0;
        for name in byte_distance::CLAMPED {
            byte_distance::exercise(name, |a, b| {
                let result = image.call(name, name, &[a, b]);
                clocks += image.cpu.last_cycles();
                result
            });
        }
        println!(
            "6502 clamped flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat {
            (55, 5_800_000)
        } else {
            (67, 6_600_000)
        };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/parallel_search.rs"]
mod parallel_search;

#[test]
fn parallel_arrays_retry_duplicate_keys_without_extra_reads() {
    let p = c99::compile(parallel_search::SOURCE, &[], &["run".into()], true).unwrap();
    let assembly =
        c99::backend::emit_flat_with_profile(&p, EmitOptions::default(), &Default::default())
            .unwrap();
    let mut image = Native::link(&p, assembly, "");
    let rows = parallel_search::data();
    let start = usize::from(image.symbols["data"]);
    let result = usize::from(image.symbols["result"]);
    image.cpu.memory[start..start + rows.len()].copy_from_slice(&rows);
    image.cpu.trace_user_memory(true);
    let (clocks, peak) = parallel_search::exercise(|key, value, expected, reads| {
        image.call("run", "run", &[key.into(), value.into()]);
        assert_eq!(image.cpu.memory[result], expected);
        let accesses = image.cpu.memory_accesses();
        assert_eq!(accesses.len(), reads.len() + 1);
        for (&access, &offset) in accesses.iter().zip(reads) {
            assert_eq!(
                access,
                MemoryAccess::Read {
                    address: (start + offset) as u16,
                    value: rows[offset]
                }
            );
        }
        assert_eq!(
            accesses[reads.len()],
            MemoryAccess::Write {
                address: result as u16,
                value: expected
            }
        );
        image.cpu.last_cycles()
    });
    // Before index promotion the rotated scan took 59 bytes, over
    // 37 million clocks for the sweep, and up to 613 for a single search.
    assert!(image.code <= 52 && clocks <= 32_000_000 && peak <= 525);
    println!(
        "NMOS parallel search: {} bytes, {clocks} clocks, peak {peak}",
        image.code
    );
}

#[path = "support/buffer_cursor.rs"]
mod buffer_cursor;

#[test]
fn buffer_cursor_recovers_each_offset_byte_after_relocation() {
    for (padding, roots) in buffer_cursor::LAYOUTS {
        let names: Vec<_> = roots.iter().map(|s| s.to_string()).collect();
        let p = c99::compile(buffer_cursor::SOURCE, &[], &names, true).unwrap();
        let assembly =
            c99::backend::emit_flat_with_profile(&p, EmitOptions::default(), &Default::default())
                .unwrap();
        let mut image = Native::link(&p, assembly, "");
        let base = image.symbols["buffer"];
        assert_eq!(base & 255, padding);
        image.cpu.trace_user_memory(true);
        let clocks = buffer_cursor::exercise(|start, value, writes| {
            image.call(
                "cursor_run",
                "cursor_run",
                &[start.into(), buffer_cursor::COUNT.into(), value.into()],
            );
            let accesses = image.cpu.memory_accesses();
            assert_eq!(accesses.len(), writes.len());
            for (&access, &(offset, value)) in accesses.iter().zip(writes) {
                assert_eq!(
                    access,
                    MemoryAccess::Write {
                        address: base + offset,
                        value
                    }
                );
            }
            image.cpu.last_cycles()
        });
        assert!(image.code <= 94 && clocks < 3_110_000);
        println!(
            "NMOS buffer at {base:#x}, {} bytes, {clocks} clocks",
            image.code
        );
    }
}

fn indirect_image(program: &Program, flat: bool) -> Native {
    let mut image = if flat {
        let assembly = c99::backend::emit_flat_with_profile(
            program,
            EmitOptions::default(),
            &Default::default(),
        )
        .unwrap();
        Native::link(program, assembly, "")
    } else {
        Native::new(program, "")
    };
    image.cpu.trace_user_memory(true);
    image
}

#[test]
fn a_carry_into_the_high_register_preserves_low_bits_wrap_and_zero_exit() {
    let source = r#"
#include <stdint.h>
static uint16_t advance(uint16_t base, uint8_t delta) {
    return base + (uint16_t)delta;
}
uint16_t entry(uint16_t base, uint8_t step) {
    uint16_t next = advance(base, step);
    if (!next) return advance(base, 0u);
    return next;
}
"#;
    let p = c99::compile(source, &[], &["entry".to_owned()], true).unwrap();
    let mut image = indirect_image(&p, true);
    assert!(
        image.assembly.contains("bcc ")
            && (image.assembly.contains("    iny") || image.assembly.contains("    inx")),
        "{}",
        image.assembly
    );
    for base in 0..=u16::MAX {
        for step in [1u8, 255] {
            let next = base.wrapping_add(u16::from(step));
            let result = image.call("entry", "entry", &[base.into(), step.into()]);
            assert_eq!(result, u32::from(if next == 0 { base } else { next }));
        }
    }
}

fn check_indirect_call(
    image: &mut Native,
    entry: &str,
    object: &str,
    argument: u8,
    data: &[u8],
    expected: &[(char, u16, u8)],
    result: u8,
) -> u64 {
    let base = image.symbols[object];
    image.cpu.memory[base as usize..][..data.len()].copy_from_slice(data);
    assert_eq!(
        image.call(entry, entry, &[argument.into()]),
        u32::from(result)
    );
    let accesses = image.cpu.memory_accesses().iter().filter_map(|&op| {
        let (kind, address, value) = match op {
            MemoryAccess::Read { address, value } => ('R', address, value),
            MemoryAccess::Write { address, value } => ('W', address, value),
        };
        (base..base + data.len() as u16)
            .contains(&address)
            .then(|| (kind, address - base, value))
    });
    assert_eq!(
        accesses.collect::<Vec<_>>(),
        expected,
        "{entry}({argument})"
    );
    image.cpu.last_cycles()
}

#[path = "support/task_selection.rs"]
mod task_selection;

#[test]
fn task_selection_preserves_record_reads_and_early_returns() {
    let p = c99::compile(task_selection::SOURCE, &[], &["run".into()], true).unwrap();
    let mut image = indirect_image(&p, true);
    image.cpu.memory[image.symbols["request"] as usize] = 2;
    let (clocks, peak) = task_selection::exercise(|tasks, reads, result| {
        check_indirect_call(&mut image, "run", "tasks", 1, tasks, reads, result)
    });
    println!(
        "NMOS task selector, {} bytes, {clocks} clocks, peak {peak}",
        image.code
    );
    assert!(image.code <= 140 && clocks <= 66_000_000 && peak <= 1_900);
}

#[path = "support/band_scan.rs"]
mod band_scan;

#[test]
fn guarded_search_and_count_preserve_ordered_indirect_reads() {
    let roots = ["find".into(), "count".into()];
    let p = c99::compile(band_scan::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let cycles = band_scan::exercise(|case| {
            image.cpu.memory[image.symbols["level"] as usize] = case.level;
            image.cpu.memory[image.symbols["tolerance"] as usize] = case.tolerance;
            check_indirect_call(
                &mut image,
                case.entry,
                "bands",
                case.sample,
                case.bands,
                case.reads,
                case.result,
            )
        });
        println!("NMOS bands flat {flat}, {} bytes {cycles:?}", image.code);
        // The guard may skip every record. Its shared pointer step must
        // still finish with one counter test in both frame layouts.
        let (bytes, find, count) = if flat {
            (163, 1_990_000, 4_530_000)
        } else {
            (212, 2_670_000, 6_050_000)
        };
        assert!(image.code <= bytes && cycles[0] <= find && cycles[1] <= count);
    }
}

#[path = "support/counter_scan.rs"]
mod counter_scan;

#[test]
fn counted_scan_preserves_wrapped_offsets_and_early_call_arguments() {
    let roots = ["scan".into(), "first".into()];
    let p = c99::compile(counter_scan::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let cycles = counter_scan::exercise(|entry, tag, data, reads, result| {
            check_indirect_call(&mut image, entry, "rows", tag, data, reads, result)
        });
        println!(
            "NMOS counter scan flat {flat}, {} bytes, {cycles:?} clocks",
            image.code
        );
        let (bytes, sweep, search) = if flat {
            (204, 435_000, 174_000)
        } else {
            (264, 630_000, 222_000)
        };
        assert!(image.code <= bytes && cycles[0] <= sweep && cycles[1] <= search);
    }
}

#[path = "support/branch_calls.rs"]
mod branch_calls;

#[test]
fn branch_calls_preserve_nested_argument_snapshots() {
    let p = c99::compile(branch_calls::SOURCE, &[], &["process".into()], true).unwrap();
    assert_eq!(p.functions.len(), 3);
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = branch_calls::exercise(|i, data, accesses, expected| {
            check_indirect_call(
                &mut image, "process", "samples", i, data, accesses, expected,
            )
        });
        println!(
            "6502 nested helpers flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (54, 17_000) } else { (64, 19_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/scaled_access.rs"]
mod scaled_access;

#[path = "support/byte_predicates.rs"]
mod byte_predicates;

#[path = "support/hot_leaf.rs"]
mod hot_leaf;

#[test]
fn register_returns_keep_order_overlap_and_live_values() {
    let source = r#"
#include <stdint.h>
uint16_t rotate_word(uint16_t word) {
    uint8_t n = 3;
    do {
        word = (uint16_t)((word << 1) | (word >> 15));
    } while (--n);
    return word;
}
uint16_t deliver(void) {
    *(volatile uint16_t *)0x9100u = rotate_word(*(volatile uint16_t *)0x90ffu);
    return 1u;
}
uint16_t repeat(void) {
    uint16_t pair = rotate_word(*(volatile uint16_t *)0x90ffu);
    *(volatile uint16_t *)0x9100u = pair;
    return pair;
}
uint16_t indirect(uint16_t address) {
    *(volatile uint16_t *)address = rotate_word(*(volatile uint16_t *)0x90ffu);
    return 2u;
}
uint16_t wrap(void) {
    *(volatile uint16_t *)0xffffu = rotate_word(*(volatile uint16_t *)0x90ffu);
    return 3u;
}
"#;
    let roots = ["deliver", "repeat", "indirect", "wrap"].map(String::from);
    let p = c99::compile(source, &[], &roots, true).unwrap();
    let mut image = Native::new(&p, "");
    let asm = &image.assembly;
    assert!(
        asm.contains("lda $90ff+0\n    ldx $90ff+1\n    jsr __eb_fn_rotate_word\n    sta $9100+0\n    stx $9100+1"),
        "{asm}"
    );
    assert!(asm.contains("sta $ffff+0\n    stx $0000"), "{asm}");
    image.cpu.trace_user_memory(true);
    for word in [0u16, 0x00ff, 0xff00, 0xa55a, 0xffff] {
        for (entry, destination, result) in [
            ("deliver", 0x9100, 1),
            ("repeat", 0x9100, u32::from(word.rotate_left(3))),
            ("indirect", 0x90fe, 2),
        ] {
            let [low, high] = word.to_le_bytes();
            image.cpu.memory[0x90ff..=0x9100].copy_from_slice(&[low, high]);
            let [first, second] = word.rotate_left(3).to_le_bytes();
            let arg = [u32::from(destination)];
            assert_eq!(
                image.call(entry, entry, if entry == "indirect" { &arg } else { &[] }),
                result
            );
            use MemoryAccess::{Read, Write};
            let io: Vec<_> = image
                .cpu
                .memory_accesses()
                .iter()
                .copied()
                .filter(|access| match access {
                    Read { address, .. } | Write { address, .. } => usize::from(*address) >= BASE,
                })
                .collect();
            assert_eq!(
                io.as_slice(),
                &[
                    Read {
                        address: 0x90ff,
                        value: low
                    },
                    Read {
                        address: 0x9100,
                        value: high
                    },
                    Write {
                        address: destination,
                        value: first
                    },
                    Write {
                        address: destination + 1,
                        value: second
                    },
                ]
            );
        }
    }
}

#[test]
fn hot_leaf_keeps_volatile_arguments_and_live_results() {
    let p = c99::compile(hot_leaf::SOURCE, &[], &["mix".into()], true).unwrap();
    let profile = eightbit_c::profile::Profile::from_source(hot_leaf::SOURCE, "6502", &p).unwrap();
    let options = EmitOptions {
        outline: true,
        ..Default::default()
    };
    let asm = c99::backend::emit_flat_with_profile(&p, options, &profile).unwrap();
    let mut image = Native::link(&p, asm, "");
    image.cpu.trace_user_memory(true);
    let clocks = hot_leaf::exercise(|key, data, accesses, result| {
        check_indirect_call(&mut image, "mix", "samples", key, data, accesses, result)
    });
    println!("6502 hot leaf, {} bytes, {clocks} clocks", image.code);
    assert!(image.code <= 33 && clocks <= 50_000);
}

#[test]
fn byte_predicates_use_the_bound_at_each_comparison() {
    let p = c99::compile(byte_predicates::SOURCE, &[], &["classify".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = byte_predicates::exercise(|raw, data, accesses, result| {
            check_indirect_call(
                &mut image, "classify", "samples", raw, data, accesses, result,
            )
        });
        println!(
            "6502 predicates flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (154, 225_000) } else { (160, 232_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/tally.rs"]
mod tally;

#[test]
fn descending_scan_preserves_calls_skips_and_early_returns() {
    let p = c99::compile(tally::SOURCE, &[], &tally::ENTRIES.map(String::from), true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = tally::exercise(|key, data, accesses, result| {
            check_indirect_call(&mut image, "tally", "samples", key, data, accesses, result)
        });
        println!(
            "6502 tally flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat {
            (70, 1_260_000)
        } else {
            (80, 1_360_000)
        };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/page_index.rs"]
mod page_index;

#[test]
fn aligned_numeric_reads_preserve_each_address_and_wrapping_index() {
    let source = r#"
        #include <stdint.h>
        uint8_t page(uint16_t base, uint8_t i) {
            const uint8_t *p = (const uint8_t *)(base & 0xff00u);
            return p[i];
        }
        uint8_t plain(uint16_t base, uint8_t i) {
            const uint8_t *p = (const uint8_t *)base;
            return p[i];
        }
        uint8_t scan(uint16_t base, uint8_t start) {
            const uint8_t *p = (const uint8_t *)(base & 0xff00u);
            uint8_t acc = 0;
            do { acc = (uint8_t)(acc + p[start]); ++start; } while (start != 0u);
            return acc;
        }
    "#;
    let p = c99::compile(
        source,
        &[],
        &["page".into(), "plain".into(), "scan".into()],
        true,
    )
    .unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let aligned = body(&image.assembly, "page");
        let plain = body(&image.assembly, "plain");
        assert!(!aligned.contains("adc "), "{aligned}");
        assert!(plain.contains("adc "), "{plain}");
        for i in 0..EXTENT {
            image.cpu.memory[BASE + i] = (i * 61 + (i >> 8) * 43 + 7) as u8;
        }
        for i in 0..=255u32 {
            for (entry, offset) in [("page", i), ("plain", 255 + i)] {
                let expected = image.cpu.memory[BASE + offset as usize];
                assert_eq!(
                    image.call(entry, entry, &[BASE as u32 + 255, i]),
                    u32::from(expected)
                );
                let reads = image
                    .cpu
                    .memory_accesses()
                    .iter()
                    .filter_map(|m| match m {
                        MemoryAccess::Read { address, .. } if *address >= BASE as u16 => {
                            Some(*address)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                assert_eq!(reads, [BASE as u16 + offset as u16]);
            }
            let sum = image.cpu.memory[BASE + i as usize..BASE + 256]
                .iter()
                .fold(0u8, |s, &b| s.wrapping_add(b));
            assert_eq!(
                image.call("scan", "scan", &[BASE as u32 + 7, i]),
                u32::from(sum)
            );
            let reads = image.cpu.memory_accesses().iter().filter_map(|m| match m {
                MemoryAccess::Read { address, .. } if *address >= BASE as u16 => Some(*address),
                _ => None,
            });
            assert!(reads.eq((BASE as u16 + i as u16)..(BASE as u16 + 256)));
        }
    }
}

#[test]
fn page_indices_preserve_carries_and_order_at_every_low_byte() {
    let p = c99::compile(page_index::SOURCE, &[], &["move_byte".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = page_index::exercise(|key, data, accesses, result| {
            check_indirect_call(
                &mut image,
                "move_byte",
                "buffer",
                key,
                data,
                accesses,
                result,
            )
        });
        println!(
            "6502 page_index flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (54, 22_100) } else { (60, 24_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn relocated_byte_results_keep_page_carries_and_the_original_sample() {
    let p = c99::compile(page_index::SOURCE, &[], &["transform".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = page_index::arithmetic(|key, data, accesses, result| {
            check_indirect_call(
                &mut image,
                "transform",
                "buffer",
                key,
                data,
                accesses,
                result,
            )
        });
        println!(
            "6502 page arithmetic flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (166, 68_000) } else { (184, 73_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn split_word_indices_only_for_bounded_ordinary_byte_accesses() {
    let source = r#"
        #include <stdint.h>
        uint8_t bytes[1024];
        uint16_t words[512];
        uint8_t bounded(uint16_t i) {
            if (i < 1024u) return bytes[i];
            return 0;
        }
        uint8_t unchecked(uint16_t i) { return bytes[i]; }
        uint8_t read_port(uint16_t i) {
            if (i < 1024u) return ((volatile uint8_t *)bytes)[i];
            return 0;
        }
        void write_port(uint16_t i) {
            if (i < 1024u) ((volatile uint8_t *)bytes)[i] = 9u;
        }
        uint16_t pair(uint16_t i) {
            if (i < 512u) return words[i];
            return 0;
        }
    "#;
    let p = padded_program(source, 251);
    let asm = c99::backend::emit(&p).unwrap();
    // A crossing with a nonzero Y can cause an extra read on NMOS.
    // A two-byte access starting at Y=255 would wrap its second index.
    let code = body(&asm, "bounded");
    // The base low byte can travel through A or X. The index low byte
    // belongs in Y and must not be added to the base a second time.
    assert!(code.contains("#<__eb_obj_bytes"), "{code}");
    assert!(!code.contains("adc #<__eb_obj_bytes"), "{code}");
    assert!(code.contains("adc #>__eb_obj_bytes"), "{code}");
    assert!(code.contains("lda (__eb_src),y"), "{code}");
    for entry in ["unchecked", "read_port", "write_port", "pair"] {
        let code = body(&asm, entry);
        assert!(code.contains("adc #<__eb_obj_"), "{code}");
        assert!(code.contains("ldy #0"), "{code}");
    }

    let mut image = Native::link(&p, asm, "");
    let base = usize::from(image.symbols["bytes"]);
    assert_eq!(base & 255, 251);
    // Make each page distinguishable even at the same low byte.
    let bytes = &mut image.cpu.memory[base..base + 1024];
    for (i, value) in bytes.iter_mut().enumerate() {
        *value = (i as u8) ^ ((i >> 8) as u8 * 67);
    }
    for i in 0..1024 {
        let expected = image.cpu.memory[base + i];
        assert_eq!(
            image.call("bounded", "bounded", &[i as u32]),
            u32::from(expected),
            "index {i}"
        );
    }
    for i in [1024, 1025, 32768, 65535] {
        assert_eq!(image.call("bounded", "bounded", &[i]), 0, "index {i}");
    }
}

#[path = "support/planes.rs"]
mod planes;

#[test]
fn shared_plane_indices_preserve_order_and_conditional_increments() {
    let p = c99::compile(planes::SOURCE, &[], &["adjust".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = planes::exercise(|amount, data, accesses, result| {
            check_indirect_call(
                &mut image, "adjust", "samples", amount, data, accesses, result,
            )
        });
        println!(
            "6502 planes flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (38, 688_000) } else { (43, 746_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/quantize.rs"]
mod quantize;

#[test]
fn conditional_destination_retains_bounded_index_across_the_join() {
    let p = c99::compile(quantize::SOURCE, &[], &["quantize".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = quantize::exercise(|pivot, data, accesses, result| {
            check_indirect_call(
                &mut image, "quantize", "samples", pivot, data, accesses, result,
            )
        });
        println!(
            "6502 quantize flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (44, 660_000) } else { (49, 710_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/strided_lookup.rs"]
mod strided_lookup;

#[test]
fn strided_lookup_preserves_each_record_access_and_the_exit_value() {
    let p = c99::compile(strided_lookup::SOURCE, &[], &["lookup".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = strided_lookup::exercise(|key, data, accesses, result| {
            check_indirect_call(&mut image, "lookup", "records", key, data, accesses, result)
        });
        println!(
            "6502 strided lookup flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (35, 285_000) } else { (40, 300_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/rounding.rs"]
mod rounding;

#[test]
fn shifted_sums_observe_the_carry_only_for_zero_extended_inputs() {
    #[path = "support/shifted_sum.rs"]
    mod shifted_sum;
    let entries = shifted_sum::NAMES.map(String::from);
    let p = c99::compile(shifted_sum::SOURCE, &[], &entries, true).unwrap();
    let mut image = indirect_image(&p, true);
    image.cpu.trace_user_memory(false);
    assert!(image.code <= 90, "{}", image.assembly);
    shifted_sum::exercise(|name, x, y| image.call(name, name, &[x, y]));
}

#[test]
fn rounded_shifts_preserve_ninth_bits_signedness_and_volatile_accesses() {
    let p = c99::compile(rounding::SOURCE, &[], &["rounding".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = rounding::exercise(|x, data, accesses, result| {
            check_indirect_call(&mut image, "rounding", "samples", x, data, accesses, result)
        });
        println!(
            "6502 rounding flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (245, 100_000) } else { (256, 103_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/masks.rs"]
mod masks;

#[test]
fn word_masks_retain_unsigned_and_signed_high_bytes() {
    let p = c99::compile(masks::SOURCE, &[], &["masks".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = masks::exercise(|x, data, accesses, result| {
            check_indirect_call(&mut image, "masks", "samples", x, data, accesses, result)
        });
        println!(
            "6502 masks flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (118, 52_000) } else { (140, 59_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/limits.rs"]
mod limits;

#[test]
fn selected_limits_keep_private_bounds_and_ordered_writes() {
    let p = c99::compile(limits::SOURCE, &[], &["classify".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = limits::exercise(|key, data, accesses, result| {
            check_indirect_call(
                &mut image, "classify", "samples", key, data, accesses, result,
            )
        });
        println!(
            "6502 limits flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat {
            (95, 5_800_000)
        } else {
            (106, 6_100_000)
        };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/row_walk.rs"]
mod row_walk;

#[test]
fn nested_row_walk_keeps_each_access_and_early_exit_across_pages() {
    let p = c99::compile(row_walk::SOURCE, &[], &["transform".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = row_walk::exercise(|stop, data, accesses, expected| {
            check_indirect_call(
                &mut image,
                "transform",
                "samples",
                stop,
                data,
                accesses,
                expected,
            )
        });
        println!(
            "NMOS row walk flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (60, 68_000) } else { (111, 204_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/bit_updates.rs"]
mod bit_updates;
#[path = "support/conditional_shift.rs"]
mod conditional_shift;

#[path = "support/paired_shift.rs"]
mod paired_shift;

#[test]
fn separate_unsigned_bytes_feed_carry_in_both_directions() {
    let entries = ["push_left".into(), "push_right".into()];
    let p = c99::compile(paired_shift::SOURCE, &[], &entries, true).unwrap();
    let mut image = Native::new(&p, "");
    for sequence in [
        "asl push_left__local1\n    rol push_left__local0",
        "lsr push_right__local0\n    ror push_right__local1",
    ] {
        assert!(image.assembly.contains(sequence), "{}", image.assembly);
    }
    paired_shift::exercise(|name, hi, lo| image.call(name, name, &[hi.into(), lo.into()]));
}

#[test]
fn bit_updates_preserve_sample_order_and_carry_across_bytes() {
    let roots = bit_updates::ROOTS.map(String::from);
    let p = c99::compile(bit_updates::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = bit_updates::compare_bits(|name, i, data, accesses, expected| {
            check_indirect_call(&mut image, name, "samples", i, data, accesses, expected)
        });
        image.cpu.trace_user_memory(false);
        let addresses = bit_updates::VARIABLES.map(|name| usize::from(image.symbols[name]));
        bit_updates::shifts(|name, x| {
            bit_updates::seed(&mut image.cpu.memory, addresses, x);
            image.call(name, name, &[]);
            bit_updates::result(&image.cpu.memory, addresses)
        });
        println!(
            "6502 bit updates flat {flat}, {} bytes, {clocks} pack clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (114, 475_000) } else { (122, 520_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn guarded_bytes_keep_every_input_and_test_read() {
    let roots = ["distance".to_owned(), "toggle".to_owned()];
    let p = c99::compile(scaled_access::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = scaled_access::guarded(|entry, i, data, accesses, expected| {
            check_indirect_call(&mut image, entry, "rows", i, data, accesses, expected)
        });
        println!(
            "6502 guarded bytes flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (35, 29_000) } else { (40, 32_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn computed_row_base_survives_indexed_loads_and_stores() {
    let roots = ["insert_row".to_owned(), "keep".to_owned()];
    let p = c99::compile(scaled_access::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        assert_eq!(image.symbols["rows"] & 255, 253);
        let clocks = scaled_access::insert_row(|i, data, accesses, expected| {
            check_indirect_call(
                &mut image,
                "insert_row",
                "rows",
                i,
                data,
                accesses,
                expected,
            )
        });
        println!(
            "6502 computed row flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (72, 200_000) } else { (96, 275_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn invariant_index_reuses_the_key_and_keeps_early_exits() {
    let roots = ["match_row".to_owned(), "keep".to_owned()];
    let p = c99::compile(scaled_access::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = scaled_access::match_row(
            scaled_access::Search::Cached,
            |i, data, accesses, expected| {
                check_indirect_call(&mut image, "match_row", "rows", i, data, accesses, expected)
            },
        );
        println!(
            "6502 invariant index flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (34, 340_000) } else { (39, 342_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn a_sentinel_at_entry_and_after_a_page_crossing_is_read_exactly_once() {
    let source = r#"
#include <stdint.h>
volatile uint8_t stream[256];
uint8_t scan(uint8_t start) {
    uint8_t count = 0;
    volatile uint8_t *p = &stream[start];
    while (*p != 0x71u) {
        ++p;
        ++count;
    }
    return count;
}
"#;
    let p = c99::compile(source, &[], &["scan".to_owned()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        for start in [0u8, 1, 126, 254, 255] {
            for end in start..=255u8 {
                let mut data = [0x2c; 256];
                data[usize::from(end)] = 0x71;
                let log: Vec<_> = (start..=end)
                    .map(|i| ('R', u16::from(i), data[usize::from(i)]))
                    .collect();
                check_indirect_call(
                    &mut image,
                    "scan",
                    "stream",
                    start,
                    &data,
                    &log,
                    end - start,
                );
            }
        }
    }
}

#[test]
fn a_zero_entry_skips_both_directions_and_all_nonzero_counts_wrap_exactly() {
    let source = r#"
#include <stdint.h>
uint8_t sink, step;
uint8_t walk_down(uint8_t count) {
    while (count != 0) {
        sink += step;
        --count;
    }
    return sink;
}
uint8_t walk_up(uint8_t count) {
    while (count != 0) {
        sink += step;
        ++count;
    }
    return sink;
}
"#;
    let names = ["walk_down", "walk_up"];
    let program = c99::compile(source, &[], &names.map(String::from), true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&program, flat);
        image.cpu.trace_user_memory(false);
        let sink = usize::from(image.symbols["sink"]);
        image.cpu.memory[usize::from(image.symbols["step"])] = 37;
        for name in names {
            for n in 0..=u8::MAX {
                image.cpu.memory[sink] = 91;
                let trips = if name == "walk_up" {
                    n.wrapping_neg()
                } else {
                    n
                };
                let expected = 91u8.wrapping_add(trips.wrapping_mul(37));
                assert_eq!(image.call(name, name, &[n.into()]), u32::from(expected));
                assert_eq!(image.cpu.memory[sink], expected);
            }
        }
    }
}

#[test]
fn volatile_search_reads_each_candidate_and_key_in_order() {
    let roots = [
        "match_row".to_owned(),
        "last_match".to_owned(),
        "keep".to_owned(),
    ];
    let p = c99::compile(scaled_access::OBSERVED_SEARCH, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        scaled_access::observed_searches(|name, i, data, reads, expected| {
            check_indirect_call(&mut image, name, "rows", i, data, reads, expected)
        });
    }
}

#[test]
fn countdown_at_sign_boundary_visits_each_byte_and_exits_with_zero() {
    let roots = ["cap_rows".to_owned(), "keep".to_owned()];
    let p = c99::compile(scaled_access::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = scaled_access::cap_rows(|i, data, accesses, expected| {
            check_indirect_call(&mut image, "cap_rows", "rows", i, data, accesses, expected)
        });
        println!(
            "6502 countdown flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (34, 26_000) } else { (39, 29_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn volatile_latch_preserves_loop_bounds_and_read_order() {
    let roots = ["capture".to_owned(), "keep".to_owned()];
    let p = c99::compile(scaled_access::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        assert_eq!(image.symbols["rows"] & 255, 253);
        let clocks = scaled_access::capture(|i, data, accesses, expected| {
            check_indirect_call(&mut image, "capture", "rows", i, data, accesses, expected)
        });
        println!(
            "6502 latch flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (37, 69_000) } else { (44, 78_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn competing_indices_preserve_every_iteration_and_exit() {
    let roots = ["last_match".to_owned(), "keep".to_owned()];
    let p = c99::compile(scaled_access::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        assert_eq!(image.symbols["rows"] & 255, 253);
        let clocks =
            scaled_access::last_match(scaled_access::Search::Cached, |i, data, reads, expected| {
                check_indirect_call(&mut image, "last_match", "rows", i, data, reads, expected)
            });
        println!(
            "6502 competing indices flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (45, 97_000) } else { (51, 102_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn indexed_operands_preserve_read_order_and_short_circuit_exits() {
    let roots = ["mix".to_owned(), "keep".to_owned()];
    let p = c99::compile(scaled_access::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        assert_eq!(image.symbols["rows"] & 255, 253);
        let clocks = scaled_access::mix(|i, data, reads, expected| {
            check_indirect_call(&mut image, "mix", "rows", i, data, reads, expected)
        });
        println!(
            "6502 indexed operands flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (104, 35_000) } else { (118, 38_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn constant_index_offsets_preserve_byte_wrap_and_page_carries() {
    let roots = scaled_access::BIASED
        .iter()
        .map(|&name| name.to_owned())
        .collect::<Vec<_>>();
    let p = c99::compile(scaled_access::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        assert_eq!(image.symbols["rows"] & 255, 253);
        let clocks = scaled_access::biased(|entry, i, data, accesses, result| {
            check_indirect_call(&mut image, entry, "rows", i, data, accesses, result)
        });
        println!(
            "6502 indexed offsets flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (46, 12_000) } else { (54, 13_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn scaled_field_gaps_preserve_writes_in_both_directions() {
    let p = c99::compile(
        scaled_access::SOURCE,
        &[],
        &["gaps".into(), "keep".into()],
        true,
    )
    .unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        assert_eq!(image.symbols["rows"] & 255, 253);
        let clocks = scaled_access::gaps(|i, data, expected, old| {
            check_indirect_call(&mut image, "gaps", "rows", i, data, expected, old)
        });
        println!(
            "NMOS scaled field gaps, flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        // With a full pointer these builds cost 52/64 bytes and 21,248/24,832 clocks.
        let (bytes, cycles) = if flat { (46, 20_000) } else { (51, 21_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[test]
fn scaled_access_preserves_field_order_across_both_pages() {
    for (padding, roots) in scaled_access::LAYOUTS {
        let names: Vec<_> = roots.iter().map(|s| s.to_string()).collect();
        let p = c99::compile(scaled_access::SOURCE, &[], &names, true).unwrap();
        for flat in [true, false] {
            let mut image = indirect_image(&p, flat);
            assert_eq!(image.symbols["rows"] & 255, padding);
            let clocks = scaled_access::exercise(|entry, i, data, expected, result| {
                check_indirect_call(&mut image, entry, "rows", i, data, expected, result)
            });
            // Separate word pointers took at least 150 bytes and 64,772 clocks.
            let (bytes, cycles) = if flat { (110, 48_000) } else { (120, 51_000) };
            assert!(
                image.code <= bytes && clocks < cycles,
                "flat {flat}, padding {padding}, {} bytes, {clocks} clocks",
                image.code
            );
            println!(
                "NMOS scaled fields, flat {flat}, {} bytes, {clocks} clocks",
                image.code
            );
        }
    }
}

#[path = "support/argument_loads.rs"]
mod argument_loads;

#[test]
fn bounded_argument_loads_preserve_nested_call_order() {
    let p = c99::compile(argument_loads::SOURCE, &[], &["entry".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = argument_loads::exercise(|tag, data, reads, result| {
            check_indirect_call(&mut image, "entry", "rows", tag, data, reads, result)
        });
        println!(
            "NMOS argument loads, flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (124, 35_000) } else { (164, 43_000) };
        assert!(image.code <= bytes && clocks <= cycles);
        let arena: usize = image
            .assembly
            .lines()
            .find_map(|s| s.strip_prefix("__eb_frames: .res "))
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            arena <= 28,
            "redundant argument storage in {arena}-byte arena"
        );
    }
}

#[path = "support/bounded_call.rs"]
mod bounded_call;

#[test]
fn bounded_nested_store_preserves_the_snapshot_and_reloads_its_index() {
    let p = c99::compile(bounded_call::SOURCE, &[], &["entry".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        assert!(!image.assembly.contains("cc8b:global-"));
        let clocks = bounded_call::exercise(|x, data, events, result| {
            check_indirect_call(&mut image, "entry", "table", x, data, events, result)
        });
        println!(
            "NMOS bounded call, flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        // Spilling the snapshot cost 36/40 bytes and 67/71 clocks per call.
        let (bytes, cycles) = if flat { (34, 65) } else { (36, 67) };
        assert!(image.code <= bytes && clocks <= cycles * 65_536);
    }
}

#[path = "support/argument_tail.rs"]
mod argument_tail;

#[test]
fn packed_byte_tail_keeps_the_memory_prefix_across_a_nested_call() {
    for (flat, pressure, bytes, cycles) in [
        (true, false, 116, 308),
        (false, false, 148, 364),
        (true, true, 121, 308),
    ] {
        let mut roots = vec!["entry".into()];
        if pressure {
            roots.push("poll".into());
        }
        let p = c99::compile(argument_tail::SOURCE, &[], &roots, true).unwrap();
        let mut image = indirect_image(&p, flat);
        if pressure {
            assert_eq!(image.symbols["events"], 0x55);
            assert!((0xe0..0xf0).contains(&image.symbols["entry__arg0"]));
        }
        let clocks = argument_tail::exercise(|tag, data, events, result| {
            check_indirect_call(&mut image, "entry", "trace", tag, data, events, result)
        });
        println!(
            "NMOS argument tail, flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        assert!(image.code <= bytes && clocks <= cycles * 65_536);
    }
}

#[path = "support/argument_expressions.rs"]
mod argument_expressions;

#[test]
fn computed_arguments_retain_both_bytes_across_page_boundaries() {
    let p = c99::compile(argument_expressions::SOURCE, &[], &["sample".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = argument_expressions::exercise(|tag, data, reads, result| {
            check_indirect_call(&mut image, "sample", "rows", tag, data, reads, result)
        });
        println!(
            "NMOS argument expressions flat {flat}, {} bytes {clocks} clocks",
            image.code
        );
        let (bytes, cycles) = if flat { (104, 36_000) } else { (144, 45_000) };
        assert!(image.code <= bytes && clocks <= cycles);
    }
}

#[path = "support/parameter_copy.rs"]
mod parameter_copy;

#[test]
fn forward_copy_preserves_overlap_in_zero_page_and_main_ram_frames() {
    let p = c99::compile(parameter_copy::SOURCE, &[], &["move_bytes".into()], true).unwrap();
    for flat in [false, true] {
        let mut image = indirect_image(&p, flat);
        let clocks = parameter_copy::exercise(|start, data, expected| {
            check_indirect_call(
                &mut image,
                "move_bytes",
                "stream",
                start,
                data,
                expected,
                48,
            )
        });
        assert!(image.code <= if flat { 47 } else { 67 } && clocks < 240_000);
        println!(
            "NMOS forward copy, flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
    }
}

#[test]
fn short_copy_indexes_only_when_both_ranges_fit_their_pages() {
    let source = r#"
typedef struct { unsigned char bytes[16]; } block_t;
void assign(block_t *out, const block_t *in) { *out = *in; }
"#;
    let program = c99::compile(source, &[], &["assign".into()], true).unwrap();
    // Force the helper through C lowering and vary its actual count and
    // pointer inputs separately. The probe uses the normal scratch ABI.
    let mut native = Native::new(
        &program,
        r#"
.export copy_probe, __eb_copy_small_indexed, __eb_copy_small_loop
copy_probe:
    lda $20
    sta __eb_src
    lda $21
    sta __eb_src+1
    lda $22
    sta __eb_dst
    lda $23
    sta __eb_dst+1
    ldx $24
    jmp __eb_copy_small
"#,
    );
    native.cpu.allow_user_memory(0xfff8, 8).unwrap();
    native.cpu.allow_user_memory(0, 8).unwrap();
    native.cpu.enable_profile(true);
    native.cpu.trace_user_memory(true);
    let entry = native.symbols["copy_probe"];
    let indexed = usize::from(native.symbols["__eb_copy_small_indexed"]);
    let direct = usize::from(native.symbols["__eb_copy_small_loop"]);
    let mut cases = vec![(0xfff8, 0x9200, 16), (0x9000, 0xfff8, 16)];
    for count in [9u8, 16, 128, 255] {
        let boundary = 0x100u16 - u16::from(count);
        for from in [0, boundary, boundary + 1, 0xff] {
            for to in [0, boundary, boundary + 1, 0xff] {
                cases.push((0x9000 + from, 0x9200 + to, count));
            }
        }
    }
    cases.extend([
        (0x9001, 0x9000, 16),
        (0x9000, 0x9001, 16),
        (0x90f0, 0x90f1, 16),
    ]);
    for (from, to, count) in cases {
        for address in (0x9000..0x9400).chain(0xfff8..65536).chain(0..8) {
            native.cpu.memory[address] = (address as u8).wrapping_mul(89).wrapping_add(3);
        }
        let mut expected = native.cpu.memory.clone();
        let mut accesses = Vec::new();
        for offset in 0..u16::from(count) {
            let from = from.wrapping_add(offset);
            let to = to.wrapping_add(offset);
            let value = expected[usize::from(from)];
            expected[usize::from(to)] = value;
            accesses.push(MemoryAccess::Read {
                address: from,
                value,
            });
            accesses.push(MemoryAccess::Write { address: to, value });
        }
        let [lo1, hi1] = from.to_le_bytes();
        let [lo2, hi2] = to.to_le_bytes();
        let before = native.cpu.profile_hits.as_ref().unwrap();
        let hits = (before[indexed], before[direct]);
        native
            .cpu
            .call(entry, &[lo1, hi1, lo2, hi2, count])
            .unwrap();
        let after = native.cpu.profile_hits.as_ref().unwrap();
        let last = u16::from(count) - 1;
        let fits = (from & 255) + last < 256 && (to & 255) + last < 256;
        assert_eq!(after[indexed] - hits.0, u64::from(count) * u64::from(fits));
        assert_eq!(after[direct] - hits.1, u64::from(count) * u64::from(!fits));
        assert_eq!(native.cpu.memory_accesses(), accesses);
        for range in [0x9000..0x9400, 0xfff8..65536, 0..8] {
            assert_eq!(native.cpu.memory[range.clone()], expected[range]);
        }
    }
}

#[path = "support/indirect_index.rs"]
mod indirect_index;

#[test]
fn indirect_index_updates_bytes_and_words_in_both_frame_layouts() {
    let p = c99::compile(
        indirect_index::SOURCE,
        &[],
        &["adjust_samples".into()],
        true,
    )
    .unwrap();
    for flat in [false, true] {
        let mut image = indirect_image(&p, flat);
        let clocks = indirect_index::exercise(|shade, data, expected, result| {
            check_indirect_call(
                &mut image,
                "adjust_samples",
                "samples",
                shade,
                data,
                expected,
                result,
            )
        });
        let (size_limit, clock_limit) = if flat {
            (142, 1_000_000)
        } else {
            (194, 1_500_000)
        };
        assert!(image.code <= size_limit && clocks < clock_limit);
        println!(
            "NMOS indirect index, flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
    }
}

#[path = "support/field_args.rs"]
mod field_args;

#[test]
fn short_circuit_arguments_read_each_required_field_once() {
    let p = c99::compile(field_args::SOURCE, &[], &["read_packet".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = field_args::exercise(|index, data, reads, result| {
            check_indirect_call(
                &mut image,
                "read_packet",
                "packets",
                index,
                data,
                reads,
                result,
            )
        });
        println!(
            "6502 short circuit flat {flat} {} bytes {clocks:?}",
            image.code
        );
        if flat {
            assert!(image.code < 83);
            field_args::check_cost(clocks, [87_046, 63_715, 34_462]);
        } else {
            assert!(image.code < 112);
            field_args::check_cost(clocks, [108_410, 79_255, 42_877]);
        }
    }
}

#[path = "support/record_arguments.rs"]
mod record_arguments;

#[test]
fn nested_record_arguments_keep_page_carries_and_ordered_accesses() {
    for entry in ["scan", "step"] {
        let p = c99::compile(record_arguments::SOURCE, &[], &[entry.into()], true).unwrap();
        for flat in [true, false] {
            let mut image = indirect_image(&p, flat);
            let clocks = record_arguments::exercise(|mask, data, events, result| {
                check_indirect_call(&mut image, entry, "samples", mask, data, events, result)
            });
            println!(
                "NMOS record arguments {entry}, flat {flat}, {} bytes {clocks} clocks",
                image.code
            );
            let (bytes, cycles) = if flat { (125, 325_000) } else { (155, 370_000) };
            assert!(image.code <= bytes && clocks <= cycles);
        }
    }
}

#[path = "support/condition_join.rs"]
mod condition_join;

#[path = "support/step_observer.rs"]
mod step_observer;

#[test]
fn step_observer_uses_updated_flags_without_touching_neighbors() {
    let roots = step_observer::ENTRIES.map(String::from);
    let p = c99::compile(step_observer::SOURCE, &[], &roots, true).unwrap();
    let mut image = indirect_image(&p, true);
    let base = usize::from(image.symbols["cells"]);
    let port = image.symbols["device"];
    step_observer::exercise(|name, before, volatile| {
        image.cpu.memory[base..base + 4].copy_from_slice(&[11, before, 22, 33]);
        image.cpu.memory[usize::from(port)] = before;
        image.cpu.trace_user_memory(volatile);
        let value = image.call(name, name, &[]) as u8;
        if volatile {
            let accesses: Vec<_> = image
                .cpu
                .memory_accesses()
                .iter()
                .copied()
                .filter(|access| match *access {
                    MemoryAccess::Read { address, .. } | MemoryAccess::Write { address, .. } => {
                        address == port
                    }
                })
                .collect();
            assert_eq!(
                accesses,
                [
                    MemoryAccess::Read {
                        address: port,
                        value: before
                    },
                    MemoryAccess::Write {
                        address: port,
                        value: before.wrapping_sub(1)
                    },
                ]
            );
        }
        (
            value,
            image.cpu.memory[base..base + 4].try_into().unwrap(),
            image.cpu.memory[usize::from(port)],
        )
    });
    assert!(image.code <= 70);
}

#[path = "support/wrap_flags.rs"]
mod wrap_flags;

#[test]
fn mixed_width_addition_carries_through_the_whole_value() {
    let source = r#"
#include <stdint.h>
uint8_t bump8(uint8_t a, uint8_t b, uint8_t x, uint8_t delta) {
    uint8_t loops = 3;
    do {
        if ((a += b) < b) ++x;
        x += delta;
    } while (--loops);
    return x;
}
uint16_t bump16(uint8_t a, uint8_t b, uint16_t x, uint16_t delta) {
    uint8_t loops = 3;
    do {
        if ((a += b) < b) ++x;
        x += delta;
    } while (--loops);
    return x;
}
"#;
    let p = c99::compile(source, &[], &["bump8".into(), "bump16".into()], true).unwrap();
    let mut image = indirect_image(&p, true);
    image.cpu.trace_user_memory(false);
    assert_eq!(
        image.assembly.matches("    clc").count(),
        2,
        "{}",
        image.assembly
    );
    assert!(!image.assembly.contains("    bcc "), "{}", image.assembly);
    let edges = [
        0u32, 1, 2, 126, 127, 128, 129, 254, 255, 256, 257, 0x7fff, 0x8000, 0xfeff, 0xff00, 0xfffe,
        0xffff,
    ];
    for &a in &edges[..9] {
        for &b in &edges[..9] {
            let carries = (a + 3 * b) >> 8;
            for &x in &edges {
                for &step in &edges {
                    let expected = x + step * 3 + carries;
                    assert_eq!(
                        image.call("bump16", "bump16", &[a, b, x, step]),
                        expected & 0xffff
                    );
                    if x < 256 && step < 256 {
                        assert_eq!(
                            image.call("bump8", "bump8", &[a, b, x, step]),
                            expected & 255
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn direct_local_updates_branch_on_the_last_adder_carry() {
    let source = r#"
#include <stdint.h>
uint8_t bump(uint8_t n, uint8_t step) {
    if ((n += step) < step) return n ^ 0x53u;
    return n;
}
uint16_t advance(uint16_t n, uint16_t step) {
    if ((n += step) < step) return n ^ 0x1937u;
    return n;
}
"#;
    let p = c99::compile(source, &[], &["bump".into(), "advance".into()], true).unwrap();
    let mut image = indirect_image(&p, true);
    image.cpu.trace_user_memory(false);
    assert!(image.code <= 50, "{}", image.assembly);
    for n in 0..=u8::MAX {
        for step in 0..=u8::MAX {
            let (sum, overflow) = n.overflowing_add(step);
            let expected = if overflow { sum ^ 0x53 } else { sum };
            assert_eq!(
                image.call("bump", "bump", &[n.into(), step.into()]),
                u32::from(expected)
            );
        }
    }
    for n in [
        0u16, 1, 254, 255, 256, 511, 0x7fff, 0x8000, 0xfeff, 0xfffe, 0xffff,
    ] {
        for step in [
            0u16, 1, 2, 255, 0x100, 0x101, 0x7fff, 0x8000, 0xff01, 0xffff,
        ] {
            let (sum, overflow) = n.overflowing_add(step);
            let expected = if overflow { sum ^ 0x1937 } else { sum };
            assert_eq!(
                image.call("advance", "advance", &[n.into(), step.into()]),
                u32::from(expected)
            );
        }
    }
}

#[test]
fn unsigned_wrap_flags_match_binary_and_packed_decimal_order() {
    let roots = wrap_flags::ENTRIES.map(String::from);
    let p = c99::compile(wrap_flags::SOURCE, &[], &roots, true).unwrap();
    let mut image = indirect_image(&p, true);
    image.cpu.trace_user_memory(false);
    let base = usize::from(image.symbols["result"]);
    let clocks = wrap_flags::exercise(|name, _, x, y| {
        image.cpu.memory[base..base + 2].copy_from_slice(&wrap_flags::SENTINEL);
        let value = image.call(name, name, &[x, y]);
        let result = u16::from_le_bytes(image.cpu.memory[base..base + 2].try_into().unwrap());
        (value, result.into(), image.cpu.last_cycles())
    });
    println!("NMOS wrap checks, {} bytes, {clocks} clocks", image.code);
    assert!(image.code <= 378);
}

#[path = "support/expand_bits.rs"]
mod expand_bits;

#[test]
fn expand_both_edge_bits_with_exactly_one_write_per_element() {
    let roots = ["high_first".into(), "low_first".into()];
    let program = c99::compile(expand_bits::SOURCE, &[], &roots, true).unwrap();
    let mut image = indirect_image(&program, true);
    let start = image.symbols["out"];
    let clocks = expand_bits::exercise(|name, packed, color, row| {
        image.call(name, name, &[packed.into(), color.into()]);
        let writes = image.cpu.memory_accesses();
        assert_eq!(writes.len(), row.len());
        for (i, &value) in row.iter().enumerate() {
            assert_eq!(
                writes[i],
                MemoryAccess::Write {
                    address: start + i as u16,
                    value
                }
            );
        }
        image.cpu.last_cycles()
    });
    println!("NMOS bit rows, {} bytes, {clocks} clocks", image.code);
    assert!(image.code <= 38);
}

#[path = "support/page_walk.rs"]
mod page_walk;

#[test]
fn word_subscript_keeps_the_access_sequence_across_pages() {
    let program = c99::compile(
        page_walk::SOURCE,
        &[],
        &["find".into(), "fill".into()],
        true,
    )
    .unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&program, flat);
        let clocks = page_walk::exercise(|case| {
            let base = usize::from(image.symbols[case.object]);
            let range = base..base + case.data.len();
            image.cpu.memory[range.clone()].copy_from_slice(&case.data);
            let answer = image.call(case.entry, case.entry, &[case.start, case.value]);
            assert_eq!(answer, case.answer, "{}({})", case.entry, case.start);
            let ops = image.cpu.memory_accesses().iter().filter_map(|&op| {
                let (kind, address, value) = match op {
                    MemoryAccess::Read { address, value } => ('R', address, value),
                    MemoryAccess::Write { address, value } => ('W', address, value),
                };
                let at = usize::from(address);
                range
                    .contains(&at)
                    .then(|| (kind, (at - base) as u32, value))
            });
            assert_eq!(
                ops.collect::<Vec<_>>(),
                case.accesses,
                "{}({})",
                case.entry,
                case.start
            );
            image.cpu.last_cycles()
        });
        println!("NMOS page walks, {} bytes, {clocks} clocks", image.code);
        // Recomputing both pointers took 9,069,779 clocks in the flat image.
        if flat {
            assert!(image.code <= 102 && clocks <= 7_000_000);
        } else {
            assert!(clocks <= 7_700_000);
        }
    }
}

#[path = "support/search_key.rs"]
mod search_key;

#[test]
fn descending_search_reuses_the_key_only_on_the_direct_retry() {
    let program = c99::compile(search_key::SOURCE, &[], &["lookup".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&program, flat);
        let tags = usize::from(image.symbols["tags"]);
        let ranks = usize::from(image.symbols["ranks"]);
        let clocks = search_key::exercise(|keys, values, key, limit| {
            image.cpu.memory[tags..tags + keys.len()].copy_from_slice(keys);
            image.cpu.memory[ranks..ranks + values.len()].copy_from_slice(values);
            let found = image.call("lookup", "lookup", &[key.into(), limit.into()]);
            (found, image.cpu.last_cycles())
        });
        println!("NMOS search, {} bytes, {clocks} clocks", image.code);
        if flat {
            assert!(image.code <= 27 && clocks <= 1_600_000);
        }
    }
}

#[path = "support/loop_fold.rs"]
mod loop_fold;

#[test]
fn infer_repeated_branch_calls_without_profile_hints() {
    let program = c99::compile(loop_fold::SOURCE, &[], &["entry".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&program, flat);
        let clocks = loop_fold::exercise(|n, x| {
            let result = image.call("entry", "entry", &[n.into(), x.into()]);
            (result, image.cpu.last_cycles())
        });
        println!("NMOS loop calls, {} bytes, {clocks} clocks", image.code);
        if flat {
            assert!(image.code <= 36 && clocks <= 3_400_000);
        }
    }
}

#[test]
fn profiled_loop_calls_preserve_live_values_across_expansion() {
    let source = loop_fold::PROFILED;
    let program = c99::compile(source, &[], &["entry".into()], true).unwrap();
    let profile = eightbit_c::profile::Profile::from_source(source, "6502", &program).unwrap();
    let options = EmitOptions {
        outline: true,
        ..Default::default()
    };
    let asm = c99::backend::emit_flat_with_profile(&program, options, &profile).unwrap();
    let mut image = Native::link(&program, asm, "");
    let clocks = loop_fold::exercise_profiled(|n, x| {
        let result = image.call("entry", "entry", &[n.into(), x.into()]);
        (result, image.cpu.last_cycles())
    });
    println!("NMOS profiled loop, {} bytes, {clocks} clocks", image.code);
    assert!(image.code <= 70 && clocks < 6_500_000);
}

#[path = "support/register_copies.rs"]
mod register_copies;

#[test]
fn merged_bytes_and_shared_indices_survive_all_branch_outcomes() {
    let roots = register_copies::ENTRIES.map(String::from);
    let p = c99::compile(register_copies::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        for (name, data) in [
            ("slots", register_copies::slots()),
            ("marks", register_copies::marks()),
        ] {
            let start = usize::from(image.symbols[name]);
            image.cpu.memory[start..start + data.len()].copy_from_slice(&data);
        }
        register_copies::exercise(|entry, tag, value| {
            image.call(entry, entry, &[tag.into(), value.into()])
        });
        if flat {
            assert!(image.code <= 59, "{} bytes", image.code);
        }
    }
}

#[path = "support/index_placement.rs"]
mod index_placement;

#[test]
fn direct_page_indexing_keeps_backedges_and_both_arms_of_a_join() {
    let roots = index_placement::ENTRIES.map(String::from);
    for placement in ["CC8B_HOT", "CC8B_BSS"] {
        let source = index_placement::SOURCE.replace("CC8B_HOT", placement);
        let p = c99::compile(&source, &[], &roots, true).unwrap();
        let mut image = indirect_image(&p, true);
        let base = usize::from(image.symbols["cells"]);
        assert_eq!(base < 256, placement == "CC8B_HOT");
        let clocks = index_placement::exercise(|entry, tag, data, result, expected| {
            image.cpu.memory[base..base + data.len()].copy_from_slice(data);
            assert_eq!(image.call(entry, entry, &[tag.into()]), u32::from(result));
            assert_eq!(&image.cpu.memory[base..base + data.len()], expected);
            image.cpu.last_cycles()
        });
        println!(
            "NMOS index placement {placement}, {} bytes, {clocks} clocks",
            image.code
        );
        if placement == "CC8B_HOT" {
            assert!(image.code <= 46);
        }
    }
}

#[path = "support/memory_operands.rs"]
mod memory_operands;

#[test]
fn direct_operands_preserve_conditional_reads_and_captured_values() {
    let roots = memory_operands::ENTRIES.map(String::from);
    let p = c99::compile(memory_operands::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = memory_operands::exercise(|entry, tag, data, events, result| {
            check_indirect_call(&mut image, entry, "inputs", tag, data, events, result)
        });
        println!(
            "NMOS direct operands flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        for op in ["sbc", "eor", "adc", "cmp"] {
            assert!(
                image
                    .assembly
                    .contains(&format!("    {op} __eb_obj_inputs+")),
                "{op}"
            );
        }
    }
}

#[path = "support/result_flags.rs"]
mod result_flags;

#[test]
fn branches_consume_proven_byte_return_flags() {
    let roots = result_flags::ENTRIES.map(String::from);
    let p = c99::compile(result_flags::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let clocks = result_flags::exercise(|entry, tag, data, events, result| {
            check_indirect_call(&mut image, entry, "inputs", tag, data, events, result)
        });
        println!(
            "NMOS result flags flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );
        assert!(image.assembly.contains("jsr __eb_fn_sample\n    beq"));
        assert!(image.assembly.contains("jsr __eb_fn_sample\n    bpl"));
    }
}

#[path = "support/indexed_lookup.rs"]
mod indexed_lookup;

#[test]
fn indexed_load_preserves_each_read_write_and_early_exit() {
    let p = c99::compile(indexed_lookup::SOURCE, &[], &["probe".into()], true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let cycles = indexed_lookup::exercise(|mask, data, expected, result| {
            check_indirect_call(&mut image, "probe", "cells", mask, data, expected, result)
        });
        println!(
            "NMOS indexed lookup flat {flat}, {} bytes, {cycles} clocks",
            image.code
        );
        assert!(image.assembly.contains("ldy __eb_obj_cells"));
    }
}

#[test]
fn repeated_local_tests_preserve_conditional_reads() {
    let roots = ["accept".into(), "gate".into()];
    let p = c99::compile(condition_join::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let cycles = condition_join::exercise(|entry, tag, data, reads, result| {
            check_indirect_call(&mut image, entry, "inputs", tag, data, reads, result)
        });
        println!(
            "NMOS local tests flat {flat}, {} bytes, {cycles} clocks",
            image.code
        );
        let (bytes, budget) = if flat { (57, 94_000) } else { (63, 102_000) };
        assert!(image.code <= bytes && cycles <= budget);
    }
}

#[path = "support/cursor_address.rs"]
mod cursor_address;

#[test]
fn cursor_address_keeps_checked_offsets_before_the_memory_access() {
    let roots = ["deposit".to_owned()];
    let p =
        c99::compile_with_options(cursor_address::SOURCE, &[], Some(&roots), true, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let ptr = usize::from(image.symbols["cursor"]);
        let end = image.symbols["buffer"] + 640;
        image.cpu.memory[ptr..ptr + 2].copy_from_slice(&(end - 1).to_le_bytes());
        assert_eq!(image.call("deposit", "deposit", &[0xa6]), 0xa6);
        assert_eq!(image.cpu.memory[usize::from(end - 1)], 0xa6);
        image.cpu.memory[ptr..ptr + 2].copy_from_slice(&end.to_le_bytes());
        // BRK is the checked-contract trap. Confirm the invalid address
        // never reached either the store or the subsequent cursor update.
        let error = image.cpu.call(image.symbols["deposit"], &[]).unwrap_err();
        assert!(error.contains("opcode $00"), "{error}");
        assert_eq!(image.cpu.memory[ptr..ptr + 2], end.to_le_bytes());
        assert!(!image
            .cpu
            .memory_accesses()
            .iter()
            .any(|op| { matches!(*op, MemoryAccess::Write { address, .. } if address == end) }));
    }
}

#[test]
fn cursor_address_preserves_each_byte_and_the_pointer_snapshot() {
    let roots = cursor_address::ENTRIES.map(str::to_owned);
    let p = c99::compile(cursor_address::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let ptr = usize::from(image.symbols["cursor"]);
        let base = image.symbols["buffer"];
        assert_eq!(image.assembly.contains("sta (__eb_obj_cursor),y"), flat);
        assert_eq!(image.assembly.contains("lda (__eb_obj_cursor),y"), flat);
        let clocks = cursor_address::exercise(|case| {
            image.cpu.memory[ptr..ptr + 2].copy_from_slice(&(base + case.offset).to_le_bytes());
            let cost = check_indirect_call(
                &mut image,
                case.entry,
                "buffer",
                case.argument,
                case.data,
                &[case.access],
                case.result,
            );
            assert_eq!(
                image.cpu.memory[ptr..ptr + 2],
                (base + case.next).to_le_bytes()
            );
            cost
        });
        println!(
            "NMOS cursor flat {flat}, {} bytes, {clocks} clocks",
            image.code
        );

        // The low byte overwrites the pointer itself. The high byte
        // must still be stored using the original two-byte address.
        image.cpu.memory[ptr..ptr + 2].copy_from_slice(&(ptr as u16).to_le_bytes());
        image.call("replace", "replace", &[]);
        assert_eq!(image.cpu.memory[ptr..ptr + 2], [0x7e, 0xa5]);
    }
}

#[test]
fn cursor_address_requires_actual_placement_of_a_complete_pointer() {
    // The first object leaves a single byte available. A request for the
    // cursor to be hot still places both bytes together in ordinary BSS.
    let source = r#"
#include <cc8b.h>
CC8B_HOT uint8_t scratch[154];
CC8B_HOT uintptr_t ptr;
uint8_t read_byte(void) { return *(uint8_t *)ptr ^ scratch[0]; }
"#;
    let p = c99::compile(source, &[], &["read_byte".into()], true).unwrap();
    let mut image = indirect_image(&p, true);
    assert!(image.symbols["scratch"] < 256 && image.symbols["ptr"] >= 512);
    assert!(!image.assembly.contains("(__eb_obj_ptr),y"));
    let ptr = usize::from(image.symbols["ptr"]);
    image.cpu.memory[ptr..ptr + 2].copy_from_slice(&(BASE as u16).to_le_bytes());
    image.cpu.memory[BASE] = 0xd4;
    image.cpu.memory[usize::from(image.symbols["scratch"])] = 0x22;
    assert_eq!(image.call("read_byte", "read_byte", &[]), 0xf6);
}

#[test]
fn flat_layout_preserves_size_and_never_adds_a_taken_page_crossing() {
    use c99::backend::{emit_placed, Placement};
    use std::fmt::Write;

    // The external assembler and the flat linker get the same RAM frames.
    // Only the flat linker guarantees a page-aligned CODE segment.
    let mut source = String::from("#include <stdint.h>\n");
    let mut roots = Vec::new();
    // Mix small leaves with branching loops. Swapping two equally sized
    // loops can simply move the crossing from one routine to the other.
    for step in 1u8..=48 {
        let name = format!("fold_{step}");
        if step % 3 != 0 {
            writeln!(
                source,
                "uint8_t {name}(uint8_t value) {{ return (uint8_t)(value + {step}u); }}"
            )
            .unwrap();
        } else {
            writeln!(
                source,
                "uint8_t {name}(uint8_t value) {{
                uint8_t n = 5u;
                while (n) {{
                    --n;
                    if (value & 1u) value = (uint8_t)(value + {step}u);
                    else value >>= 1;
                }}
                return value;
            }}"
            )
            .unwrap();
        }
        roots.push(name);
    }
    let p = c99::compile(&source, &[], &roots, true).unwrap();
    let mut original = Native::new(&p, "");
    let flat = emit_placed(
        &p,
        EmitOptions::default(),
        &Default::default(),
        Placement {
            zp_frames: false,
            ..Default::default()
        },
    )
    .unwrap();
    let mut placed = Native::link(&p, flat.assembly, "");
    assert_eq!(original.code, placed.code);
    let mut totals = [0; 2];
    for (step, name) in (1u8..).zip(roots) {
        for byte in 0..=u8::MAX {
            let value = if step % 3 != 0 {
                byte.wrapping_add(step)
            } else {
                let mut value = byte;
                for _ in 0..5 {
                    value = if value & 1 == 0 {
                        value >> 1
                    } else {
                        value.wrapping_add(step)
                    };
                }
                value
            };
            let expected = u32::from(value);
            let arg = [u32::from(byte)];
            assert_eq!(original.call(&name, &name, &arg), expected);
            assert_eq!(placed.call(&name, &name, &arg), expected);
            let before = original.cpu.last_cycles();
            let after = placed.cpu.last_cycles();
            assert!(
                after <= before,
                "{name}({byte}) took {after} clocks instead of {before}"
            );
            totals[0] += before;
            totals[1] += after;
        }
    }
    println!(
        "NMOS page placement, {} bytes, clocks {totals:?}",
        placed.code
    );
    assert!(totals[1] < totals[0]);
}

#[path = "support/returned_index.rs"]
mod returned_index;

#[test]
fn descending_calls_restore_the_index_on_each_continue() {
    let roots = returned_index::ENTRIES.map(String::from);
    let p = c99::compile(returned_index::SOURCE, &[], &roots, true).unwrap();
    for flat in [true, false] {
        let mut image = indirect_image(&p, flat);
        let base = usize::from(image.symbols["trace"]);
        let clocks = returned_index::exercise(|entry, tag, input, expected, result| {
            image.cpu.memory[base..base + input.len()].copy_from_slice(input);
            let value = image.call(entry, entry, &[tag.into()]);
            if let Some(byte) = result {
                assert_eq!(value, u32::from(byte), "{entry}({tag})");
            }
            assert_eq!(
                &image.cpu.memory[base..base + input.len()],
                expected,
                "{entry}({tag})"
            );
            image.cpu.last_cycles()
        });
        // The flat ABI passes the index in A. External callers supply a
        // frame byte, so a callee cannot make the same entry guarantee.
        let (bytes, cycles) = if flat { (68, 640_000) } else { (81, 790_000) };
        assert!(
            image.code <= bytes && clocks < cycles,
            "flat={flat}, {} bytes, {clocks} clocks",
            image.code
        );
    }
}
