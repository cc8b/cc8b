//! Execute hand-assembled and generated NMOS 6502 code under the same ABI.
//! The wrapped base makes the two low-byte carries and high-byte overflow
//! observable independently.
mod support;
use eightbit_c::c99;
use std::{collections::HashMap, fs};
use support::Cpu;

const SOURCE: &str = r#"
#include <stdint.h>

uint16_t scaled(uint8_t index, uint8_t displacement) {
    uint8_t offset = (uint8_t)(displacement - 9u);
    return (uint16_t)(0xffddu + ((uint16_t)index << 2) + offset);
}
uint16_t twice(uint8_t index) { return (uint16_t)index << 1; }
uint16_t left(uint16_t v) { return (uint16_t)(v << 2); }
uint16_t right(uint16_t v) { return v >> 2; }
int16_t arithmetic(int16_t v) { return v >> 2; }
uint16_t reused(uint8_t v) {
    uint16_t product = (uint16_t)v << 2;
    return (uint16_t)((product + 0x3456u) ^ product);
}
uint16_t sign_extend(int8_t v) { return (uint16_t)((uint16_t)v << 2); }
"#;

// Keep the offset in a zero-page scratch byte. Take the two upper bits of
// the index into X with weights 2 and 1. The high byte wraps on increment.
const HAND: &str = r#"
.segment "CODE"
.export hand_scaled, hand_end
hand_scaled:
    lda scaled__arg1
    sec
    sbc #9
    sta __eb_tmp
    lda scaled__arg0
    ldx #$ff
    asl a
    bcc :+
    inx
    inx
:   asl a
    bcc :+
    inx
:   clc
    adc #$dd
    bcc :+
    inx
:   clc
    adc __eb_tmp
    bcc :+
    inx
:   sta scaled__result
    stx scaled__result+1
    rts
hand_end:
"#;

struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
}
impl Native {
    fn build(flat: bool) -> Self {
        let program = c99::compile(SOURCE, &[], &[], true).unwrap();
        let mut asm = if flat {
            c99::backend::emit_flat_with_profile(&program, Default::default(), &Default::default())
                .unwrap()
        } else {
            c99::backend::emit(&program).unwrap()
        };
        asm.push_str(HAND);
        let dir = std::env::temp_dir().join(format!(
            "cc8b-shift-{}-{:?}-{flat}",
            std::process::id(),
            std::thread::current().id()
        ));
        let path = dir.join("image.bin");
        c99::link::build(&asm, &path, &program.roots).unwrap();
        let manifest = fs::read_to_string(path.with_extension("json")).unwrap();
        let origin = manifest
            .lines()
            .find_map(|l| l.trim().strip_prefix("\"rom_origin\": "))
            .unwrap()
            .trim_end_matches(',')
            .parse::<u16>()
            .unwrap();
        let symbols = fs::read_to_string(path.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                (parts.next()? == "al").then_some(())?;
                let addr = u16::from_str_radix(parts.next()?, 16).ok()?;
                Some((parts.next()?.trim_start_matches('.').to_owned(), addr))
            })
            .collect();
        let mut cpu = Cpu::new(&fs::read(&path).unwrap(), origin);
        if origin > 0x200 {
            cpu.allow_user_memory(0x200, usize::from(origin) - 0x200)
                .unwrap();
        }
        fs::remove_dir_all(dir).unwrap();
        Self { cpu, symbols }
    }

    fn run(&mut self, name: &str, input: u16) -> (u16, usize, u64) {
        let abi = name.strip_prefix("hand_").unwrap_or(name);
        let a = usize::from(self.symbols[&format!("{abi}__arg0")]);
        if abi == "scaled" {
            self.cpu.memory[a] = input as u8;
            self.cpu.memory[usize::from(self.symbols["scaled__arg1"])] = (input >> 8) as u8;
        } else if matches!(abi, "twice" | "reused" | "sign_extend") {
            self.cpu.memory[a] = input as u8;
        } else {
            self.cpu.memory[a..a + 2].copy_from_slice(&input.to_le_bytes());
        }
        let (_, steps) = self.cpu.call(self.symbols[name], &[]).unwrap();
        let r = usize::from(self.symbols[&format!("{abi}__result")]);
        let value = u16::from_le_bytes(self.cpu.memory[r..r + 2].try_into().unwrap());
        (value, steps, self.cpu.last_cycles())
    }
}

#[test]
fn scaled_index_and_two_carries_match_handwritten_costs() {
    for flat in [true, false] {
        let mut native = Native::build(flat);
        let labels = &native.symbols;
        let hand_size = labels["hand_end"] - labels["hand_scaled"];
        let size = labels["twice"] - labels["scaled"];
        let mut total = [0u64; 2];
        for input in 0..=u16::MAX {
            let offset = ((input >> 8) as u8).wrapping_sub(9);
            let wanted = 0xffddu16
                .wrapping_add((input & 255) * 4)
                .wrapping_add(u16::from(offset));
            let (v, steps, cycles) = native.run("scaled", input);
            let (reference, hand_steps, hand_cycles) = native.run("hand_scaled", input);
            assert_eq!((v, reference), (wanted, wanted), "input {input:04x}");
            assert!(steps <= hand_steps);
            total[0] += cycles;
            total[1] += hand_cycles;
        }
        // A frame outside zero page needs two longer accesses to offset.
        // Placement can also put one taken branch across a page boundary.
        let extra = if flat { 0 } else { 2 };
        eprintln!("flat={flat}: scaled {size} B vs hand {hand_size} B, total cycles {total:?}");
        assert!(size <= hand_size + extra);
        assert!(total[0] <= total[1] + 65536 * u64::from(extra + 1));
    }
}

#[test]
fn exhaustive_word_shifts_and_widening_boundaries() {
    let mut native = Native::build(true);
    for word in 0..=u16::MAX {
        for (name, expected) in [
            ("left", word << 2),
            ("right", word >> 2),
            ("arithmetic", ((word as i16) >> 2) as u16),
        ] {
            let (actual, _, _) = native.run(name, word);
            assert_eq!(actual, expected, "{name}({word})");
        }
    }
    for byte in 0..=255u16 {
        let product = byte << 2;
        assert_eq!(native.run("twice", byte).0, byte << 1);
        assert_eq!(native.run("reused", byte).0, (product + 0x3456) ^ product);
        assert_eq!(native.run("sign_extend", byte).0, (byte as i8 as u16) << 2);
    }
}
