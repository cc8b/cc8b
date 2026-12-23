//! Exercise both the carry input to a shift and propagation between bytes.
pub const SOURCE: &str = include_str!("../fixtures/bit_updates.c");

pub const ROOTS: [&str; 4] = ["compare_bits", "below_bits", "shift_left", "shift_right"];

pub fn compare_bits(mut run: impl FnMut(&str, u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut cycles = 0;
    for threshold in [0u8, 1, 0x7f, 0x80, 0xff] {
        for pattern in 0..=u8::MAX {
            let samples: [u8; 8] = std::array::from_fn(|i| {
                if pattern & (0x80 >> i) != 0 {
                    threshold
                } else {
                    threshold.wrapping_sub(1)
                }
            });
            let expected = if threshold == 0 { 255 } else { pattern };
            let reads: [_; 8] = std::array::from_fn(|i| ('R', i as u16, samples[i]));
            cycles += run("compare_bits", threshold, &samples, &reads, expected);
            cycles += run("below_bits", threshold, &samples, &reads, !expected);
        }
    }
    cycles
}

pub const VARIABLES: [&str; 4] = ["lane", "pair", "block", "sign"];

pub fn seed(memory: &mut [u8], addresses: [usize; 4], x: u32) {
    for (at, width) in addresses.into_iter().zip([1, 2, 4, 1]) {
        memory[at..at + width].copy_from_slice(&x.to_le_bytes()[..width]);
    }
}

pub fn result(memory: &[u8], [a, b, c, d]: [usize; 4]) -> (u8, u16, u32, i8) {
    (
        memory[a],
        u16::from_le_bytes(memory[b..b + 2].try_into().unwrap()),
        u32::from_le_bytes(memory[c..c + 4].try_into().unwrap()),
        memory[d] as i8,
    )
}

pub fn shifts(mut run: impl FnMut(&str, u32) -> (u8, u16, u32, i8)) {
    for lo in 0..=u16::MAX {
        let x = u32::from(lo) | (u32::from(lo.reverse_bits()) << 16);
        let (byte, short, signed) = (x as u8, x as u16, x as i8);
        assert_eq!(
            run("shift_left", x),
            (byte << 1, short << 1, x << 1, signed)
        );
        assert_eq!(
            run("shift_right", x),
            (byte >> 1, short >> 1, x >> 1, signed >> 1)
        );
    }
}
