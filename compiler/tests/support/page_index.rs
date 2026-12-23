//! The two displacements have different low bytes. A stride of three
//! visits every Y value, including 255, for both reads and writes.
pub const SOURCE: &str = include_str!("../fixtures/page_index.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut bytes = [0; 1024];
    for (index, value) in bytes.iter_mut().enumerate() {
        *value = (index * 43 + index / 256) as u8;
    }
    let mut clocks = 0;
    for key in 0..=u8::MAX {
        let n = u16::from(key) * 3;
        let data = bytes[usize::from(n + 253)];
        let events = [('R', n + 253, data), ('W', n + 11, data ^ key)];
        clocks += run(key, &bytes, &events, data);
    }
    clocks
}

/// Keep the original byte alive past the final overlapping store.
pub fn arithmetic(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut data = [0; 1024];
    let mut clocks = 0;
    for key in 0..=u8::MAX {
        let n = u16::from(key) * 3 + 251;
        let x = key.wrapping_mul(53).wrapping_add(17);
        data[usize::from(n)] = x;
        let events = [
            ('R', n, x),
            ('W', n + 1, x.wrapping_add(key)),
            ('W', n + 2, x.wrapping_sub(key)),
            ('W', n + 3, x & key),
            ('W', n + 4, x | key),
            ('W', n + 5, x ^ key),
            ('W', n + 6, !x),
            ('W', n, x.wrapping_neg()),
        ];
        clocks += run(key, &data, &events, x);
    }
    clocks
}
