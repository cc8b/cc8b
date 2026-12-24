//! A private byte argument is still in the index on both returns, even
//! when a second subscript uses the other index. Vary which calls execute,
//! which one ends the scan and whether a conditional store is reached.
pub const SOURCE: &str = r#"
#include <cc8b.h>
CC8B_HOT uint8_t trace[33];

static uint8_t capture(uint8_t i) {
    uint8_t v = trace[i + 8u];
    if (v == 255u) return 1u;
    trace[i + 24u] = trace[24u + (v & 7u)] ^ 0x55u;
    return 0u;
}

uint8_t poll(uint8_t index) {
    return capture(index & 7u);
}

void scan(uint8_t salt) {
    uint8_t i = 8u;
    while (i) {
        --i;
        uint8_t value = trace[i];
        if (value & 128u) continue;
        uint8_t folded = value ^ salt;
        if (folded < 19u && i < 6u) trace[32] = 1u;
        trace[i + 16u] = folded & 7u;
        if (capture(i)) return;
    }
}
"#;

pub const ENTRIES: [&str; 2] = ["poll", "scan"];

type Data = [u8; 33];

fn capture(data: &mut Data, i: usize) -> bool {
    let v = data[8 + i];
    if v == u8::MAX {
        return true;
    }
    data[24 + i] = data[24 + usize::from(v & 7)] ^ 0x55;
    false
}

pub fn exercise(mut run: impl FnMut(&str, u8, &Data, &Data, Option<u8>) -> u64) -> u64 {
    let mut clocks = 0;
    for mask in 0..=u8::MAX {
        let mut input: Data =
            std::array::from_fn(|i| mask.wrapping_add(37u8.wrapping_mul(i as u8)));
        let index = usize::from(mask & 7);
        if mask & 8 != 0 {
            input[8 + index] = u8::MAX;
        }
        let mut expected = input;
        let hit = capture(&mut expected, index);
        clocks += run("poll", mask, &input, &expected, Some(u8::from(hit)));

        for stop in 0..=8 {
            let salt = mask.rotate_left(2).wrapping_add(stop * 17);
            for i in 0..8 {
                let low = (salt ^ (3 * i + stop)) & 127;
                input[usize::from(i)] = low | if mask & (1 << i) != 0 { 128 } else { 0 };
                input[8 + usize::from(i)] = if i == stop { 255 } else { (mask ^ i) & 127 };
            }
            let mut expected = input;
            for i in (0..8).rev() {
                let value = expected[i];
                if value & 128 != 0 {
                    continue;
                }
                let folded = value ^ salt;
                if folded < 19 && i < 6 {
                    expected[32] = 1;
                }
                expected[16 + i] = folded & 7;
                if capture(&mut expected, i) {
                    break;
                }
            }
            clocks += run("scan", salt, &input, &expected, None);
        }
    }
    clocks
}
