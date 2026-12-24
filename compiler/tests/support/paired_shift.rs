//! Shift two separately stored bytes and consume the outgoing bit.
pub const SOURCE: &str = r#"
#include <stdint.h>
uint16_t push_left(uint8_t high, uint8_t low) {
    uint8_t bit = high >> 7;
    high = (high << 1) | (low >> 7);
    low <<= 1;
    if (bit) high ^= 0x35u;
    return ((uint16_t)high << 8) | low;
}
uint16_t push_right(uint8_t high, uint8_t low) {
    uint8_t bit = low & 1u;
    low = (high << 7) | (low >> 1);
    high >>= 1;
    if (bit) low ^= 0x33u;
    return ((uint16_t)high << 8) | low;
}
"#;

pub fn exercise(mut run: impl FnMut(&str, u8, u8) -> u32) {
    for word in 0..=u16::MAX {
        let [hi, lo] = word.to_be_bytes();
        let left = (word << 1) ^ if word & 0x8000 != 0 { 0x3500 } else { 0 };
        let right = (word >> 1) ^ if word & 1 != 0 { 0x33 } else { 0 };
        assert_eq!(run("push_left", hi, lo), u32::from(left), "left {word:#x}");
        assert_eq!(
            run("push_right", hi, lo),
            u32::from(right),
            "right {word:#x}"
        );
    }
}
