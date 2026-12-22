//! One independent oracle for the flat NMOS and native W65C816 images.
const SOURCE: &str = include_str!("../fixtures/record_scan.c");

/// The first walk needs a word product. The second has a byte product
/// with an explicit widening cast and a power-of-two record size.
pub fn cases() -> impl Iterator<Item = (usize, String)> {
    [23, 16]
        .into_iter()
        .map(|stride| (stride, format!("#define ROW_BYTES {stride}\n{SOURCE}")))
}

/// Exercise every pattern of skipped records, plus an exit at each
/// position. The upper result byte exposes the final, unscaled index.
/// Check offsets separately from values so repeated bytes cannot hide a
/// duplicate read or a wrong field. Return total clocks on complete scans.
pub fn exercise(stride: usize, mut run: impl FnMut(&[u8], u8, u8, u16, &[usize]) -> u64) -> u64 {
    let mut rows = vec![0; stride * 16];
    for (offset, byte) in rows.iter_mut().enumerate() {
        *byte = (offset as u8).wrapping_mul(137);
    }
    let mut reads = Vec::with_capacity(48);
    let mut clocks = 0;
    for (mask, stop) in (0..=u16::MAX)
        .map(|mask| (mask, 255u8))
        .chain((0..16).map(|i| (u16::MAX, i)))
    {
        let seed = (mask ^ (mask >> 8)) as u8;
        let mut value = seed;
        let mut end = 16;
        reads.clear();
        for (i, row) in rows.chunks_exact_mut(stride).enumerate() {
            row[0] = if mask & (1 << i) != 0 { 1 } else { 2 };
            row[stride - 1] = i as u8;
            if end != 16 {
                continue;
            }
            reads.push(stride * i);
            if row[0] == 1 {
                reads.push(stride * i + stride - 1);
                if row[stride - 1] == stop {
                    end = i as u8;
                } else {
                    reads.push(stride * i + stride - 7);
                    value ^= row[stride - 7];
                }
            }
        }
        let cycles = run(&rows, stop, seed, u16::from_le_bytes([value, end]), &reads);
        if stop == 255 {
            clocks += cycles;
        }
    }
    clocks
}
