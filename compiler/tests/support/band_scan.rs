//! Exercise a short-circuit predicate shared by a search and a full scan.
//! All masks of twelve records are used. Track every required field read.
pub const SOURCE: &str = include_str!("../fixtures/band_scan.c");

pub struct Case<'a> {
    pub entry: &'static str,
    pub sample: u8,
    pub level: u8,
    pub tolerance: u8,
    pub bands: &'a [u8; 60],
    pub reads: &'a [(char, u16, u8)],
    pub result: u8,
}

pub fn exercise(mut run: impl FnMut(Case<'_>) -> u64) -> [u64; 2] {
    let mut cycles = [0u64; 2];
    for mask in 0..4096u16 {
        let value = mask as u8;
        let level = value.rotate_left(3);
        let tolerance = value.rotate_right(1);
        let mut bands = [0u8; 60];
        for (i, row) in bands.chunks_exact_mut(5).enumerate() {
            row.copy_from_slice(&[
                if mask & (1 << i) != 0 { 0x84 } else { 0x80 },
                (i as u8).wrapping_mul(29),
                (i as u8).wrapping_mul(51),
                (i as u8).wrapping_mul(47),
                17 + 19 * i as u8,
            ]);
        }
        for (mode, name) in ["find", "count"].into_iter().enumerate() {
            let mut reads = Vec::new();
            let mut expected = 0;
            for (i, row) in bands.chunks_exact(5).enumerate() {
                let mut read = |field: usize| {
                    reads.push(('R', (5 * i + field) as u16, row[field]));
                    row[field]
                };
                if read(0) & 4 == 0
                    || level.abs_diff(read(3)) >= read(4)
                    || value.abs_diff(read(1)) >= tolerance.wrapping_add(read(2))
                {
                    continue;
                }
                if name == "find" {
                    expected = i as u8 + 17;
                    break;
                }
                expected += 1;
            }
            cycles[mode] += run(Case {
                entry: name,
                sample: value,
                level,
                tolerance,
                bands: &bands,
                reads: &reads,
                result: expected,
            });
        }
    }
    cycles
}
