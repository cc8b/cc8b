//! Sweep every byte and every offset, including records across a page.
//! The source arguments are in a different order from the two guards.
pub const SOURCE: &str = include_str!("../fixtures/field_args.c");

/// Each exit must beat the corresponding eager call. A cheaper rejection
/// must not hide a slower success path in an aggregate cycle count.
pub fn check_cost(clocks: [u64; 3], eager: [u64; 3]) {
    for (actual, before) in clocks.into_iter().zip(eager) {
        assert!(actual < before, "{clocks:?} vs eager {eager:?}");
    }
}

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> [u64; 3] {
    let mut data = [0xe7; 512];
    let mut cycles = [0; 3];
    for offset in 0..=u8::MAX {
        for sample in [offset, offset.rotate_left(4), 0, 255, 127, 128] {
            let low = offset.wrapping_mul(7);
            let high = low.saturating_add(51);
            let tag = !sample ^ low;
            let reads = [(3, sample), (5, low), (8, high), (1, tag)].map(|(field, byte)| {
                let address = u16::from(offset) + field;
                data[usize::from(address)] = byte;
                ('R', address, byte)
            });
            let (arm, expected) = if sample < low {
                (0, 0)
            } else if sample > high {
                (1, 0)
            } else {
                (2, tag.wrapping_add(sample - low))
            };
            cycles[arm] += run(offset, &data, &reads[..2 + arm], expected);
        }
    }
    cycles
}
