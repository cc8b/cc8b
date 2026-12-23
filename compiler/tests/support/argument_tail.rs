//! A nested private call with a word in memory and two byte arguments.
pub const SOURCE: &str = include_str!("../fixtures/argument_tail.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    let mut events = Vec::with_capacity(10);
    for a in 0..=u8::MAX {
        for b in 0..=u8::MAX {
            let tag = a.rotate_left(3) ^ b;
            events.clear();
            events.extend([('R', 0, a), ('R', 1, b)]);
            let mut mix = |seed: u16, left: u8, right: u8| {
                events.extend([('W', 2, left), ('W', 3, right)]);
                let [lo, hi] = seed.to_le_bytes();
                lo.wrapping_add(left) ^ hi ^ right
            };
            let first = mix(0x01ff, tag, a);
            let second = mix(0x72ab, b, first);
            let inner = mix(0x89cd, a, b);
            let result = mix(0x3400 | u16::from(tag), second, inner);
            clocks += run(tag, &[a, b, 0, 0], &events, result);
        }
    }
    clocks
}
