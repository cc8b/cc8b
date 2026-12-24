//! A cyclic list and a branch join exercise direct-page indexing. Check
//! every cell after both walks, including all cells that must stay untouched.
pub const SOURCE: &str = r#"
#include <cc8b.h>
CC8B_HOT uint8_t cells[64];

uint8_t follow(uint8_t start) {
    uint8_t i = start & 63u;
    for (;;) {
        uint8_t next = cells[i];
        if (next >= 64u) return next;
        cells[i] = 255u;
        i = next;
    }
}

uint8_t visit(uint8_t tag) {
    uint8_t i = tag & 31u;
    if (tag & 0x80u) ++i;
    if (cells[i] < tag) cells[i] ^= tag;
    return cells[i];
}
"#;

pub const ENTRIES: [&str; 2] = ["follow", "visit"];

pub fn exercise(mut run: impl FnMut(&str, u8, &[u8; 64], u8, &[u8; 64]) -> u64) -> u64 {
    let mut clocks = 0;
    for tag in 0..=u8::MAX {
        let mut chain: [u8; 64] = std::array::from_fn(|i| ((i + 17) & 63) as u8);
        if tag & 64 != 0 {
            chain[5] = tag;
        }
        let mut expected = chain;
        let mut i = usize::from(tag & 63);
        while expected[i] < 64 {
            i = usize::from(std::mem::replace(&mut expected[i], 255));
        }
        clocks += run("follow", tag, &chain, expected[i], &expected);

        let cells = std::array::from_fn(|i| (i as u8).wrapping_mul(89) ^ 93);
        let mut expected = cells;
        let i = usize::from(tag & 31) + usize::from(tag >> 7);
        if expected[i] < tag {
            expected[i] ^= tag;
        }
        clocks += run("visit", tag, &cells, expected[i], &expected);
    }
    clocks
}
