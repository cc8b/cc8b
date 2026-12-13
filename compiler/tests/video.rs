//! The C interface names a destination in video memory. Verify the mapped
//! implementation independently of the register trace on the X16 adapter.
//! Reuse the mapped-memory harness for CPU data banks on hosts and 8-bit CPUs.
mod support;
mod z80_support;

use eightbit_c::{c99, z80};
use std::{collections::HashMap, fs, path::Path, process::Command};
use support::MemoryAccess::{Read, Write};

const PROGRAM: &str = r#"
#include <cc8b_video.h>
uint8_t data[512];
uint8_t bank, length, value;
uint16_t offset;
const uint8_t *source;
void upload(void) { eb_vram_copy(1u, 0x0180u, data, 16u); }
void clear(void) { eb_vram_fill(0u, 0x0280u, 0x55u, 16u); }
void stream(void) { eb_vram_copy(bank, offset, source, length); }
void repeat(void) { eb_vram_fill(bank, offset, value, length); }
void single(void) { eb_vram_copy(0u, 0u, data, 1u); }
void empty(void) { eb_vram_fill(1u, 8u, ++value, 0u); }
void pair(void) {
    eb_vram_fill(0u, 0u, value++, 1u);
    eb_vram_copy(0u, 1u, &data[2], 1u);
}
"#;

const MAPPED: &str = r#"
volatile uint8_t screen[2][768];
uint8_t selections;
volatile uint8_t *eb_vram_bank(uint8_t page) {
    ++selections;
    return screen[page];
}
uint8_t check(void) {
    uint8_t i;
    selections = 0u;
    value = 0u;
    for (i = 0u; i < 16u; ++i) data[i] = (uint8_t)(i + 1u);
    empty();
    if (selections != 0u || value != 1u) return 1u;
    upload();
    clear();
    if (selections != 2u) return 2u;
    for (i = 0u; i < 16u; ++i) {
        if (screen[1][0x0180u + i] != data[i]) return 3u;
        if (screen[0][0x0280u + i] != 0x55u) return 4u;
    }
    return 0u;
}
#ifndef __EIGHTBIT__
int main(void) { return check(); }
#endif
"#;

fn labels(file: &Path) -> HashMap<String, u16> {
    fs::read_to_string(file.with_extension("lbl"))
        .unwrap()
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            if words.next()? != "al" {
                return None;
            }
            let addr = u16::from_str_radix(words.next()?, 16).ok()?;
            Some((words.next()?.trim_start_matches('.').to_owned(), addr))
        })
        .collect()
}

fn field(file: &Path, name: &str) -> u16 {
    fs::read_to_string(file.with_extension("json"))
        .unwrap()
        .lines()
        .find_map(|l| l.trim().strip_prefix(&format!("\"{name}\": ")))
        .unwrap()
        .trim_end_matches(',')
        .parse()
        .unwrap()
}

#[test]
fn mapped_adapter_runs_the_same_calls_on_both_cpus_and_hosts() {
    check_mapping("video", &format!("{PROGRAM}\n{MAPPED}"));
}

#[test]
fn mapped_cpu_memory_selects_every_bank_once_per_access() {
    check_mapping(
        "far",
        r#"
#include <stdint.h>
#define CC8B_FAR_MAPPED
#include <cc8b.h>

volatile uint8_t pages[2][258];
uint8_t selections;
volatile uint8_t *eb_far_bank(uint8_t bank) {
    ++selections;
    return pages[bank == 0xffu];
}

uint8_t check(void) {
    uint8_t page = 0xfeu, value = 0x34u;
    uint16_t offset = 256u;
    selections = 0u;
    eb_poke_far(page++, offset++, value++);
    eb_poke_far(page, 256u, value);
    if (offset != 257u || value != 0x35u || page != 0xffu) return 1u;
    if (eb_peek_far(0xfeu, 256u) != 0x34u) return 2u;
    if (eb_peek_far(0xffu, 256u) != 0x35u) return 3u;
    (void)eb_peek_far(0xffu, 256u);
    if (selections != 5u) return 4u;
    return 0u;
}
#ifndef __EIGHTBIT__
int main(void) { return check(); }
#endif
"#,
    );
}

