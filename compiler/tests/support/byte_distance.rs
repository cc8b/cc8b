//! Exhaust the ordered pairs, including each possible borrow and signed overflow.
pub const SOURCE: &str = include_str!("../fixtures/byte_distance.c");
pub const NAMES: [&str; 3] = ["difference", "reverse", "within"];

pub fn exercise(name: &str, mut run: impl FnMut(u32, u32) -> u32) {
    for a in 0..=255u32 {
        for b in 0..=255u32 {
            let d = a.abs_diff(b);
            let expected = if name == "within" {
                u32::from(d < 10)
            } else {
                d
            };
            assert_eq!(run(a, b), expected, "{name}({a}, {b})");
        }
    }
}
