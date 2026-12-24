//! Check each access, including the ninth bit at an unaligned link address.
pub const SOURCE: &str = include_str!("../fixtures/scaled_access.c");
pub const LAYOUTS: [(u16, &[&str]); 2] = [
    (0, &["replace", "pair", "scatter"]),
    (253, &["replace", "pair", "scatter", "keep"]),
];

pub const BIASED: &[&str] = &["channels", "wrapping", "keep"];

pub fn insert_row(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let data: [u8; 512] = std::array::from_fn(|i| (i * 73 + i / 256 * 19) as u8);
    let mut clocks = 0;
    for value in 0..=u8::MAX {
        let start = usize::from(value % 32) * 16;
        let mut accesses = Vec::new();
        let mut incoming = value;
        for (offset, &old) in data[start..start + 16].iter().enumerate() {
            let index = (start + offset) as u16;
            accesses.push(('R', index, old));
            accesses.push(('W', index, incoming));
            incoming = old;
        }
        clocks += run(value, &data, &accesses, incoming);
    }
    clocks
}

pub fn guarded(mut run: impl FnMut(&str, u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for sample in 0..=u8::MAX {
        let magnitude = (sample.wrapping_sub(19) as i8).unsigned_abs();
        clocks += run("distance", sample, &[0], &[], magnitude);
        for test in [0, 1, 128, 255] {
            let byte = sample ^ 0x3c;
            let expected = if test == 0 { byte } else { byte ^ 0xa5 };
            clocks += run("toggle", sample, &[test], &[('R', 0, test)], expected);
        }
    }
    clocks
}

pub const OBSERVED_SEARCH: &str = concat!(
    "#define OBSERVED_SEARCH 1\n",
    include_str!("../fixtures/scaled_access.c")
);

/// An ordinary search loads its key on entry and again on rejection of
/// a matching candidate, before the next decrement tests for exhaustion.
/// Mismatches keep the key in A. Volatile searches instead read the item
/// and then the key on every iteration, including the final comparison.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Search {
    Cached,
    Volatile,
}

pub fn observed_searches(mut run: impl FnMut(&str, u8, &[u8], &[(char, u16, u8)], u8) -> u64) {
    match_row(Search::Volatile, |i, data, reads, expected| {
        run("match_row", i, data, reads, expected)
    });
    last_match(Search::Volatile, |i, data, reads, expected| {
        run("last_match", i, data, reads, expected)
    });
}

pub fn match_row(
    search: Search,
    mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64,
) -> u64 {
    let mut clocks = 0;
    for period in [19, 256] {
        let data: [u8; 256] = std::array::from_fn(|i| (i % period) as u8);
        for key in 0..=u8::MAX {
            let target = data[usize::from(key)];
            let mut events = Vec::new();
            let key_read = ('R', u16::from(key), target);
            if search == Search::Cached {
                events.push(key_read);
            }
            let found = (0..64u8).rev().find(|&i| {
                let value = data[usize::from(i)];
                events.push(('R', u16::from(i), value));
                if search == Search::Volatile || i == key {
                    events.push(key_read);
                }
                i != key && value == target
            });
            clocks += run(key, &data, &events, found.unwrap_or(255));
        }
    }
    clocks
}

pub fn cap_rows(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for limit in [0, 1, 63, 127, 128, 192, 254, 255] {
        let data: [u8; 128] = std::array::from_fn(|i| (i * 137 + 3) as u8);
        let mut accesses = Vec::new();
        for (i, &value) in data.iter().enumerate().rev() {
            accesses.push(('R', i as u16, value));
            if value > limit {
                accesses.push(('W', i as u16, limit));
            }
        }
        clocks += run(limit, &data, &accesses, 0);
    }
    clocks
}

pub fn capture(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for input in 0..=u8::MAX {
        let mut data = [0; 9];
        data[0] = input;
        let mut accesses = Vec::new();
        let mut sample = 0x5a;
        for at in (1..=8).rev() {
            accesses.push(('R', 0, input));
            sample ^= input;
            accesses.push(('W', at, sample));
        }
        clocks += run(0x5a, &data, &accesses, sample);
    }
    clocks
}

pub fn last_match(
    search: Search,
    mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64,
) -> u64 {
    let mut clocks = 0;
    for sample in 0..=u8::MAX {
        let key = usize::from(sample & 31);
        let mut data = [0; 96];
        for n in 0..32 {
            data[n] = (n % 13) as u8;
            data[64 + n] = sample >> (n % 8) & 1;
        }
        let mut reads = Vec::new();
        let key_read = ('R', key as u16, data[key]);
        if search == Search::Cached {
            reads.push(key_read);
        }
        let mut result = 0;
        for n in (0..32).rev() {
            reads.push(('R', n as u16, data[n]));
            if search == Search::Volatile {
                reads.push(key_read);
            }
            if data[n] == data[key] {
                reads.push(('R', (64 + n) as u16, data[64 + n]));
                if data[64 + n] != 0 {
                    result = n as u8 + 1;
                    break;
                }
                if search == Search::Cached {
                    reads.push(key_read);
                }
            }
        }
        clocks += run(sample, &data, &reads, result);
    }
    clocks
}

pub fn mix(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for i in 0..=u8::MAX {
        let mut data: [u8; 256] = std::array::from_fn(|n| (n as u8).wrapping_mul(29));
        let [a, b, c, d, e, f] = [0, 1, 2, 4, 8, 16].map(|mask| data[usize::from(i ^ mask)]);
        let value = ((a.wrapping_sub(b) ^ c).wrapping_add(d) | e) & f;
        // Exercise both short-circuit exits and both sides of the page.
        let equal = i % 3 == 0;
        data[usize::from(i ^ 32)] = if equal { value } else { !value };
        let limit = data[usize::from(i ^ 64)];
        let expected = if equal {
            3
        } else if value < limit {
            5
        } else {
            value
        };
        let reads = [0, 1, 2, 4, 8, 16, 32, 64].map(|mask| {
            let index = i ^ mask;
            ('R', u16::from(index), data[usize::from(index)])
        });
        clocks += run(i, &data, &reads[..if equal { 7 } else { 8 }], expected);
    }
    clocks
}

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
