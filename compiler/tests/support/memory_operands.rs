//! Exercise direct byte operands with interleaved volatile reads and writes.
//! A second use of a captured value must survive an intervening overwrite.
pub const SOURCE: &str = r#"
#include <stdint.h>
volatile uint8_t inputs[8];

uint8_t sample(uint8_t arg) {
    uint8_t old = inputs[0];
    uint8_t diff = (uint8_t)(old - inputs[1]);
    inputs[1] = old;
    if (diff && ((diff ^ inputs[2]) & 128u))
        diff = inputs[3];
    inputs[4] = (uint8_t)(diff + inputs[4]);
    return (uint8_t)(diff ^ arg);
}

uint8_t compare(uint8_t arg) {
    uint8_t v = (uint8_t)(arg ^ inputs[5]);
    if (v < inputs[6]) return inputs[7];
    return (uint8_t)(v ^ inputs[5]);
}

uint8_t reuse(uint8_t arg) {
    uint8_t v = inputs[6];
    uint8_t first = (uint8_t)(arg & v);
    inputs[6] = first;
    return (uint8_t)(v - first);
}
"#;

pub const ENTRIES: [&str; 3] = ["sample", "compare", "reuse"];

pub fn exercise(mut run: impl FnMut(&str, u8, &[u8], &[(char, u16, u8)], u8) -> u64) -> u64 {
    let mut clocks = 0;
    for diff in 0..=u8::MAX {
        for arg in [0u8, 1, 127, 128, 255] {
            let old = arg.wrapping_mul(71);
            let prior = old.wrapping_sub(diff);
            let data = [old, prior, arg, !arg, 113, arg ^ diff, arg, !diff];
            let mut accesses = vec![('R', 0, old), ('R', 1, prior), ('W', 1, old)];
            let mut value = diff;
            if diff != 0 {
                accesses.push(('R', 2, arg));
                if (diff ^ arg) >= 128 {
                    accesses.push(('R', 3, !arg));
                    value = !arg;
                }
            }
            accesses.extend([('R', 4, 113), ('W', 4, value.wrapping_add(113))]);
            clocks += run("sample", arg, &data, &accesses, value ^ arg);

            let (last, result) = if diff < arg {
                (('R', 7, !diff), !diff)
            } else {
                (('R', 5, arg ^ diff), arg)
            };
            let reads = [('R', 5, arg ^ diff), ('R', 6, arg), last];
            clocks += run("compare", arg, &data, &reads, result);

            let first = diff & arg;
            let reuse = [('R', 6, arg), ('W', 6, first)];
            clocks += run("reuse", diff, &data, &reuse, arg.wrapping_sub(first));
        }
    }
    clocks
}
