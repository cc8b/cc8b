//! A descending search where failed tag tests are cheap and a matching
//! tag must pass two independent rank checks before we can stop.
pub const SOURCE: &str = r#"
#include <cc8b.h>

CC8B_HOT uint8_t tags[32];
CC8B_HOT uint8_t ranks[32];

uint8_t lookup(uint8_t key, uint8_t limit) {
    uint8_t i = 32;
    while (i) {
        --i;
        if (tags[i] != key) continue;
        if (!ranks[i]) continue;
        if (ranks[i] < limit) return i;
    }
    return 255;
}
"#;

pub fn exercise(mut run: impl FnMut(&[u8; 32], &[u8; 32], u8, u8) -> (u32, u64)) -> u64 {
    let mut clocks = 0;
    for stride in [0u8, 16, 187] {
        let tags = std::array::from_fn(|i| (i as u8).wrapping_mul(stride));
        let ranks = std::array::from_fn(|i| match i % 4 {
            3 => 0,
            2 => 255,
            _ => (i as u8).wrapping_mul(37).wrapping_add(1),
        });
        for key in 0..=u8::MAX {
            for limit in [0, 1, 32, 128, 255] {
                let expected = (0..tags.len())
                    .rfind(|&i| tags[i] == key && (1..limit).contains(&ranks[i]))
                    .map_or(255, |i| i as u32);
                let (found, cycles) = run(&tags, &ranks, key, limit);
                assert_eq!(found, expected, "stride={stride}, key={key}, limit={limit}");
                clocks += cycles;
            }
        }
    }
    clocks
}
