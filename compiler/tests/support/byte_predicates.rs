//! Compare materialized predicates with their branch and full-width meanings.
pub const SOURCE: &str = include_str!("../fixtures/byte_predicates.c");

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut cycles = 0;
    for raw in 0..=u8::MAX {
        for peer in [0, raw, !raw, raw.rotate_left(1), raw.wrapping_add(1)] {
            let mut data = [0xa5; 12];
            data[0] = peer;
            let lane = raw & 3;
            let flags = [
                lane >= 2,
                lane <= 1,
                peer & 7 > 3,
                raw & 15 < 8,
                peer == raw,
                peer == 0,
                raw as i8 >= 2,
                lane == 2,
                lane == 2,
                lane != 2,
                raw == 255,
            ];
            let mut events = vec![('R', 0, peer)];
            let count = if lane == 3 { 8 } else { flags.len() };
            for (index, &flag) in flags[..count].iter().enumerate() {
                events.push(('W', 1 + index as u16, u8::from(flag)));
            }
            let result = if lane == 3 { 9 } else { u8::from(lane == 2) };
            cycles += run(raw, &data, &events, result);
        }
    }
    cycles
}
