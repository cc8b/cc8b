//! Cross-target checks of byte, nine-bit and full-word address products.
pub const SOURCE: &str = include_str!("../fixtures/scaled_index.c");
pub const CASES: [(&str, u32, u32); 5] = [
    ("pairs", 2, 255),
    ("quads", 4, 127),
    ("sixes", 6, 85),
    ("sevens", 7, 73),
    ("wider", 4, 128),
];

pub fn exercise((name, scale, last): (&str, u32, u32), mut run: impl FnMut(u32, u32) -> u32) {
    for index in 0..=255 {
        for base in [0, 1, 127, 128, 254, 255] {
            let expected = if index <= last {
                index * scale + base
            } else {
                0
            };
            assert_eq!(run(index, base), expected, "{name}({index}, {base})");
        }
    }
}
