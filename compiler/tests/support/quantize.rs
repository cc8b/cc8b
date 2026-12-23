//! Exercise conditional stores at every threshold, including all true and
//! all false. Verify every source read and destination write in order.
pub const SOURCE: &str = include_str!("../fixtures/quantize.c");
pub const SIZE: usize = 289;

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    let mut data = [0xa5; SIZE];
    for (i, sample) in data[..64].iter_mut().enumerate() {
        *sample = (i * 41) as u8;
    }
    for pivot in 0..=u8::MAX {
        let mut events = Vec::with_capacity(129);
        for i in (0..64u16).rev() {
            let value = data[usize::from(i)];
            events.push(('R', i, value));
            events.push(('W', 224 + i, if value < pivot { 3 } else { 7 }));
        }
        events.push(('R', 288, data[288]));
        clocks += run(pivot, &data, &events, data[288]);
    }
    clocks
}
