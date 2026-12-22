//! Runtime shifts execute native register loops. Counts outside the value's
//! width are zero by the IR contract, including signed-right shifts. Host
//! references guard their counts before shifting so no C undefined shift occurs.
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99, c99::ir::*, z80};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use z80_support::{Access, Cpu};

static NEXT: AtomicUsize = AtomicUsize::new(0);
fn field(text: &str, key: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{key}\": "))
                .map(|n| n.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
fn ty(width: u16, signed: bool) -> ValueType {
    ValueType {
        size: width,
        signed,
    }
}
fn local(name: &str, width: u16) -> Local {
    Local {
        name: name.into(),
        size: width,
        alignment: 1,
        volatile: false,
    }
}
fn mask(width: u16) -> u32 {
    if width == 4 {
        u32::MAX
    } else {
        (1u32 << (width * 8)) - 1
    }
}
fn expected(value: u32, width: u16, count: u32, mode: u8) -> u32 {
    let value = value & mask(width);
    if count >= u32::from(width * 8) {
        return 0;
    }
    if mode == 0 {
        (value << count) & mask(width)
    } else if mode == 1 {
        value >> count
    } else {
        let extend = 32 - width * 8;
        ((((value << extend) as i32) >> extend) >> count) as u32 & mask(width)
    }
}
fn name(width: u16, count_width: u16, mode: u8, alias: u8) -> String {
    format!("s{width}_{count_width}_{mode}_{alias}")
}
fn kernel(width: u16, count_width: u16, mode: u8, alias: u8) -> Function {
    let value = ty(width, mode == 2);
    let count = ty(count_width, mode == 2);
    let dst = match alias {
        1 | 3 => 0,
        2 => 2,
        _ => 4,
    };
    assert!(alias != 2 || value == count);
    Function {
        name: name(width, count_width, mode, alias),
        params: vec![0, 1],
        return_type: Some(value),
        locals: vec![local("value", width), local("count", count_width)],
        values: vec![value, ValueType::WORD, count, ValueType::WORD, value],
        instructions: vec![
            Inst::Address {
                dst: 1,
                address: Address::Local(0),
            },
            Inst::Load {
                dst: 0,
                address: 1,
                volatile: false,
            },
            Inst::Address {
                dst: 3,
                address: Address::Local(1),
            },
            Inst::Load {
                dst: 2,
                address: 3,
                volatile: false,
            },
            Inst::Binary {
                dst,
                op: if mode == 0 { Binary::Shl } else { Binary::Shr },
                lhs: 0,
                rhs: if alias == 3 { 0 } else { 2 },
            },
            Inst::Return(Some(dst)),
        ],
    }
}
fn program(functions: Vec<Function>) -> Program {
    Program {
        roots: functions.iter().map(|f| f.name.clone()).collect(),
        functions,
        ..Default::default()
    }
}
struct Native {
    cpu: Cpu,
    labels: BTreeMap<String, u16>,
    directory: PathBuf,
    bytes: usize,
    assembly: String,
}
impl Native {
    fn new(program: &Program, enabled: bool, cfg: bool) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/z80-variable-shifts-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).unwrap();
        let assembly = z80::backend::emit_with_options(
            program,
            z80::backend::EmitOptions {
                variable_shifts: enabled,
                cfg_registers: cfg,
                global_reuse: false,
                ..Default::default()
            },
        )
        .unwrap();
        let binary = directory.join("shifts.bin");
        z80::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let mut cpu = Cpu::new(
            &fs::read(&binary).unwrap(),
            field(&manifest, "rom_origin") as u16,
        );
        let ram = field(&manifest, "ram_origin");
        let size = field(&manifest, "ram_bytes");
        cpu.allow_memory(ram as u16, size);
        cpu.memory[ram..ram + size].fill(0xa5);
        let data = fs::read(binary.with_extension("data.bin")).unwrap();
        let at = field(&manifest, "data_origin");
        cpu.memory[at..at + data.len()].copy_from_slice(&data);
        let labels = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .map(|line| {
                let w = line.split_whitespace().collect::<Vec<_>>();
                (
                    w[2].trim_start_matches('.').into(),
                    u16::from_str_radix(w[1], 16).unwrap(),
                )
            })
            .collect();
        Self {
            cpu,
            labels,
            directory,
            bytes: field(&manifest, "code_bytes"),
            assembly,
        }
    }
    fn put(&mut self, name: &str, arg: usize, value: u32, width: u16) {
        let at = usize::from(self.labels[&format!("{name}__arg{arg}")]);
        self.cpu.memory[at..at + usize::from(width)]
            .copy_from_slice(&value.to_le_bytes()[..usize::from(width)]);
    }
    fn result(&self, name: &str, width: u16) -> u32 {
        let at = usize::from(self.labels[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..usize::from(width)].copy_from_slice(&self.cpu.memory[at..at + usize::from(width)]);
        u32::from_le_bytes(bytes)
    }
    fn call(&mut self, name: &str, width: u16, count_width: u16, value: u32, count: u32) -> u32 {
        self.put(name, 0, value, width);
        self.put(name, 1, count, count_width);
        self.cpu.call(self.labels[name]).unwrap_or_else(|e| {
            panic!(
                "{name}({value:x},{count:x}): {e}; {}",
                self.directory.display()
            )
        });
        self.result(name, width)
    }
    fn hand(&mut self, width: u16, mode: u8) {
        let n = name(width, 1, mode, 0);
        let mut source = format!("org 0xe000\ninput equ {}\ncount equ {}\noutput equ {}\nld a,(count)\ncp {}\njp nc,zero\nld b,a\n", self.labels[&format!("{n}__arg0")], self.labels[&format!("{n}__arg1")], self.labels[&format!("{n}__result")], width * 8);
        source.push_str(if width == 1 {
            "ld a,(input)\nld c,a\n"
        } else if width == 2 {
            "ld hl,(input)\n"
        } else {
            "ld hl,(input)\nld de,(input+2)\n"
        });
        source.push_str("ld a,b\nor a\njp z,publish\nrepeat:\n");
        if mode == 0 {
            source.push_str(match width {
                1 => "sla c\n",
                2 => "sla l\nrl h\n",
                _ => "sla l\nrl h\nrl e\nrl d\n",
            });
        } else {
            source.push_str(&format!(
                "{} {}\n",
                if mode == 2 { "sra" } else { "srl" },
                match width {
                    1 => "c",
                    2 => "h",
                    _ => "d",
                }
            ));
            source.push_str(match width {
                1 => "",
                2 => "rr l\n",
                _ => "rr e\nrr h\nrr l\n",
            });
        }
        source.push_str("dec b\njp nz,repeat\njp publish\nzero:\n");
        source.push_str(match width {
            1 => "ld c,0\n",
            2 => "ld hl,0\n",
            _ => "ld hl,0\nld de,0\n",
        });
        source.push_str("publish:\n");
        source.push_str(match width {
            1 => "ld a,c\nld (output),a\n",
            2 => "ld (output),hl\n",
            _ => "ld (output),hl\nld (output+2),de\n",
        });
        source.push_str("ret\n");
        let path = self.directory.join(format!("hand-{width}-{mode}.asm"));
        fs::write(&path, source).unwrap();
        let result = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
            .arg("--bin")
            .arg(&path)
            .arg(path.with_extension("bin"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        // One separate CPU per reference avoids replacing an already registered code span.
        let mut cpu = Cpu::new(&fs::read(path.with_extension("bin")).unwrap(), 0xe000);
        cpu.allow_memory(0x200, 0x1000);
        std::mem::swap(&mut self.cpu, &mut cpu);
    }
}
fn corpus() -> Vec<u32> {
    let mut values = vec![
        0, 1, 2, 7, 8, 15, 16, 31, 32, 0x7f, 0x80, 0xff, 0x100, 0x7fff, 0x8000, 0xffff, 0x10000,
        0x01020304, 0x7fffffff, 0x80000000, 0xffffffff,
    ];
    let mut seed = 0x8c173e21u32;
    for _ in 0..128 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        values.push(seed);
    }
    values
}
fn host_check(directory: &Path, source: &str, input: &[u8], wanted: &[u8]) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let file = directory.join("host.c");
    fs::write(&file, source).unwrap();
    fs::write(directory.join("input.bin"), input).unwrap();
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|cc| {
            Command::new(cc).arg("--version").output().is_ok_and(|r| {
                r.status.success() && !String::from_utf8_lossy(&r.stdout).contains("clang")
            })
        })
        .expect("GNU GCC required");
    for (index, cc) in ["clang", gcc].into_iter().enumerate() {
        let binary = directory.join(format!("host-{index}"));
        let result = Command::new(cc)
            .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
            .arg("-I")
            .arg(root.join("include"))
            .arg(&file)
            .arg("-o")
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{cc}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let output = Command::new(&binary)
            .stdin(fs::File::open(directory.join("input.bin")).unwrap())
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, wanted, "{cc} oracle stream");
    }
}
const HOST: &str = r#"
#include <cc8b.h>
#include <stdio.h>
static uint32_t read_word(const uint8_t *p) { return (uint32_t)p[0] | ((uint32_t)p[1]<<8) | ((uint32_t)p[2]<<16) | ((uint32_t)p[3]<<24); }
static uint32_t shift(uint32_t value,uint32_t count,uint8_t width,uint8_t mode) {
    uint8_t bits=(uint8_t)(width*8u);
    uint32_t mask=width==4u?UINT32_MAX:((UINT32_C(1)<<bits)-1u);
    value &= mask;
    if(count>=bits) return 0u;
    if(mode==0u) return (value<<count)&mask;
    if(mode==1u) return value>>count;
    if(width==1u) return (uint32_t)((int32_t)(int8_t)value>>count)&mask;
    if(width==2u) return (uint32_t)((int32_t)(int16_t)value>>count)&mask;
    return (uint32_t)((int32_t)value>>count);
}
int main(void) { uint8_t record[10],i; uint32_t result; while(fread(record,1u,10u,stdin)==10u) { result=shift(read_word(record),read_word(record+4),record[8],record[9]); for(i=0;i<4u;++i){putchar((uint8_t)result);result>>=8;} } return ferror(stdin)||ferror(stdout)?1:0; }
"#;
fn record(input: &mut Vec<u8>, output: &mut Vec<u8>, value: u32, count: u32, width: u16, mode: u8) {
    input.extend_from_slice(&value.to_le_bytes());
    input.extend_from_slice(&count.to_le_bytes());
    input.extend_from_slice(&[width as u8, mode]);
    output.extend_from_slice(&expected(value, width, count, mode).to_le_bytes());
}

