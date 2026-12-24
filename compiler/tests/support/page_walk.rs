//! Bounded word subscripts with variable first elements and a partial last page.
pub const SOURCE: &str = r#"
#include <cc8b.h>
CC8B_BSS uint8_t input[317], output[317];

uint16_t find(uint16_t i, uint16_t key) {
    while (i < 317u) {
        if (input[i] == (uint8_t)key) return i;
        ++i;
    }
    return 317u;
}

uint16_t fill(uint16_t i, uint16_t value) {
    while (i < 317u) {
        output[i] = (uint8_t)value;
        ++i;
    }
    return i;
}
"#;

const SIZE: usize = 317;

pub struct Walk {
    pub entry: &'static str,
    pub object: &'static str,
    pub start: u32,
    pub value: u32,
    pub data: [u8; SIZE],
    pub answer: u32,
    pub accesses: Vec<(char, u32, u8)>,
}

pub fn exercise(mut run: impl FnMut(Walk) -> u64) -> u64 {
    let mut clocks = 0;
    // Include every low byte, the partial page, empty ranges and high
    // bytes large enough to wrap the unused preheader address.
    for start in (0..=SIZE + 1).chain([512, 0x7fff, 0xffff]) {
        let value = (start as u16).wrapping_mul(937).wrapping_add(251);
        let key = value as u8;
        for hit in [start, 255, 256, SIZE - 1, SIZE] {
            let mut data = [!key; SIZE];
            if hit < SIZE {
                data[hit] = key;
            }
            let found = (start..SIZE).find(|&i| data[i] == key).unwrap_or(SIZE);
            clocks += run(Walk {
                entry: "find",
                object: "input",
                start: start as u32,
                value: value.into(),
                data,
                answer: found as u32,
                accesses: (start..(found + 1).min(SIZE))
                    .map(|i| ('R', i as u32, data[i]))
                    .collect(),
            });
        }
        clocks += run(Walk {
            entry: "fill",
            object: "output",
            start: start as u32,
            value: value.into(),
            data: [!key; SIZE],
            answer: start.max(SIZE) as u32,
            accesses: (start..SIZE).map(|i| ('W', i as u32, key)).collect(),
        });
    }
    clocks
}
