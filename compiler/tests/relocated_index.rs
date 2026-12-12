//! Exercise a word-indexed window through every input address. A nonzero
//! low-byte bias exercises both outcomes of the carry into the high byte.
mod support;
use eightbit_c::c99;
use std::{collections::HashMap, fs};
use support::{Cpu, MemoryAccess};

const SOURCE: &str = r#"
#include <stdint.h>
volatile uint8_t window[1024];
uint8_t sample(uint16_t address) {
    if (address >= 0x4500u && address < 0x4800u)
        return window[(uint16_t)(address - 0x44a5u)];
    return 0;
}
void send(uint16_t address, uint8_t value) {
    if (address >= 0x4500u && address < 0x4800u)
        window[(uint16_t)(address - 0x44a5u)] = value;
}
"#;

// Public static-slot ABI, including both checks and the return store.
// The table's link address is less than the bias. Only its low word matters.
const HAND: &str = r#"
.segment "CODE"
.export hand, hand_end
hand:
    lda sample__arg0+1
    cmp #$45
    bcc outside
    cmp #$48
    bcs outside
    clc
    lda sample__arg0
    adc #<(__eb_obj_window-$44a5)
    sta __eb_src
    lda sample__arg0+1
    adc #>(__eb_obj_window-$44a5)
    sta __eb_src+1
    ldy #0
    lda (__eb_src),y
    sta sample__result
    rts
outside:
    lda #0
    sta sample__result
    rts
hand_end:
"#;

#[test]
fn biased_word_access_matches_handwritten_and_preserves_device_trace() {
    let directory = std::env::temp_dir().join(format!("cc8b-relocated-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let bin = directory.join("window.bin");
    let program = c99::compile(SOURCE, &[], &[], true).unwrap();
    let assembly = c99::backend::emit(&program).unwrap();
    assert_eq!(
        assembly.matches("#<(__eb_obj_window-17573)").count(),
        2,
        "{assembly}"
    );
    c99::link::build(&(assembly + HAND), &bin, &program.roots).unwrap();
    let labels: HashMap<String, u16> = fs::read_to_string(bin.with_extension("lbl"))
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
        .collect();
    let origin = labels["sample"];
    let mut cpu = Cpu::new(&fs::read(&bin).unwrap(), origin);
    cpu.allow_user_memory(0x200, usize::from(origin) - 0x200)
        .unwrap();
    cpu.trace_user_memory(true);
    let base = labels["window"];
    let device = base..base + 1024;
    let mut clocks = [0u64; 2];
    for address in 0..=u16::MAX {
        let value = (address as u8).wrapping_mul(37) | 1;
        let valid = (0x4500..0x4800).contains(&address);
        let pos = base.wrapping_add(address.wrapping_sub(0x44a5));
        for (i, entry) in ["sample", "hand", "send"].iter().enumerate() {
            let arg = usize::from(labels[if i == 2 { "send__arg0" } else { "sample__arg0" }]);
            cpu.memory[arg..arg + 2].copy_from_slice(&address.to_le_bytes());
            cpu.memory[usize::from(labels["send__arg1"])] = !value;
            if valid {
                cpu.memory[usize::from(pos)] = value;
            }
            cpu.call(labels[*entry], &[]).unwrap();
            if i < 2 {
                assert_eq!(
                    cpu.memory[usize::from(labels["sample__result"])],
                    if valid { value } else { 0 }
                );
                if valid {
                    clocks[i] += cpu.last_cycles();
                }
            }
            let mut events =
                cpu.memory_accesses()
                    .iter()
                    .copied()
                    .filter(|event| match event {
                        MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. } => device.contains(address),
                    });
            assert_eq!(
                events.next(),
                valid.then_some(if i == 2 {
                    MemoryAccess::Write {
                        address: pos,
                        value: !value,
                    }
                } else {
                    MemoryAccess::Read {
                        address: pos,
                        value,
                    }
                })
            );
            assert_eq!(events.next(), None);
        }
    }
    let generated = labels["send"] - origin;
    let hand = labels["hand_end"] - labels["hand"];
    println!(
        "read: {generated} vs {hand} hand bytes; {} vs {} hand cycles over 768 in-range calls",
        clocks[0], clocks[1]
    );
    assert!(generated <= hand && clocks[0] <= clocks[1]);
    fs::remove_dir_all(directory).unwrap();
}