#[test]
fn every_byte_and_count_preserves_source_and_count_destination_aliases() {
    let mut functions = vec![];
    for mode in 0..3 {
        for alias in 0..3 {
            functions.push(kernel(1, 1, mode, alias));
        }
    }
    let p = program(functions);
    let mut old = Native::new(&p, false, true);
    let mut new = Native::new(&p, true, true);
    let mut input = vec![];
    let mut output = vec![];
    for mode in 0..3 {
        let mut hand = Native::new(&program(vec![kernel(1, 1, mode, 0)]), true, true);
        hand.hand(1, mode);
        for value in 0..256 {
            for count in 0..256 {
                let wanted = expected(value, 1, count, mode);
                for alias in 0..3 {
                    let n = name(1, 1, mode, alias);
                    assert_eq!(
                        old.call(&n, 1, 1, value, count),
                        wanted,
                        "old {n} value{value:x} count{count:x}"
                    );
                    assert_eq!(
                        new.call(&n, 1, 1, value, count),
                        wanted,
                        "new {n} value{value:x} count{count:x}"
                    );
                }
                let n = name(1, 1, mode, 0);
                hand.put(&n, 0, value, 1);
                hand.put(&n, 1, count, 1);
                hand.cpu.call(0xe000).unwrap();
                assert_eq!(hand.result(&n, 1), wanted);
                record(&mut input, &mut output, value, count, 1, mode);
            }
        }
    }
    host_check(&new.directory, HOST, &input, &output);
    assert!(new.bytes < old.bytes, "{} vs {}", new.bytes, old.bytes);
    assert!(!new.assembly.contains("sla (hl)") && !new.assembly.contains("sra (hl)"));
    println!(
        "Exhaustive byte/count/alias corpus: CODE {} -> {}",
        old.bytes, new.bytes
    );
}

