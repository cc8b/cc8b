//! Track every access to five neighboring planes. The sign test and
//! increment cover both outcomes, including a wrap from 255 to zero.
pub const SOURCE: &str = include_str!("../fixtures/planes.c");
const WIDTH: u16 = 64;

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    let mut data = [0xa5; 5 * WIDTH as usize];
    let mut events = Vec::with_capacity(5 * usize::from(WIDTH) + 1);
    for amount in 0..=u8::MAX {
        events.clear();
        let mut result = 0;
        for i in (0..WIDTH).rev() {
            let sample = amount.wrapping_add((i as u8).wrapping_mul(37));
            let value = amount.wrapping_sub(i as u8);
            let flags = sample.rotate_left(3);
            data[usize::from(i)] = sample;
            data[usize::from(WIDTH + i)] = value;
            data[usize::from(2 * WIDTH + i)] = flags;
            let adjusted = value.wrapping_add(flags >> 7) ^ amount;
            if i == WIDTH - 1 {
                result = adjusted;
            }
            events.extend([
                ('R', i, sample),
                ('W', 3 * WIDTH + i, sample),
                ('R', WIDTH + i, value),
                ('R', 2 * WIDTH + i, flags),
                ('W', 4 * WIDTH + i, adjusted),
            ]);
        }
        events.push(('R', 5 * WIDTH - 1, result));
        clocks += run(amount, &data, &events, result);
    }
    clocks
}
