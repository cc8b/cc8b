//! One independent oracle for the flat NMOS and native W65C816 images.
pub const SOURCE: &str = include_str!("../fixtures/record_scan.c");
pub const BYTES: usize = 23 * 16;

/// Exercise every pattern of skipped records, plus an exit at each
/// position. The upper result byte exposes the final, unscaled index.
/// Check offsets separately from values so repeated bytes cannot hide a
/// duplicate read or a wrong field. Return total clocks on complete scans.
pub fn exercise(mut run: impl FnMut(&[u8], u8, u8, u16, &[usize]) -> u64) -> u64 {
    let mut rows = [0; BYTES];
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
        for (i, row) in rows.chunks_exact_mut(23).enumerate() {
            row[0] = if mask & (1 << i) != 0 { 1 } else { 2 };
            row[22] = i as u8;
            if end != 16 {
                continue;
            }
            reads.push(23 * i);
            if row[0] == 1 {
                reads.push(23 * i + 22);
                if row[22] == stop {
                    end = i as u8;
                } else {
                    reads.push(23 * i + 16);
                    value ^= row[16];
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
