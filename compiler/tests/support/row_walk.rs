//! A word-scaled cursor with two inner-loop exits and a partial final page.
pub const SOURCE: &str = include_str!("../fixtures/row_walk.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut cycles = 0;
    for stop in (0..=17u8).chain([255]) {
        let data: [u8; 17 * 16] = std::array::from_fn(|i| {
            if (i + usize::from(stop)) % 5 == 0 {
                0
            } else {
                (i as u8).wrapping_mul(73).wrapping_add(stop)
            }
        });
        let rows = stop.min(17);
        let mut trace = Vec::new();
        for (i, &value) in data[..usize::from(rows) * 16].iter().enumerate() {
            trace.push(('R', i as u16, value));
            if value != 0 {
                trace.push(('W', i as u16, value ^ (i / 16) as u8));
            }
        }
        cycles += run(stop, &data, &trace, rows);
    }
    cycles
}
