//! Expand a packed row in either order, including colors with bit 7 set.
pub const SOURCE: &str = r#"
#include <cc8b.h>
CC8B_BSS uint8_t out[8];
void high_first(uint8_t packed, uint8_t color) {
    for (uint8_t i = 0; i < 8; ++i) {
        out[i] = (packed & 128u) ? color : 0;
        packed <<= 1;
    }
}
void low_first(uint8_t packed, uint8_t color) {
    for (uint8_t i = 0; i < 8; ++i) {
        out[i] = (packed & 1u) ? color : 0;
        packed >>= 1;
    }
}
"#;

pub fn exercise(mut run: impl FnMut(&str, u8, u8, &[u8; 8]) -> u64) -> u64 {
    let mut cycles = 0;
    for packed in 0..=u8::MAX {
        for color in [0, 1, 0x7f, 0x80, 0xff] {
            let mut row = std::array::from_fn(|i| if packed & (1 << i) == 0 { 0 } else { color });
            cycles += run("low_first", packed, color, &row);
            row.reverse();
            cycles += run("high_first", packed, color, &row);
        }
    }
    cycles
}
