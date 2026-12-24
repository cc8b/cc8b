//! Check return flags on zero, negative and positive exits, including the
//! order and values of the conditional volatile accesses in each caller.
pub const SOURCE: &str = r#"
#include <stdint.h>
volatile uint8_t inputs[2];

static uint8_t sample(void) {
    uint8_t x = inputs[0];
    if (x == 1u) return 0u;
    if (x & 0x80u) return (uint8_t)(x ^ 0x80u);
    return (uint8_t)(x + 1u);
}

uint8_t decide(uint8_t tag) {
    if (sample()) return tag;
    return 29u;
}

uint8_t latch(uint8_t tag) {
    if (sample()) inputs[1] = tag;
    return inputs[1];
}

uint8_t high(uint8_t tag) {
    if (sample() & 0x80u) return tag;
    return 42u;
}
"#;

pub const ENTRIES: [&str; 3] = ["decide", "latch", "high"];

pub fn exercise(mut run: impl FnMut(&str, u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for x in 0..=u8::MAX {
        let value = match x {
            1 => 0,
            128.. => x & 127,
            _ => x + 1,
        };
        for tag in [0u8, 1, 127, 128, 255] {
            let data = [x, !tag];
            let read = [('R', 0, x)];
            clocks += run(
                "decide",
                tag,
                &data,
                &read,
                if value != 0 { tag } else { 29 },
            );
            clocks += run(
                "high",
                tag,
                &data,
                &read,
                if value >= 128 { tag } else { 42 },
            );
            if value == 0 {
                clocks += run("latch", tag, &data, &[read[0], ('R', 1, !tag)], !tag);
            } else {
                clocks += run(
                    "latch",
                    tag,
                    &data,
                    &[read[0], ('W', 1, tag), ('R', 1, tag)],
                    tag,
                );
            }
        }
    }
    clocks
}