#[test]
fn every_word_selected_counts_and_handwritten_loops_match_guarded_hosts() {
    let p = program((0..3).map(|mode| kernel(2, 1, mode, 0)).collect());
    let mut old = Native::new(&p, false, true);
    let mut new = Native::new(&p, true, true);
    let mut input = vec![];
    let mut output = vec![];
    let mut cycles = [0u64; 2];
    for mode in 0..3 {
        let n = name(2, 1, mode, 0);
        let mut hand = Native::new(&program(vec![kernel(2, 1, mode, 0)]), true, true);
        hand.hand(2, mode);
        for value in 0..=65535 {
            for count in [0, 1, 7, 8, 15, 16, 255] {
                let wanted = expected(value, 2, count, mode);
                for (at, native) in [&mut old, &mut new].into_iter().enumerate() {
                    assert_eq!(
                        native.call(&n, 2, 1, value, count),
                        wanted,
                        "{n} value{value:x} count{count:x} variant{at}"
                    );
                    cycles[at] += native.cpu.cycles;
                }
                hand.put(&n, 0, value, 2);
                hand.put(&n, 1, count, 1);
                hand.cpu.call(0xe000).unwrap();
                assert_eq!(hand.result(&n, 2), wanted);
                record(&mut input, &mut output, value, count, 2, mode);
            }
        }
    }
    host_check(&new.directory, HOST, &input, &output);
    assert!(new.bytes < old.bytes);
    assert!(cycles[1] < cycles[0]);
    println!(
        "Exhaustive word corpus: CODE {} -> {}, cycles {} -> {}",
        old.bytes, new.bytes, cycles[0], cycles[1]
    );
}

