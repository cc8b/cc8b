//! Observe every user read and write through a loop, a nested call, and
//! two callers of the same private reader. The record starts span 0..=255.
pub const SOURCE: &str = include_str!("../fixtures/record_arguments.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for mask in 0..=u8::MAX {
        let mut samples: [u8; 251 + 16 * 17] =
            std::array::from_fn(|i| (i as u8).wrapping_mul(79) ^ (i >> 8) as u8);
        let mut events = Vec::new();
        let mut result = 0;
        for i in 0..16 {
            let base = 251 + 17 * i;
            let valid = mask.rotate_right((i % 8) as u32) & 1;
            samples[base] = valid;
            let at = base as u16;
            events.push(('R', at, valid));
            if valid == 0 {
                continue;
            }
            let mut left = samples[base + 1];
            let mut right = samples[base + 16];
            if i % 2 == 1 {
                events.push(('R', at + 1, left));
                events.push(('R', at + 16, right));
                (left, right) = (right.wrapping_add(mask), left.wrapping_sub(mask));
                events.push(('W', at + 1, left));
                events.push(('W', at + 16, right));
            }
            events.push(('R', at + 1, left));
            result ^= if left & mask != 0 {
                events.push(('R', at + 16, right));
                right
            } else {
                left ^ mask
            };
        }
        clocks += run(mask, &samples, &events, result);
    }
    clocks
}
