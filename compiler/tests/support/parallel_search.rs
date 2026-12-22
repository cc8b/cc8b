//! Duplicate keys, short-circuit reads and exhaustive search arguments.
pub const SOURCE: &str = include_str!("../fixtures/parallel_search.c");

pub fn data() -> [u8; 63] {
    let mut rows = [0; 63];
    for i in 0..21 {
        rows[i] = i as u8 % 13;
        rows[21 + i] = i as u8 * 7;
        rows[42 + i] = 255 - i as u8 * 7;
    }
    rows
}

pub fn exercise(mut run: impl FnMut(u8, u8, u8, &[usize]) -> u64) -> (u64, u64) {
    let rows = data();
    let mut reads = Vec::with_capacity(63);
    let mut clocks = 0;
    let mut peak = 0;
    for key in 0..=255u8 {
        for value in 0..=255u8 {
            reads.clear();
            let hit = (0..21).find(|&i| {
                reads.push(i);
                if rows[i] != key {
                    return false;
                }
                reads.push(21 + i);
                if rows[21 + i] == value {
                    return true;
                }
                reads.push(42 + i);
                rows[42 + i] == value
            });
            let cycles = run(key, value, hit.unwrap_or(21) as u8, &reads);
            clocks += cycles;
            peak = peak.max(cycles);
        }
    }
    (clocks, peak)
}
