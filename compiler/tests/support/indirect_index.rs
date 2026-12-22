//! Compare the bus-visible data accesses of two partially overlapping walks,
//! then two word updates with byte indices as high as 254 and 255.
pub const SOURCE: &str = include_str!("../fixtures/indirect_index.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let data: [u8; 520] = std::array::from_fn(|i| (i as u8).wrapping_mul(79).wrapping_add(7));
    let mut trace = Vec::new();
    let mut clocks = 0;
    for shade in 0..=u8::MAX {
        let mut bytes = data;
        trace.clear();
        for (start, delta) in [(149, shade), (249, shade ^ 0x5a)] {
            for offset in (start..start + 240).step_by(5) {
                let value = &mut bytes[usize::from(offset)];
                trace.push(('R', offset, *value));
                *value = value.wrapping_add(delta);
                trace.push(('W', offset, *value));
            }
        }
        for (base, index) in [(119, shade), (11, shade ^ 0x31)] {
            let offset = 2 * (base + u16::from(index & 127));
            let i = usize::from(offset);
            let word = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
            trace.push(('R', offset, bytes[i]));
            trace.push(('R', offset + 1, bytes[i + 1]));
            bytes[i..i + 2].copy_from_slice(&word.wrapping_add(0x8101).to_le_bytes());
            trace.push(('W', offset, bytes[i]));
            trace.push(('W', offset + 1, bytes[i + 1]));
        }
        trace.push(('R', 254, bytes[254]));
        clocks += run(shade, &data, &trace, bytes[254]);
    }
    clocks
}
