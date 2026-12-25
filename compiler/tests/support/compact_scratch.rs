//! A live BCD helper shares the page with an array and the call frame.
pub const SOURCE: &str = r#"
#include <cc8b.h>

CC8B_HOT uint8_t timers[16];
uint8_t sample[9];

uint8_t tick(uint8_t n) {
    uint8_t i = n & 15u;
    uint8_t before = timers[i];
    uint8_t next = eb_bcd_add8(before, n);
    timers[i] = next;
    sample[0] = before;
    return next ^ before;
}
"#;

/// Include carry between both digits and wrap past 99. The lower nibble
/// selects a timer, so an overlap with scratch also corrupts its neighbors.
pub fn exercise(mut run: impl FnMut(u8, &[u8; 16]) -> (u8, u8, [u8; 16])) {
    let packed = |n: u8| (n / 10) << 4 | (n % 10);
    for initial in 0..100 {
        for increment in 0..100 {
            let n = packed(increment);
            let i = usize::from(n & 15);
            let before = packed(initial);
            let next = packed((initial + increment) % 100);
            let mut timers = [0x42; 16];
            timers[i] = before;
            let actual = run(n, &timers);
            timers[i] = next;
            assert_eq!(
                actual,
                (next ^ before, before, timers),
                "{initial} + {increment}"
            );
        }
    }
}
