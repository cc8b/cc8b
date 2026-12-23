//! Check each access, including the ninth bit at an unaligned link address.
pub const SOURCE: &str = include_str!("../fixtures/scaled_access.c");
pub const LAYOUTS: [(u16, &[&str]); 2] = [
    (0, &["replace", "pair", "scatter"]),
    (253, &["replace", "pair", "scatter", "keep"]),
];

pub const BIASED: &[&str] = &["channels", "wrapping", "keep"];

pub fn biased(mut run: impl FnMut(&str, u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for sample in 0..=u8::MAX {
        let rows: [u8; 512] = std::array::from_fn(|n| (n as u8).wrapping_mul(17) ^ (n >> 8) as u8);
        let i = u16::from(sample & 63);
        let old = rows[usize::from(i + 128)];
        let accesses = [
            ('R', i + 128, old),
            ('W', i + 64, sample),
            ('W', i + 192, old),
            ('W', i, sample),
        ];
        clocks += run("channels", sample, &rows, &accesses, old);
        let at = sample.wrapping_add(64);
        let expected = rows[usize::from(at)];
        run(
            "wrapping",
            sample,
            &rows,
            &[('R', at.into(), expected)],
            expected,
        );
    }
    clocks
}

pub fn gaps(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for i in 0..=u8::MAX {
        let rows: [u8; 512] = std::array::from_fn(|n| (n as u8).wrapping_add((n >> 8) as u8) ^ !i);
        let at = u16::from(i & 127) * 4;
        let old = rows[usize::from(at)];
        let accesses = [
            ('R', at, old),
            ('W', at + 3, i),
            ('W', at + 1, old),
            ('W', at + 2, i),
        ];
        clocks += run(i, &rows, &accesses, old);
    }
    clocks
}

pub fn exercise(mut run: impl FnMut(&str, u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for i in 0..=u8::MAX {
        let rows: [u8; 512] =
            std::array::from_fn(|n| (n as u8).wrapping_mul(29).wrapping_add((n >> 8) as u8) ^ i);
        let at = u16::from(i & 127) * 4;
        let old = rows[usize::from(at)];
        let accesses = [
            ('R', at, old),
            ('W', at, i),
            ('W', at + 1, old),
            ('W', at + 2, i),
            ('W', at + 3, old),
        ];
        clocks += run("replace", i, &rows, &accesses, old);

        let at = u16::from(i & 63) * 6;
        let old = rows[usize::from(at) + 4];
        let accesses = [('R', at + 4, old), ('W', at + 3, i)];
        clocks += run("pair", i, &rows, &accesses, old);

        let at = u16::from(i & 31) * 7;
        let old = rows[usize::from(at) + 2];
        let accesses = [('R', at + 2, old), ('W', at + 5, old), ('W', at, i)];
        clocks += run("scatter", i, &rows, &accesses, old);
    }
    clocks
}
