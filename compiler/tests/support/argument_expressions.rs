//! A relocated pointer and three scalar arguments computed before one call.
//! Sweep the byte domain so both the pointer and the word subtraction carry.
pub const SOURCE: &str = include_str!("../fixtures/argument_expressions.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let rows: [u8; 512] = std::array::from_fn(|i| (i as u8).wrapping_mul(41) ^ (i >> 8) as u8);
    let mut clocks = 0;
    for tag in 0..=u8::MAX {
        let base = 251 + u16::from(tag);
        let reads = [base, base + 4].map(|at| ('R', at, rows[usize::from(at)]));
        let [a, b] = reads.map(|(_, _, byte)| i32::from(byte));
        let x = i32::from(tag ^ 0x73);
        let word = 0x203 - i32::from(tag);
        let answer = if x & 1 != 0 {
            (a + b) ^ (word >> 8) ^ (i32::from(tag) + 19)
        } else {
            a - b + word - x
        };
        clocks += run(tag, &rows, &reads, answer as u8);
    }
    clocks
}
