//! Exercise both operand orders and an overlapping field at a control-flow join.
pub const SOURCE: &str = include_str!("../fixtures/packed_fields.c");
pub const NAMES: [&str; 3] = ["cell", "slot", "overlap"];

pub fn exercise(name: &str, mut run: impl FnMut(u32, u32) -> u32) {
    for a in 0..=255u32 {
        for b in 0..=255u32 {
            let expected = match name {
                "cell" => (a / 16) * 64 + b / 4,
                "slot" => a * 8 + b % 8,
                "overlap" => a * 8 + b % if a & 1 != 0 { 16 } else { 8 },
                _ => unreachable!(),
            };
            assert_eq!(run(a, b), expected, "{name}({a}, {b})");
        }
    }
}
