//! Keep the scan index and the value it selects in different registers.
//! A negative value skips the second read. A successful match exits early.
pub const SOURCE: &str = r#"
#include <cc8b.h>
uint8_t cells[256];
uint8_t probe(uint8_t mask) {
    uint8_t i = 32u;
    while (i) {
        --i;
        uint8_t index = cells[i];
        if (index & 128u) continue;
        if (mask & 1u) {
            ++index;
            cells[i] = index;
        }
        if (cells[index + 64u] != 0u) return i;
    }
    return 0xffu;
}
"#;

pub fn exercise(mut run: impl FnMut(u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut cycles = 0;
    for seed in 0..=u8::MAX {
        let mut cells = [0; 256];
        for (i, byte) in cells[..32].iter_mut().enumerate() {
            *byte = seed.wrapping_sub(i as u8 * 5);
        }
        for mask in [0, 1] {
            let mut cells = cells;
            // Half the scans run to exhaustion. The others stop at every
            // possible slot, with and without a preceding index update.
            let stop = (seed >> 1) & 31;
            if seed & 1 != 0 {
                let slot = usize::from(stop);
                cells[slot] &= 127;
                cells[64 + usize::from(cells[slot] + mask)] = 1;
            }
            let mut events = Vec::new();
            let mut result = 0xff;
            for i in (0..32).rev() {
                let mut index = cells[i];
                events.push(('R', i as u16, index));
                if index >= 128 {
                    continue;
                }
                if mask != 0 {
                    index += 1;
                    events.push(('W', i as u16, index));
                }
                let address = 64 + usize::from(index);
                events.push(('R', address as u16, cells[address]));
                if cells[address] != 0 {
                    result = i as u8;
                    break;
                }
            }
            assert_eq!(result, if seed & 1 == 0 { 0xff } else { stop });
            cycles += run(mask, &cells, &events, result);
        }
    }
    cycles
}
