//! Exercise a private bound across a call that publishes its argument.
//! The first test may suppress that call. The last test uses the full sum.
pub const SOURCE: &str = include_str!("../fixtures/limits.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut cycles = 0;
    for key in 0..=u8::MAX {
        let b = u16::from(key % 192);
        for raw in 0..=u8::MAX {
            let a = u16::from(raw % 192);
            let first_limit = if key & 1 != 0 { 120 } else { 70 };
            let sum_limit = if key & 2 != 0 { 171 } else { 77 };
            let result = if a >= first_limit {
                0
            } else if b >= 130 {
                1
            } else if a + b > sum_limit {
                2
            } else {
                3
            };
            let events = [('R', 0, raw), ('W', 1, raw), ('W', 1, key)];
            let count = if result == 0 { 2 } else { 3 };
            cycles += run(key, &[raw, 0xa5], &events[..count], result);
        }
    }
    cycles
}
