//! Repeated calls to a small branching leaf before and inside a loop.
pub const SOURCE: &str = include_str!("../fixtures/loop_fold.c");

pub const PROFILED: &str = include_str!("../fixtures/loop_distance.c");

pub fn exercise(run: impl FnMut(u8, u8) -> (u32, u64)) -> u64 {
    let fold = |x: u8| x.min(u8::MAX - x);
    compare(run, fold, |v, i| fold(v.wrapping_add(i)))
}

/// One ordinary call and two loop calls to the same helper. Include the
/// wrap at 128 and both outcomes of the helper's sign test.
pub fn exercise_profiled(run: impl FnMut(u8, u8) -> (u32, u64)) -> u64 {
    let distance = |x: u8| (x as i8).unsigned_abs();
    compare(run, distance, |v, i| {
        distance(v.wrapping_add(i)) ^ distance(i)
    })
}

fn compare(
    mut run: impl FnMut(u8, u8) -> (u32, u64),
    initial: impl Fn(u8) -> u8,
    step: impl Fn(u8, u8) -> u8,
) -> u64 {
    let mut clocks = 0;
    for n in [0, 1, 2, 3, 17, 31, 63, 127, 128] {
        for x in 0..=u8::MAX {
            let expected = (1..=n).rev().fold(initial(x), &step);
            let (result, cycles) = run(n, x);
            assert_eq!(result, u32::from(expected), "n={n}, x={x}");
            clocks += cycles;
        }
    }
    clocks
}
