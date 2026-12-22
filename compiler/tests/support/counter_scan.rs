//! Exercise all ten-bit activity masks, including the wrap in a byte offset
//! and the original (unbiased) index passed to a three-register callee.
pub const SOURCE: &str = include_str!("../fixtures/counter_scan.c");

fn matched(key: u8, kind: u8, index: u8) -> u8 {
    if key == index {
        kind
    } else if key & 8 != 0 {
        index.wrapping_add(key).wrapping_add(kind)
    } else if key & 32 != 0 {
        key.wrapping_sub(index) ^ kind
    } else if kind & 1 != 0 {
        index.wrapping_add(kind) ^ key
    } else {
        (index ^ key).wrapping_add(kind)
    }
}

pub fn exercise(mut run: impl FnMut(&str, u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> [u64; 2] {
    let mut clocks = [0; 2];
    for mask in 0..1024u16 {
        let key = (mask as u8).wrapping_mul(37) ^ (mask >> 2) as u8;
        let mut rows = [0x55; 512];
        let mut tag = key;
        let mut first = None;
        let reads: [_; 10] = std::array::from_fn(|i| {
            let offset = 247 + 21 * i;
            let active = mask & (1 << i) != 0;
            rows[offset] = u8::from(active);
            if active {
                tag ^= 249u8.wrapping_add(i as u8);
                first.get_or_insert(i);
            }
            ('R', offset as u16, rows[offset])
        });
        clocks[0] += run("scan", key, &rows, &reads, tag);
        let (count, result) = match key {
            0..=2 => (0, matched(key, 3, 255)),
            5 => (0, matched(key, 9, 2)),
            6 => (0, matched(key, 12, 1)),
            _ => first.map_or((10, 0), |i| (i + 1, matched(key, 2, i as u8))),
        };
        clocks[1] += run("first", key, &rows, &reads[..count], result);
    }
    clocks
}
