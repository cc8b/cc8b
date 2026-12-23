//! Both bytes of every result are observable, including the difference
//! between zero and sign extension. The initial read must occur only once.
pub const SOURCE: &str = include_str!("../fixtures/masks.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for x in 0..=u8::MAX {
        let y = x.wrapping_mul(47).wrapping_add(3);
        let events = [
            ('R', 0, y),
            ('W', 0, (x << 2) | ((u16::from(y) + 4) >> 3) as u8),
            ('W', 1, x >> 6),
            ('W', 2, (x << 3) ^ y),
            ('W', 3, x >> 5),
            ('W', 4, (x << 1) & y),
            ('W', 5, 0),
            ('W', 6, y),
            ('W', 7, if y >= 128 { !x } else { x }),
        ];
        clocks += run(x, &[y; 8], &events, y);
    }
    clocks
}
