//! Exhaust the ordered pairs, including each possible borrow and signed overflow.
pub const SOURCE: &str = include_str!("../fixtures/byte_distance.c");
pub const NAMES: [&str; 3] = ["difference", "reverse", "within"];

pub const CLAMPED: [&str; 4] = ["excess", "shortfall", "headroom", "above"];

pub fn exercise(name: &str, mut run: impl FnMut(u32, u32) -> u32) {
    for a in 0..=255u32 {
        for b in 0..=255u32 {
            let expected = match name {
                "excess" => a.saturating_sub(b),
                "shortfall" => b.saturating_sub(a),
                "headroom" => 127u32.saturating_sub(a) | b,
                "above" => a.saturating_sub(192) ^ b,
                "within" => u32::from(a.abs_diff(b) < 10),
                "difference" | "reverse" => a.abs_diff(b),
                _ => unreachable!(),
            };
            assert_eq!(run(a, b), expected, "{name}({a}, {b})");
        }
    }
}