#[test]
fn wide_counts_high_bytes_signed_counts_and_all_dword_counts_keep_snapshots() {
    let mut functions = vec![];
    for width in [1, 2, 4] {
        for count_width in [1, 2, 4] {
            for mode in 0..3 {
                for alias in 0..3 {
                    if alias != 2 || width == count_width {
                        functions.push(kernel(width, count_width, mode, alias));
                    }
                }
            }
        }
    }
    let p = program(functions);
    let mut input = vec![];
    let mut output = vec![];
    for cfg in [false, true] {
        let mut old = Native::new(&p, false, cfg);
        let mut new = Native::new(&p, true, cfg);
        for f in &p.functions {
            let parts = f.name[1..]
                .split('_')
                .map(|v| v.parse::<u16>().unwrap())
                .collect::<Vec<_>>();
            let (width, count_width, mode) = (parts[0], parts[1], parts[2] as u8);
            let mut counts = (0..u32::from(width * 8)).collect::<Vec<_>>();
            counts.extend([
                u32::from(width * 8),
                255,
                256,
                257,
                0x10000,
                0x10001,
                0x1000000,
                0x1000001,
                0x80000000,
                u32::MAX,
            ]);
            for value in corpus() {
                for count in &counts {
                    let count = count & mask(count_width);
                    let wanted = expected(value, width, count, mode);
                    for native in [&mut old, &mut new] {
                        assert_eq!(
                            native.call(&f.name, width, count_width, value, count),
                            wanted,
                            "{} value{value:x} count{count:x} cfg{cfg}",
                            f.name
                        );
                    }
                    if cfg {
                        record(&mut input, &mut output, value, count, width, mode);
                    }
                }
            }
        }
        if cfg {
            host_check(&new.directory, HOST, &input, &output);
        }
    }
}

