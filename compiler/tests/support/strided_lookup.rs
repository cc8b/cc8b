//! Check every matching row, including the last, and every absent key.
pub const SOURCE: &str = include_str!("../fixtures/strided_lookup.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut records = [0xa5; 255];
    for (i, row) in records.chunks_exact_mut(5).enumerate() {
        row[1] = (i * 37) as u8;
        row[4] = (i * 11 + 7) as u8;
    }
    let mut clocks = 0;
    for key in 0..=u8::MAX {
        let mut accesses = Vec::new();
        let mut result = 255;
        for (i, row) in records.chunks_exact(5).enumerate() {
            let base = (5 * i) as u16;
            accesses.push(('R', base + 1, row[1]));
            if row[1] == key {
                accesses.push(('W', base + 3, key));
                accesses.push(('R', base + 4, row[4]));
                result = row[4];
                break;
            }
        }
        clocks += run(key, &records, &accesses, result);
    }
    clocks
}
