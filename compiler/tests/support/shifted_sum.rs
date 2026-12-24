//! The first three quotients include bit eight of a nonnegative sum.
//! An explicit truncation or a wide operand changes the result.
pub const SOURCE: &str = r#"
#include <stdint.h>
uint8_t half(uint8_t x, uint8_t y) { return ((uint16_t)x + y) >> 1; }
uint8_t factor(uint8_t x, uint8_t y) { return ((uint16_t)x + y) >> 3; }
uint8_t top(uint8_t x, uint8_t y) { return ((uint16_t)x + y) >> 8; }
uint8_t wide(uint16_t x, uint16_t y) { return (uint16_t)(x + y) >> 3; }
uint8_t wrapped(uint8_t x, uint8_t y) { return (uint8_t)(x + y) >> 1; }
"#;
pub const NAMES: [&str; 5] = ["half", "factor", "top", "wide", "wrapped"];

pub fn exercise(mut run: impl FnMut(&str, u32, u32) -> u32) {
    for x in 0..=255 {
        for y in 0..=255 {
            let sum = x + y;
            for (name, expected) in [
                ("half", sum >> 1),
                ("factor", sum >> 3),
                ("top", sum >> 8),
                ("wrapped", (sum & 255) >> 1),
            ] {
                assert_eq!(run(name, x, y), expected, "{name}({x},{y})");
            }
        }
    }
    for x in [0, 1, 255, 256, 511, 0x7fff, 0x8000, 0xffff] {
        for y in [0, 1, 7, 255, 256, 512, 0x8000, 0xffff] {
            assert_eq!(run("wide", x, y), ((x + y) >> 3) & 255, "wide({x},{y})");
        }
    }
}
