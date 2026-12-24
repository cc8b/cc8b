//! Call the same branching leaf before the loop and after a wrapping add.
//! The folded value is its unsigned distance from the nearer byte endpoint.
pub const SOURCE: &str = include_str!("../fixtures/loop_fold.c");

pub fn exercise(mut run: impl FnMut(u8, u8) -> (u32, u64)) -> u64 {
    let fold = |x: u8| x.min(u8::MAX - x);
    let mut clocks = 0;
    for n in [0, 1, 2, 3, 17, 31, 63, 127, 128] {
        for x in 0..=u8::MAX {
            let expected = (1..=n).rev().fold(fold(x), |v, i| fold(v.wrapping_add(i)));
            let (result, cycles) = run(n, x);
            assert_eq!(result, u32::from(expected), "n={n}, x={x}");
            clocks += cycles;
        }
    }
    clocks
}
