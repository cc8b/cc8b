//! The indexed store may overwrite its own index, but cannot touch the
//! snapshot in the caller. Exercise every index and snapshot independently.
pub const SOURCE: &str = include_str!("../fixtures/bounded_call.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    let mut table = [0; 33];
    for value in 0..=u8::MAX {
        table[0] = value;
        let index = u16::from(value & 31);
        let result = if index == 0 { 17 } else { value };
        for x in 0..=u8::MAX {
            let events = [
                ('R', 0, value),
                ('W', index, 17),
                ('W', 32, x ^ 0x42),
                ('R', 0, result),
            ];
            clocks += run(x, &table, &events, result);
        }
    }
    clocks
}
