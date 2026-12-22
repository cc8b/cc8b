//! Emit strided byte transfers with one source and destination pointer.
//! Partition only when the shared disjointness proof permits loop fission.
use super::Emitter;
use crate::c99::reroll::{Byte, Lane, Op, Plan};

fn adjacent(a: Byte<'_>, b: Byte<'_>) -> bool {
    a.object == b.object && a.offset.abs_diff(b.offset) <= 1
}

impl Emitter<'_> {
    fn advance(&mut self, pair: &str, from: usize, to: usize) {
        for _ in 0..from.abs_diff(to) {
            self.line(if to < from { "dec" } else { "inc" }, pair);
        }
    }

    fn transfer_loop(&mut self, lanes: &[Lane<'_>], count: usize, stride: usize) {
        let first = &lanes[0];
        self.line(
            "ld",
            format!("hl,__eb_obj_{}+{}", first.from.object, first.from.offset),
        );
        self.line(
            "ld",
            format!("de,__eb_obj_{}+{}", first.to.object, first.to.offset),
        );
        if lanes.len() == stride
            && lanes.iter().enumerate().all(|(i, lane)| {
                lane.ops.is_empty()
                    && lane.from.offset == first.from.offset + i
                    && lane.to.offset == first.to.offset + i
            })
        {
            self.line("ld", format!("bc,{}", count * stride));
            self.line("ldir", "");
            return;
        }

        // LDI advances both pointers and leaves P/V set while BC is
        // nonzero. When the last lane is plain we can also use it as the
        // loop test. Count only the bytes transferred by LDI, since all
        // transformed lanes leave BC alone.
        let next = |i: usize| {
            lanes
                .get(i + 1)
                .map(|l| (l.from.offset, l.to.offset))
                .unwrap_or((first.from.offset + stride, first.to.offset + stride))
        };
        let plain = |i: usize| {
            let lane = &lanes[i];
            lane.ops.is_empty() && next(i) == (lane.from.offset + 1, lane.to.offset + 1)
        };
        let block_count = (0..lanes.len()).filter(|&i| plain(i)).count() * count;
        let block_test = plain(lanes.len() - 1) && u16::try_from(block_count).is_ok();
        let repeat = self.fresh();
        if block_test {
            self.line("ld", format!("bc,{block_count}"));
        } else {
            self.line("ld", format!("b,{count}"));
        }
        self.label(&repeat);
        for (i, lane) in lanes.iter().enumerate() {
            if block_test && plain(i) {
                self.line("ldi", "");
                continue;
            }
            self.line("ld", "a,(hl)");
            for &op in &lane.ops {
                match op {
                    Op::Not => self.line("cpl", ""),
                    Op::Add(n) => self.line("add", format!("a,{n}")),
                    Op::Or(n) => self.line("or", n.to_string()),
                    Op::And(n) => self.line("and", n.to_string()),
                    Op::Xor(n) => self.line("xor", n.to_string()),
                    Op::Rotate(n) => {
                        for _ in 0..n.min(8 - n) {
                            self.line(if n <= 4 { "rlca" } else { "rrca" }, "");
                        }
                    }
                }
            }
            self.line("ld", "(de),a");
            let (from, to) = next(i);
            self.advance("hl", lane.from.offset, from);
            self.advance("de", lane.to.offset, to);
        }
        if block_test {
            self.line("jp", format!("pe,{repeat}"));
        } else {
            self.line("djnz", &repeat);
        }
    }

    pub(super) fn reroll(&mut self, plan: &Plan<'_>) {
        let mut lanes = plan.lanes.as_slice();
        while !lanes.is_empty() {
            let n = lanes
                .windows(2)
                .take_while(|w| adjacent(w[0].from, w[1].from) && adjacent(w[0].to, w[1].to))
                .count()
                + 1;
            self.transfer_loop(&lanes[..n], plan.count, plan.stride);
            lanes = &lanes[n..];
        }
    }
}
