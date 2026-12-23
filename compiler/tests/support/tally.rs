//! Keep all three entries callable. The helper can use both index registers.
//! Exercise every stop position, a complete scan, skipped events and repeated bins.
pub const SOURCE: &str = include_str!("../fixtures/tally.c");
pub const ENTRIES: [&str; 3] = ["tally", "scan", "increment"];

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    let mut data = [0u8; 513];
    for i in 0..128 {
        data[i] = (i * 41) as u8;
        data[128 + i] = (i % 23 * 11) as u8;
    }
    for key in 0..=u8::MAX {
        let mut events = Vec::new();
        let mut bins = [0u8; 256];
        let mut total = 0;
        for i in (0..128u16).rev() {
            let value = data[usize::from(i)];
            events.push(('R', i, value));
            if value == key {
                break;
            }
            if value < 128 {
                continue;
            }
            let bin = data[usize::from(value)];
            let count = &mut bins[usize::from(bin)];
            let offset = 256 + u16::from(bin);
            events.push(('R', value.into(), bin));
            events.push(('R', offset, *count));
            *count += 1;
            events.push(('W', offset, *count));
            if *count == 1 {
                events.push(('R', 512, total));
                total += 1;
                events.push(('W', 512, total));
            }
        }
        events.push(('R', 512, total));
        clocks += run(key, &data, &events, total);
    }
    clocks
}
