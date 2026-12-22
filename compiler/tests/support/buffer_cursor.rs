//! Exercise the same conditional, variable-stride writes on each CPU.
pub const SOURCE: &str = include_str!("../fixtures/buffer_cursor.c");
pub const LAYOUTS: [(u16, &[&str]); 2] =
    [(0, &["cursor_run"]), (237, &["cursor_run", "first_byte"])];
pub const COUNT: u8 = 68;

pub fn exercise(mut run: impl FnMut(u16, u8, &[(u16, u8)]) -> u64) -> u64 {
    let mut expected = Vec::with_capacity(2 * usize::from(COUNT));
    let mut clocks = 0;
    for start in 0..=511u16 {
        expected.clear();
        let mut pos = start;
        let mut value = start as u8;
        for _ in 0..COUNT {
            expected.push((pos, value));
            pos += 1;
            if pos as u8 != 0 {
                expected.push((pos, !value));
            }
            pos += 5 - u16::from(value & 1);
            value = value.wrapping_add(1);
        }
        clocks += run(start, start as u8, &expected);
    }
    clocks
}
