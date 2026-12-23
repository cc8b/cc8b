//! Check every rounding bit, explicit byte wrap, an unequal bias, signed
//! input, a shared word result, and a single ordered volatile input read.
pub const SOURCE: &str = include_str!("../fixtures/rounding.c");
pub const SIZE: usize = 14;

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for x in 0..=u8::MAX {
        let mut events = Vec::with_capacity(SIZE + 1);
        let value = u16::from(x);
        for bit in 0..8 {
            let divisor = 2 << bit;
            let rounded = value / divisor + u16::from(value % divisor >= divisor / 2);
            events.push(('W', bit, rounded as u8));
        }
        events.extend([
            ('W', 8, x.wrapping_add(4) >> 3),
            ('W', 9, ((value + 5) >> 3) as u8),
            ('W', 10, events[2].2),
            ('W', 11, ((i16::from(x as i8) + 4) >> 3) as u8),
            ('W', 12, events[4].2),
            ('W', 13, u8::from(x >= 240)),
        ]);
        let index = x & 7;
        let read = events[usize::from(index)].2;
        events.push(('R', u16::from(index), read));
        clocks += run(x, &[0xa5; SIZE], &events, (read + 4) >> 3);
    }
    clocks
}
