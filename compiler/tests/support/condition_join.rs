//! Test both outcomes of a short circuit and each way to set the fallback.
//! Every selected input is volatile, so skipping or repeating a read is visible.
pub const SOURCE: &str = r#"
#include <stdint.h>
volatile uint8_t inputs[2];

uint8_t accept(uint8_t mask) {
    uint8_t ready = mask & 7u;
    if (!ready) {
        if (mask & 64u) ready = inputs[0] >= 15u;
        else ready = inputs[1] & 4u;
    }
    if (ready) return 37u;
    return 15u;
}

uint8_t gate(uint8_t mask) {
    uint8_t ready = mask & 3u;
    if (ready) ready = inputs[0] != 0u;
    if (ready) return mask;
    return 0u;
}
"#;

pub fn exercise(mut run: impl FnMut(&str, u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut cycles = 0;
    for mask in 0..=u8::MAX {
        for sample in [0, 1, 4, 14, 15, 16, 0x80, 0xff] {
            let data = [sample, !sample];
            let mut reads = Vec::new();
            let ready = if mask & 7 != 0 {
                true
            } else if mask & 64 != 0 {
                reads.push(('R', 0, sample));
                sample >= 15
            } else {
                reads.push(('R', 1, !sample));
                !sample & 4 != 0
            };
            cycles += run("accept", mask, &data, &reads, if ready { 37 } else { 15 });
            reads.clear();
            if mask & 3 != 0 {
                reads.push(('R', 0, sample));
            }
            let gated = if mask & 3 != 0 && sample != 0 {
                mask
            } else {
                0
            };
            cycles += run("gate", mask, &data, &reads, gated);
        }
    }
    cycles
}
