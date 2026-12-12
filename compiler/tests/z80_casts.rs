//! Exhaustive widening conversions and address formation, against both host
//! compilers and an independently assembled memory-ABI reference routine.
#[path = "z80_support/mod.rs"]
mod z80_support;

use eightbit_c::{c99, z80};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use z80_support::Cpu;

const SOURCE: &str = r#"
#include <cc8b.h>
uint16_t u8_word(uint8_t x) { return (uint16_t)x; }
int16_t s8_word(int8_t x) { return (int16_t)x; }
uint32_t u8_long(uint8_t x) { return (uint32_t)x; }
int32_t s8_long(int8_t x) { return (int32_t)x; }
uint32_t u16_long(uint16_t x) { return (uint32_t)x; }
int32_t s16_long(int16_t x) { return (int32_t)x; }
uint8_t values[256];
uint8_t indexed(uint8_t x, int8_t delta) {
    uint16_t at = (uint16_t)((uint32_t)x + (uint32_t)(int32_t)delta);
    if (at < 256u) return values[at];
    return (uint8_t)(at >> 8);
}
"#;
const NAMES: [&str; 7] = [
    "u8_word", "s8_word", "u8_long", "s8_long", "u16_long", "s16_long", "indexed",
];

fn field(manifest: &str, key: &str) -> usize {
    manifest
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{key}\": "))
                .map(|value| value.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}

