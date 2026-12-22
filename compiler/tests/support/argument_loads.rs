//! Direct capture of byte fields into a nested callee's memory arguments.
pub const SOURCE: &str = include_str!("../fixtures/argument_loads.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for tag in 0..=u8::MAX {
        let rows: [u8; 512] =
            std::array::from_fn(|i| (i as u8).wrapping_mul(57).wrapping_add((i >> 8) as u8) ^ tag);
        let base = match tag & 6 {
            2 | 6 => 249u16,
            4 => 253,
            _ => 500,
        };
        let reads = [1, 2, 5, 6].map(|n| {
            let offset = base + n;
            ('R', offset, rows[usize::from(offset)])
        });
        let [x, y, u, v] = reads.map(|(_, _, value)| i16::from(value));
        let result = if tag & 1 == 0 {
            x + y + u + v
        } else {
            x - y + u - v
        };
        clocks += run(tag, &rows, &reads, result as u8);
    }
    clocks
}
