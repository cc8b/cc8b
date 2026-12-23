//! Exercise nested byte calls with early returns and separate parameter snapshots.
pub const SOURCE: &str = r#"
#include <stdint.h>
uint8_t samples[256];

static uint8_t adjust(uint8_t x, uint8_t key) {
    if (x < 16u) return key;
    x ^= key;
    if (x & 1u) return (uint8_t)(x + 1u);
    return x;
}

static uint8_t read_byte(uint8_t index) {
    uint8_t value = samples[index];
    if (!value) return 0;
    return adjust(value, index);
}

uint8_t process(uint8_t index) {
    uint8_t result = read_byte(index);
    samples[index] = result;
    return (uint8_t)(result + index);
}
"#;

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let data: [u8; 256] = std::array::from_fn(|n| (n as u8).wrapping_mul(37).rotate_left(1));
    let mut clocks = 0;
    for index in 0..=u8::MAX {
        let value = data[usize::from(index)];
        let result = match value {
            0 => 0,
            1..=15 => index,
            _ => {
                let adjusted = value ^ index;
                adjusted.wrapping_add(adjusted & 1)
            }
        };
        let accesses = [('R', index.into(), value), ('W', index.into(), result)];
        clocks += run(index, &data, &accesses, result.wrapping_add(index));
    }
    clocks
}