struct Native {
    cpu: Cpu,
    labels: BTreeMap<String, u16>,
    code_bytes: usize,
    directory: PathBuf,
}
impl Native {
    fn new(source: &str, directory: PathBuf, cfg_registers: bool) -> Self {
        fs::create_dir_all(&directory).unwrap();
        let roots = NAMES
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        let program = c99::compile(source, &[], &roots, true).unwrap();
        let assembly = z80::backend::emit_with_options(
            &program,
            z80::backend::EmitOptions {
                register_abi: true,
                cfg_registers,
                ..Default::default()
            },
        )
        .unwrap();
        let binary = directory.join("casts.bin");
        z80::link::build(&assembly, &binary, &roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let mut cpu = Cpu::new(
            &fs::read(&binary).unwrap(),
            field(&manifest, "rom_origin") as u16,
        );
        let origin = field(&manifest, "ram_origin");
        let length = field(&manifest, "ram_bytes");
        cpu.allow_memory(origin as u16, length);
        cpu.memory[origin..origin + length].fill(0);
        let data = fs::read(binary.with_extension("data.bin")).unwrap();
        cpu.memory[origin..origin + data.len()].copy_from_slice(&data);
        let labels = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .map(|line| {
                let words = line.split_whitespace().collect::<Vec<_>>();
                (
                    words[2].trim_start_matches('.').to_owned(),
                    u16::from_str_radix(words[1], 16).unwrap(),
                )
            })
            .collect();
        Self {
            cpu,
            labels,
            code_bytes: field(&manifest, "code_bytes"),
            directory,
        }
    }
    fn call(&mut self, name: &str, value: u16, extra: u8, width: usize) -> u32 {
        let parameter = usize::from(self.labels[&format!("{name}__arg0")]);
        self.cpu.memory[parameter] = value as u8;
        if name.starts_with("u16") || name.starts_with("s16") {
            self.cpu.memory[parameter + 1] = (value >> 8) as u8;
        }
        if name == "indexed" {
            self.cpu.memory[usize::from(self.labels["indexed__arg1"])] = extra;
        }
        self.cpu.call(self.labels[name]).unwrap_or_else(|error| {
            panic!(
                "{name}({value},{extra}): {error}; {}",
                self.directory.display()
            )
        });
        let result = usize::from(self.labels[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..width].copy_from_slice(&self.cpu.memory[result..result + width]);
        u32::from_le_bytes(bytes)
    }
}

#[test]
fn all_byte_and_word_widenings_match_hosts_and_handwritten_register_pairs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let directory = root.join(format!("target/z80-casts-{}", std::process::id()));
    let mut old = Native::new(SOURCE, directory.join("old"), false);
    let mut new = Native::new(SOURCE, directory.join("new"), true);
    for native in [&mut old, &mut new] {
        let start = usize::from(native.labels["values"]);
        for index in 0..256 {
            native.cpu.memory[start + index] = (index as u8).wrapping_mul(73) ^ 0x95;
        }
    }
    let hand = directory.join("hand.asm");
    let mut asm = String::from("org 0xd000\n");
    for name in ["u8_word__arg0", "u8_word__result"] {
        asm.push_str(&format!("{name} equ {}\n", new.labels[name]));
    }
    asm.push_str("ld a,(u8_word__arg0)\nld l,a\nld h,0\nld (u8_word__result),hl\nret\n");
    fs::write(&hand, asm).unwrap();
    let built = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
        .arg("--bin")
        .arg(&hand)
        .arg(directory.join("hand.bin"))
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let hand_bytes = fs::read(directory.join("hand.bin")).unwrap();
    assert_eq!(hand_bytes.len(), 10);
    assert_eq!(
        new.labels["s8_word"] - new.labels["u8_word"],
        hand_bytes.len() as u16,
        "generated byte-to-word routine must match the handwritten size"
    );
    new.cpu.add_code(&hand_bytes, 0xd000);

    let mut expected = Vec::new();
    let mut old_cycles = 0;
    let mut new_cycles = 0;
    let mut costs = BTreeMap::<&str, (u64, u64)>::new();
    for value in 0..256u16 {
        for (name, width, wanted) in [
            ("u8_word", 2, u32::from(value)),
            ("s8_word", 2, u32::from(value as i8 as i16 as u16)),
            ("u8_long", 4, u32::from(value)),
            ("s8_long", 4, value as i8 as i32 as u32),
        ] {
            assert_eq!(old.call(name, value, 0, width), wanted);
            old_cycles += old.cpu.cycles;
            assert_eq!(new.call(name, value, 0, width), wanted);
            new_cycles += new.cpu.cycles;
            let totals = costs.entry(name).or_default();
            totals.0 += old.cpu.cycles;
            totals.1 += new.cpu.cycles;
            expected.extend_from_slice(&wanted.to_le_bytes()[..width]);
            if name == "u8_word" {
                assert_eq!(new.cpu.cycles, 50, "generated byte-to-word cycle cost");
                new.cpu.call(0xd000).unwrap();
                let at = usize::from(new.labels["u8_word__result"]);
                assert_eq!(
                    u16::from_le_bytes([new.cpu.memory[at], new.cpu.memory[at + 1]]),
                    value
                );
                assert_eq!(new.cpu.cycles, 50);
            }
        }
    }
    for value in 0..=65535u16 {
        for (name, wanted) in [
            ("u16_long", u32::from(value)),
            ("s16_long", value as i16 as i32 as u32),
        ] {
            assert_eq!(old.call(name, value, 0, 4), wanted);
            old_cycles += old.cpu.cycles;
            assert_eq!(new.call(name, value, 0, 4), wanted);
            new_cycles += new.cpu.cycles;
            let totals = costs.entry(name).or_default();
            totals.0 += old.cpu.cycles;
            totals.1 += new.cpu.cycles;
            expected.extend_from_slice(&wanted.to_le_bytes());
        }
    }
    for value in 0..256u16 {
        for delta in 0..256u16 {
            let at = value.wrapping_add(delta as i8 as i16 as u16);
            let wanted = if at < 256 {
                (at as u8).wrapping_mul(73) ^ 0x95
            } else {
                (at >> 8) as u8
            };
            assert_eq!(
                old.call("indexed", value, delta as u8, 1),
                u32::from(wanted)
            );
            assert_eq!(
                new.call("indexed", value, delta as u8, 1),
                u32::from(wanted)
            );
            expected.push(wanted);
        }
    }
    let driver = r#"
#include <stdio.h>
static void put(uint32_t value, uint8_t bytes) {
    uint8_t i; for(i=0u;i<bytes;++i) putchar((uint8_t)(value >> (8u*i)));
}
int main(void) {
    uint32_t i,j;
    for(i=0UL;i<256UL;++i) values[i]=(uint8_t)((uint8_t)(i*73UL)^0x95u);
    for(i=0UL;i<256UL;++i) {
        put(u8_word((uint8_t)i),2u); put((uint16_t)s8_word((int8_t)i),2u);
        put(u8_long((uint8_t)i),4u); put((uint32_t)s8_long((int8_t)i),4u);
    }
    for(i=0UL;i<65536UL;++i) {put(u16_long((uint16_t)i),4u);put((uint32_t)s16_long((int16_t)i),4u);}
    for(i=0UL;i<256UL;++i) {for(j=0UL;j<256UL;++j) {put(indexed((uint8_t)i,(int8_t)j),1u);}}
    return ferror(stdout)?1:0;
}
"#;
    let source = directory.join("host.c");
    fs::write(&source, format!("{SOURCE}\n{driver}")).unwrap();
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
        let built = Command::new(cc)
            .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
            .arg("-I")
            .arg(root.join("include"))
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let result = Command::new(&binary).output().unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, expected);
    }
    assert!(
        new.code_bytes < old.code_bytes,
        "{} versus {}",
        new.code_bytes,
        old.code_bytes
    );
    assert!(new_cycles < old_cycles, "{new_cycles} versus {old_cycles}");
    for (name, (before, after)) in costs {
        assert!(
            after <= before,
            "{name} regressed from {before} to {after} cycles"
        );
    }
    println!("Z80 exhaustive cast corpus: CODE {} -> {}, widening cycles {old_cycles} -> {new_cycles}; handwritten byte-to-word 10 bytes /50 cycles",old.code_bytes,new.code_bytes);
}
