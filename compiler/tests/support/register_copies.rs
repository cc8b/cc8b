//! Two ways register copies survive local cleanup. A conditional update
//! merges two definitions. An early return leaves two consumers of one index.
pub const SOURCE: &str = r#"
#include <cc8b.h>
CC8B_HOT uint8_t slots[64];
CC8B_HOT uint8_t marks[64];

uint8_t select_bits(uint8_t tag, uint8_t bits) {
    uint8_t i = tag & 63u;
    uint8_t x = slots[i] & 64u;
    if (x && i < 36u) x = 32u;
    return x | bits;
}

uint8_t check_cell(uint8_t tag, uint8_t value) {
    uint8_t i = tag & 63u;
    if (slots[i] < value) return 2u;
    if (marks[i] >= value) return 3u;
    return i < 14u;
}
"#;

pub const ENTRIES: [&str; 2] = ["select_bits", "check_cell"];

pub fn slots() -> [u8; 64] {
    std::array::from_fn(|i| (i as u8).wrapping_mul(187).wrapping_add(3))
}

pub fn marks() -> [u8; 64] {
    std::array::from_fn(|i| (i as u8).wrapping_mul(17).wrapping_add(153))
}

pub fn exercise(mut run: impl FnMut(&str, u8, u8) -> u32) {
    let data = slots();
    let thresholds = marks();
    for tag in 0..=u8::MAX {
        let i = usize::from(tag & 63);
        let bit = match data[i] & 64 {
            0 => 0,
            _ if i < 36 => 32,
            _ => 64,
        };
        for value in 0..=u8::MAX {
            let cell = if data[i] < value {
                2
            } else if thresholds[i] >= value {
                3
            } else {
                u32::from(i < 14)
            };
            assert_eq!(
                run("select_bits", tag, value),
                u32::from(value | bit),
                "{tag}, {value}"
            );
            assert_eq!(run("check_cell", tag, value), cell, "{tag}, {value}");
        }
    }
}
