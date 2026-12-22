//! All byte inputs for a pair of updates on seven-byte records.
pub const SOURCE: &str = include_str!("../fixtures/record_fields.c");
pub const BYTES: usize = 32 * 7;

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[u8], &[usize]) -> u64) -> u64 {
    let mut clocks = 0;
    for i in 0..=u8::MAX {
        let rows: [u8; BYTES] = std::array::from_fn(|j| (j as u8).wrapping_mul(41).wrapping_add(i));
        let start = usize::from(i & 31) * 7;
        let mut expected = rows;
        for at in [start, start + 3] {
            expected[at] = rows[at + 1].wrapping_add(rows[at + 2]);
        }
        let offsets = [1, 2, 0, 4, 5, 3].map(|n| start + n);
        clocks += run(i, &rows, &expected, &offsets);
    }
    clocks
}