#[test]
fn dword_register_loops_match_an_independent_handwritten_reference() {
    for mode in 0..3 {
        let p = program(vec![kernel(4, 1, mode, 0)]);
        let mut native = Native::new(&p, true, true);
        let mut hand = Native::new(&p, true, true);
        hand.hand(4, mode);
        let n = name(4, 1, mode, 0);
        for value in corpus() {
            for count in (0..=32).chain([255]) {
                let wanted = expected(value, 4, count, mode);
                assert_eq!(native.call(&n, 4, 1, value, count), wanted);
                hand.put(&n, 0, value, 4);
                hand.put(&n, 1, count, 1);
                hand.cpu.call(0xe000).unwrap();
                assert_eq!(
                    hand.result(&n, 4),
                    wanted,
                    "mode{mode} value{value:x} count{count}"
                );
            }
        }
    }
}

#[test]
fn a_value_used_as_its_own_count_is_captured_before_mutable_output() {
    let p = program(
        [1, 2, 4]
            .into_iter()
            .flat_map(|width| (0..3).map(move |mode| kernel(width, width, mode, 3)))
            .collect(),
    );
    for cfg in [false, true] {
        for enabled in [false, true] {
            let mut native = Native::new(&p, enabled, cfg);
            for width in [1, 2, 4] {
                for mode in 0..3 {
                    for value in (0..256).chain(corpus()) {
                        let wanted = expected(value, width, value & mask(width), mode);
                        assert_eq!(
                            native.call(
                                &name(width, width, mode, 3),
                                width,
                                width,
                                value,
                                0xa5a5a5a5
                            ),
                            wanted,
                            "width{width} mode{mode} value{value:x} enabled{enabled} cfg{cfg}"
                        );
                    }
                }
            }
        }
    }
}

