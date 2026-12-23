//! Use the Z80 task selector's 16-bit activity masks. An active task passes
//! the predicate only if its first argument is the tag. Tag 1 and request 2
//! force the other active tasks through the rejecting branch.
pub const SOURCE: &str = include_str!("../fixtures/task_selection.c");

pub fn exercise(mut run: impl FnMut(&[u8], &[(char, u16, u8)], u8) -> u64) -> (u64, u64) {
    const STRIDE: usize = 13;
    let mut tasks = [0; 16 * STRIDE];
    let mut reads = Vec::with_capacity(16 * 5);
    let (mut total, mut peak) = (0, 0);
    for mask in 0..=u16::MAX {
        // A hit at 16 or on an inactive task must inspect every flag.
        let hit = usize::from(mask % 17);
        let mut result = u8::MAX;
        reads.clear();
        for (i, task) in tasks.chunks_exact_mut(STRIDE).enumerate() {
            task[0] = if mask & (1 << i) != 0 { 8 } else { 0 };
            task[1] = u8::from(i == hit);
            if result == u8::MAX {
                let n = if task[0] == 0 { 1 } else { 5 };
                for (j, &value) in task[..n].iter().enumerate() {
                    reads.push(('R', (i * STRIDE + j) as u16, value));
                }
                if task[0] != 0 && i == hit {
                    result = i as u8;
                }
            }
        }
        let cycles = run(&tasks, &reads, result);
        total += cycles;
        peak = peak.max(cycles);
    }
    (total, peak)
}
