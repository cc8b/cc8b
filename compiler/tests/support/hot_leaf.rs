//! Exercise both paths at two calls in the same caller. Each argument
//! contains a volatile read, and the first result lives across the second.
pub const SOURCE: &str = include_str!("../fixtures/hot_leaf.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut cycles = 0;
    for key in 0..=u8::MAX {
        for sample in [0u8, 0x80, 0x35, 0xff] {
            let other = key.rotate_left(3);
            let data = [sample, other, 0x80];
            let first = sample ^ key;
            let a = first.min(255 - first);
            let b = other.min(255 - other);
            let events = [('R', 0, sample), ('R', 1, other), ('W', 2, a)];
            cycles += run(key, &data, &events, b.wrapping_sub(a));
        }
    }
    cycles
}