fn addressed_kernel(width: u16, mode: u8, offset: i16) -> Function {
    let value = ty(width, mode == 2);
    Function {
        name: format!("overlap_{width}_{mode}_{}", offset + 3),
        params: vec![1],
        return_type: Some(value),
        // The guard ensures that +/-3 reads remain within allowed frame RAM.
        locals: vec![local("guard", 8), local("count", 1)],
        values: vec![
            value,
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::WORD,
            ValueType::WORD,
            ValueType::WORD,
        ],
        instructions: vec![
            Inst::Const {
                dst: 0,
                value: 0x9a765432 & mask(width),
            },
            Inst::Address {
                dst: 1,
                address: Address::Value(0),
            },
            Inst::Const {
                dst: 4,
                value: u32::from(offset as u16),
            },
            Inst::Binary {
                dst: 3,
                op: Binary::Add,
                lhs: 1,
                rhs: 4,
            },
            Inst::Address {
                dst: 5,
                address: Address::Local(1),
            },
            Inst::Load {
                dst: 2,
                address: 5,
                volatile: false,
            },
            // Check the frame pointer so the pre-load breakpoint remains
            // a branch target even when unused labels are removed.
            Inst::Branch {
                condition: 3,
                yes: 77,
                no: 76,
            },
            Inst::Label(76),
            Inst::Trap { site: 1 },
            Inst::Label(77),
            Inst::Load {
                dst: 0,
                address: 3,
                volatile: false,
            },
            Inst::Binary {
                dst: 0,
                op: if mode == 0 { Binary::Shl } else { Binary::Shr },
                lhs: 0,
                rhs: 2,
            },
            Inst::Return(Some(0)),
        ],
    }
}
#[test]
fn address_value_shifted_overlap_captures_the_complete_source_before_publication() {
    let p = program(
        [1, 2, 4]
            .into_iter()
            .flat_map(|width| {
                (0..3).flat_map(move |mode| {
                    (-3..=3).map(move |offset| addressed_kernel(width, mode, offset))
                })
            })
            .collect(),
    );
    for enabled in [false, true] {
        for cfg in [false, true] {
            let mut native = Native::new(&p, enabled, cfg);
            for width in [1, 2, 4] {
                for mode in 0..3 {
                    for offset in -3i16..=3 {
                        let n = format!("overlap_{width}_{mode}_{}", offset + 3);
                        let boundary = native.labels[&format!("__eb_label_{n}_b77")];
                        let slot = native.labels[&format!("__eb_value_{n}_0")];
                        let source = slot.wrapping_add_signed(offset);
                        for count in [0, 1, 7, 8, 15, 16, 31, 32, 255] {
                            for pattern in [0u32, 0x7f80ff01, 0x80000000, u32::MAX] {
                                native.put(&n, 0, count, 1);
                                native.cpu.pc = native.labels[&n];
                                native.cpu.sp = 0xfffc;
                                native.cpu.memory[0xfffc..0xfffe].fill(255);
                                native.cpu.steps = 0;
                                while native.cpu.pc != boundary {
                                    assert!(native.cpu.steps < 1000);
                                    native.cpu.step().unwrap();
                                }
                                native.cpu.memory
                                    [usize::from(slot)..usize::from(slot) + usize::from(width)]
                                    .copy_from_slice(&pattern.to_le_bytes()[..usize::from(width)]);
                                let mut bytes = [0u8; 4];
                                bytes[..usize::from(width)].copy_from_slice(
                                    &native.cpu.memory[usize::from(source)
                                        ..usize::from(source) + usize::from(width)],
                                );
                                let wanted =
                                    expected(u32::from_le_bytes(bytes), width, count, mode);
                                while native.cpu.pc != 0xffff {
                                    assert!(native.cpu.steps < 10000);
                                    native.cpu.step().unwrap();
                                }
                                assert_eq!(
                                    native.result(&n, width),
                                    wanted,
                                    "{n} count{count} pattern{pattern:x} enabled{enabled} cfg{cfg}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn volatile_source_and_count_reads_precede_overlapping_final_stores() {
    let source = r#"
#include <cc8b.h>
volatile uint8_t bus[8];
uint32_t volatile_shift(void) {
    uint8_t count=bus[4];
    uint8_t a=bus[0]; uint8_t b=bus[1]; uint8_t c=bus[2]; uint8_t d=bus[3];
    uint32_t value=(uint32_t)a|((uint32_t)b<<8)|((uint32_t)c<<16)|((uint32_t)d<<24);
    uint32_t result=count<32u?value<<count:0u;
    bus[1]=(uint8_t)result;bus[2]=(uint8_t)(result>>8);bus[3]=(uint8_t)(result>>16);bus[4]=(uint8_t)(result>>24);
    return result;
}
"#;
    for optimize in [false, true] {
        let p = c99::compile(source, &[], &["volatile_shift".into()], optimize).unwrap();
        for enabled in [false, true] {
            let mut native = Native::new(&p, enabled, true);
            let base = native.labels["bus"];
            native.cpu.trace(base, 8);
            for value in corpus() {
                for count in (0..=32).chain([255]) {
                    let start = usize::from(base);
                    let bytes = value.to_le_bytes();
                    native.cpu.memory[start..start + 4].copy_from_slice(&bytes);
                    native.cpu.memory[start + 4] = count as u8;
                    native.cpu.call(native.labels["volatile_shift"]).unwrap();
                    let wanted = expected(value, 4, count, 0);
                    assert_eq!(native.result("volatile_shift", 4), wanted);
                    let mut trace = vec![Access::Read {
                        address: base + 4,
                        value: count as u8,
                    }];
                    trace.extend(
                        bytes
                            .into_iter()
                            .enumerate()
                            .map(|(i, value)| Access::Read {
                                address: base + i as u16,
                                value,
                            }),
                    );
                    trace.extend(
                        wanted
                            .to_le_bytes()
                            .into_iter()
                            .enumerate()
                            .map(|(i, value)| Access::Write {
                                address: base + 1 + i as u16,
                                value,
                            }),
                    );
                    assert_eq!(
                        native.cpu.accesses, trace,
                        "value{value:x} count{count} enabled{enabled} optimize{optimize}"
                    );
                }
            }
        }
    }
}
