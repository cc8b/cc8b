//! A forward copy may propagate a value written earlier in the loop.
//! Include both overlap directions and page-crossing reads.
pub const SOURCE: &str = include_str!("../fixtures/parameter_copy.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)]) -> u64) -> u64 {
    let data: [u8; 512] = std::array::from_fn(|i| (i as u8).wrapping_mul(89).wrapping_add(3));
    let mut trace = Vec::with_capacity(96);
    let mut clocks = 0;
    for start in 0..=u8::MAX {
        let mut image = data;
        trace.clear();
        for i in 0..48 {
            let src = u16::from(start) + i;
            let dst = 193 + i;
            let value = image[usize::from(src)];
            image[usize::from(dst)] = value;
            trace.push(('R', src, value));
            trace.push(('W', dst, value));
        }
        clocks += run(start, &data, &trace);
    }
    clocks
}
