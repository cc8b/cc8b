//! Test the branch and the saved result separately. Include nondecimal
//! nibbles, a carry clobber, signed order and a partial-width result.
pub const SOURCE: &str = r#"
#include <cc8b.h>
uint8_t result[2];

uint8_t byte_wrap(uint8_t x, uint8_t y) {
    uint8_t sum = (uint8_t)(x + y);
    result[0] = sum;
    if (sum < x) return 55;
    return 42;
}

uint8_t word_borrow(uint16_t x, uint16_t y) {
    uint16_t diff = (uint16_t)(x - y);
    result[0] = (uint8_t)diff;
    result[1] = (uint8_t)(diff >> 8);
    if (x >= diff) return 42;
    return 55;
}

uint8_t decimal(uint8_t x, uint8_t y) {
    if (y > 0x99u) return 9;
    uint8_t sum = eb_bcd_add8(x,y);
    result[0] = sum;
    if (sum < x) return 55;
    return 42;
}

uint8_t unchecked(uint8_t x, uint8_t y) {
    uint8_t sum = eb_bcd_add8(x,y);
    result[0] = sum;
    if (sum < x) return 55;
    return 42;
}

uint8_t word_decimal(uint16_t x, uint16_t y) {
    if (y > 0x9999u) return 9;
    uint16_t sum = eb_bcd_add16(x,y);
    result[0] = (uint8_t)sum;
    result[1] = (uint8_t)(sum >> 8);
    if (sum < x) return 55;
    return 42;
}

uint8_t intervening_shift(uint8_t x, uint8_t y) {
    uint8_t total = (uint8_t)(x + y);
    result[0] = (uint8_t)(x << 1);
    if (total < x) return 55;
    return 42;
}

uint8_t signed_test(uint8_t x, uint8_t y) {
    uint8_t total = (uint8_t)(x + y);
    result[0] = total;
    if ((int8_t)total < (int8_t)x) return 55;
    return 42;
}

uint8_t partial_word(uint32_t x, uint32_t y) {
    uint32_t total = eb_bcd_add24(x, y & 15u);
    result[0] = (uint8_t)total;
    if (total < x) return 55;
    return 42;
}
"#;

pub const ENTRIES: [&str; 8] = [
    "byte_wrap",
    "word_borrow",
    "decimal",
    "unchecked",
    "word_decimal",
    "intervening_shift",
    "signed_test",
    "partial_word",
];

pub const SENTINEL: [u8; 2] = [0xa5, 0x5a];

fn adjusted(mut a: u32, mut b: u32, width: usize) -> u32 {
    let mut result = 0;
    let mut carry = 0;
    for i in 0..width {
        let raw = (a & 255) + (b & 255) + carry;
        let low = (a & 15) + (b & 15) + carry;
        carry = u32::from(raw > 0x99);
        let digit = raw + 6 * u32::from(low > 9) + 0x60 * carry;
        result |= (digit & 255) << (8 * i);
        a >>= 8;
        b >>= 8;
    }
    result
}

pub fn exercise(mut run: impl FnMut(&str, usize, u32, u32) -> (u32, u32, u64)) -> u64 {
    let mut clocks = 0;
    let mut check = |name: &str, width, x, y, saved, condition: bool| {
        let (value, observed, cycles) = run(name, width, x, y);
        let mask = if width == 2 { 65535 } else { 255 };
        assert_eq!(
            (value, observed & mask),
            (if condition { 55 } else { 42 }, saved),
            "{name}({x:#x}, {y:#x})"
        );
        clocks += cycles;
    };
    for x in 0..=255 {
        for y in 0..=255 {
            let sum = (x + y) & 255;
            check("byte_wrap", 1, x, y, sum, sum < x);
            check("intervening_shift", 1, x, y, (x << 1) & 255, sum < x);
            check("signed_test", 1, x, y, sum, (sum as i8) < x as i8);
            let decimal = adjusted(x, y, 1);
            if y <= 0x99 {
                check("decimal", 1, x, y, decimal, decimal < x);
            }
            check("unchecked", 1, x, y, decimal, decimal < x);
        }
    }
    // Exercise both outcomes with a carry entering the high byte, even
    // when the low byte of the other addend is greater than $99.
    for x in [0u32, 1, 0x99, 0xff, 0x100, 0x9999, 0xfffe, 0xffff] {
        for y in 0..=255 {
            for y in [y, 0x9800 | y, 0x9900 | y, 0xff00 | y] {
                let diff = x.wrapping_sub(y) & 65535;
                check("word_borrow", 2, x, y, diff, diff > x);
                if y <= 0x9999 {
                    let sum = adjusted(x, y, 2);
                    check("word_decimal", 2, x, y, sum, sum < x);
                }
            }
        }
    }
    for x in [0, 0x99_9999, 0x100_0000, 0xff00_0000] {
        for y in 0..=15 {
            let sum = adjusted(x, y, 3);
            check("partial_word", 4, x, y, sum & 255, sum < x);
        }
    }
    // The bound used in the fast arm is not a precondition on the caller.
    for (name, width, y) in [("decimal", 1, 0x9a), ("word_decimal", 2, 0x999a)] {
        let (value, saved, cycles) = run(name, width, 0, y);
        assert_eq!((value, saved), (9, u16::from_le_bytes(SENTINEL).into()));
        clocks += cycles;
    }
    clocks
}
