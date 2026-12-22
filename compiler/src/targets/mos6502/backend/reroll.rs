//! The shared independence proof permits a descending index. Starting at
//! most at 127 keeps BPL valid for every step, including a two-byte stride.
use super::Emitter;
use crate::c99::reroll::{Byte, Op, Plan};

impl Emitter<'_> {
    pub(super) fn reroll(&mut self, plan: &Plan<'_>) {
        let operand = |b: Byte| format!("__eb_obj_{}+{},x", b.object, b.offset);
        let repeat = self.fresh();
        self.line("ldx", format!("#{}", (plan.count - 1) * plan.stride));
        self.label(&repeat);
        for lane in &plan.lanes {
            self.line("lda", operand(lane.from));
            for &op in &lane.ops {
                match op {
                    Op::Not => self.line("eor", "#255"),
                    Op::Add(n) => {
                        self.line("clc", "");
                        self.line("adc", format!("#{n}"));
                    }
                    Op::Or(n) => self.line("ora", format!("#{n}")),
                    Op::And(n) => self.line("and", format!("#{n}")),
                    Op::Xor(n) => self.line("eor", format!("#{n}")),
                    Op::Rotate(n) => {
                        for _ in 0..n {
                            self.line("asl", "a");
                            self.line("adc", "#0");
                        }
                    }
                }
            }
            self.line("sta", operand(lane.to));
        }
        for _ in 0..plan.stride {
            self.line("dex", "");
        }
        self.line("bpl", &repeat);
    }
}