fn check_mapping(adapter: &str, source: &str) {
    let dir = std::env::temp_dir().join(format!("cc8b-{adapter}-map-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let c = dir.join("mapped.c");
    fs::write(&c, source).unwrap();
    for cc in support::host_compilers() {
        let exe = dir.join("mapped");
        assert!(Command::new(cc)
            .args([
                "-std=c99",
                "-pedantic",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-Iinclude",
                "-O2"
            ])
            .arg(&c)
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap()
            .success());
        assert!(Command::new(&exe).status().unwrap().success());
    }
    for opt in [true, false] {
        let program = c99::compile(source, &[], &["check".into()], opt).unwrap();
        for is_z80 in [true, false] {
            let file = dir.join("mapped.bin");
            if is_z80 {
                z80::link::build(
                    &z80::backend::emit(&program).unwrap(),
                    &file,
                    &program.roots,
                )
                .unwrap();
            } else {
                c99::link::build(
                    &c99::backend::emit(&program).unwrap(),
                    &file,
                    &program.roots,
                )
                .unwrap();
            }
            let image = fs::read(&file).unwrap();
            let symbols = labels(&file);
            let origin = field(&file, "rom_origin");
            let ram = field(&file, "bss_origin");
            let size = field(&file, "bss_bytes") as usize;
            let result = symbols["check__result"] as usize;
            let memory = if is_z80 {
                let mut cpu = z80_support::Cpu::new(&image, origin);
                cpu.allow_memory(ram, size);
                cpu.memory[result] = 255;
                cpu.call(symbols["check"]).unwrap();
                cpu.memory
            } else {
                let mut cpu = support::Cpu::new(&image, origin);
                cpu.allow_user_memory(ram, size).unwrap();
                cpu.memory[result] = 255;
                cpu.call(symbols["check"], &[]).unwrap();
                cpu.memory
            };
            assert_eq!(memory[result], 0, "z80={is_z80} optimized={opt}");
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn video_intrinsics_reject_incompatible_signatures() {
    for decl in [
        "void __cc8b_vram_copy(uint8_t bank);",
        "void __cc8b_vram_copy(uint8_t bank,uint16_t off,uint8_t data,uint8_t n);",
        "void __cc8b_vram_fill(uint8_t bank,uint16_t off,uint8_t x,uint8_t n) {}",
    ] {
        let s = format!("#include <stdint.h>\n{decl}\nvoid f(void) {{}}");
        assert!(c99::compile(&s, &[], &[], true)
            .unwrap_err()
            .contains("reserved video"));
    }
}

#[test]
fn x16_ordered_copy_fill_and_argument_snapshots() {
    let dir = std::env::temp_dir().join(format!("cc8b-video-out-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("io.bin");
    for opt in [true, false] {
        let program =
            c99::compile(PROGRAM, &[("CC8B_VIDEO_X16".into(), "1".into())], &[], opt).unwrap();
        assert!(z80::backend::emit(&program)
            .unwrap_err()
            .contains("CC8B_VIDEO_X16"));
        let asm = c99::backend::emit(&program).unwrap();
        c99::link::build(&asm, &file, &program.roots).unwrap();
        let symbols = labels(&file);
        let mut cpu = support::Cpu::new(&fs::read(&file).unwrap(), field(&file, "rom_origin"));
        cpu.allow_user_memory(
            field(&file, "bss_origin"),
            field(&file, "bss_bytes") as usize,
        )
        .unwrap();
        cpu.allow_user_memory(0x9f20, 32).unwrap();
        cpu.trace_user_memory(true);
        let data = usize::from(symbols["data"]);
        for i in 0..512 {
            cpu.memory[data + i] = (i as u8).wrapping_mul(41);
        }
        let var = |name: &str| usize::from(symbols[name]);
        // Compare the entire hand-assembled upload, including address setup.
        if opt {
            let [lo, hi] = symbols["data"].to_le_bytes();
            let hand = [
                0xa9, 0x80, 0x8d, 0x20, 0x9f, 0xa9, 1, 0x8d, 0x21, 0x9f, 0xa9, 0x11, 0x8d, 0x22,
                0x9f, 0xa0, 0, 0xb9, lo, hi, 0x8d, 0x23, 0x9f, 0xc8, 0xc0, 16, 0xd0, 0xf5, 0x60,
            ];
            assert_eq!(&cpu.memory[var("upload")..var("clear")], &hand, "{asm}");
        }
        let setup = |bank: u8, offset: u16| {
            vec![
                Write {
                    address: 0x9f20,
                    value: offset as u8,
                },
                Write {
                    address: 0x9f21,
                    value: (offset >> 8) as u8,
                },
                Write {
                    address: 0x9f22,
                    value: 0x10 | bank,
                },
            ]
        };
        let write = |value| Write {
            address: 0x9f23,
            value,
        };
        let trace = |cpu: &support::Cpu| {
            cpu.memory_accesses()
                .iter()
                .copied()
                .filter(|e| match e {
                    Read { address, .. } | Write { address, .. } => {
                        (0x9f20..0x9f40).contains(address)
                    }
                })
                .collect::<Vec<_>>()
        };
        for (name, bank, offset, len) in [
            ("upload", 1, 0x180, 16),
            ("clear", 0, 0x280, 16),
            ("single", 0, 0, 1),
        ] {
            cpu.call(symbols[name], &[]).unwrap();
            let mut expected = setup(bank, offset);
            expected.extend((0..len).map(|i| {
                write(if name == "clear" {
                    0x55
                } else {
                    cpu.memory[data + i]
                })
            }));
            assert_eq!(trace(&cpu), expected);
            if name == "upload" && opt {
                assert_eq!(cpu.last_cycles(), 265);
            }
        }
        cpu.memory[var("value")] = 6;
        cpu.call(symbols["empty"], &[]).unwrap();
        assert!(trace(&cpu).is_empty());
        assert_eq!(cpu.memory[var("value")], 7);
        cpu.call(symbols["pair"], &[]).unwrap();
        let mut pair = setup(0, 0);
        pair.push(write(7));
        pair.extend(setup(0, 1));
        pair.push(write(cpu.memory[data + 2]));
        assert_eq!(trace(&cpu), pair);
        assert_eq!(cpu.memory[var("value")], 8);

        // Pointer starts at the last byte of a page. Check all byte counts,
        // including zero, against the exact address and order of every write.
        let start = data + 255;
        cpu.memory[var("source")..var("source") + 2].copy_from_slice(&(start as u16).to_le_bytes());
        for n in 0..=255u8 {
            let offset = 0xff00 | u16::from(!n);
            let bank = n & 1;
            cpu.memory[var("bank")] = bank;
            cpu.memory[var("offset")..var("offset") + 2].copy_from_slice(&offset.to_le_bytes());
            cpu.memory[var("length")] = n;
            cpu.memory[var("value")] = !n;
            for name in ["stream", "repeat"] {
                cpu.call(symbols[name], &[]).unwrap();
                let mut expected = if n == 0 { vec![] } else { setup(bank, offset) };
                expected.extend((0..usize::from(n)).map(|i| {
                    write(if name == "stream" {
                        cpu.memory[start + i]
                    } else {
                        !n
                    })
                }));
                assert_eq!(trace(&cpu), expected, "{name} count={n}, optimized={opt}");
                let reads: Vec<_> = cpu
                    .memory_accesses()
                    .iter()
                    .filter_map(|a| match *a {
                        Read { address, .. }
                            if (data..data + 512).contains(&(address as usize)) =>
                        {
                            Some(address as usize)
                        }
                        _ => None,
                    })
                    .collect();
                let len = if name == "stream" { usize::from(n) } else { 0 };
                assert_eq!(reads, (start..start + len).collect::<Vec<_>>());
            }
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
