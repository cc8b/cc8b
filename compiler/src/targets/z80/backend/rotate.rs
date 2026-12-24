//! Select Z80 register rotations and consume outgoing carry.
use super::{layout, private, Emitter, Frame, Known};
use crate::c99::{
    ir::*,
    rotate_plan::{self as rotate, Input, Layout},
};
pub(super) use rotate::Plan;
use std::collections::BTreeSet;

impl Layout for Frame {
    fn constant(&self, value: ValueId) -> Option<u32> {
        if let Some(Known::Constant(n)) = self.known[value] {
            Some(n)
        } else {
            None
        }
    }
    fn address(&self, value: ValueId) -> Option<(&str, i32)> {
        if let Some(Known::Address(name, offset)) = &self.known[value] {
            Some((name, i32::from(*offset)))
        } else {
            None
        }
    }
    fn local_name(&self, function: &Function, id: usize) -> String {
        layout::local(function, id)
    }
    fn global_name(&self, program: &Program, name: &str) -> String {
        layout::global(program, name)
    }

    fn private_locals(&self, function: &Function) -> BTreeSet<usize> {
        private::locals(function, self, false)
    }
}
pub(super) fn plan(program: &Program, function: &Function, frame: &Frame) -> Plan {
    rotate::plan(program, function, frame, false)
}

impl Emitter<'_> {
    /// Shift the complete unsigned scalar once. Its outgoing bit is
    /// already in carry. Adjacent private diamonds share the registers.
    pub(super) fn conditional_shift(&mut self, plan: &crate::c99::conditional_shift::Shift) {
        use crate::c99::conditional_shift::Action;
        let base = self.direct(plan.address).expect("proved direct shift");
        let changes = match &plan.action {
            Action::Carry { input, yes, no } => {
                let source = self.direct(*input).expect("proved direct shift input");
                self.line("ld", format!("hl,{source}"));
                self.line(if plan.left { "sla" } else { "srl" }, "(hl)");
                self.line("ld", format!("hl,{base}"));
                self.line(if plan.left { "rl" } else { "rr" }, "(hl)");
                self.line("jp", format!("c,{}", self.block(*yes)));
                self.line("jp", self.block(*no));
                return;
            }
            Action::Masks(changes) => changes,
        };
        let (low, lanes): (&str, &[&str]) = match plan.width {
            1 => ("a", &["a"]),
            2 => ("hl", &["l", "h"]),
            4 => ("hl", &["l", "h", "e", "d"]),
            _ => unreachable!(),
        };
        self.line("ld", format!("{low},({base})"));
        if plan.width == 4 {
            self.line("ld", format!("de,({base}+2)"));
        }
        for change in changes {
            if plan.left {
                self.line("add", format!("{low},{low}"));
                for lane in lanes.iter().skip(2) {
                    self.line("rl", lane);
                }
            } else {
                for (i, lane) in lanes.iter().rev().enumerate() {
                    self.line(if i == 0 { "srl" } else { "rr" }, lane);
                }
            }
            let done = self.fresh();
            self.line(
                "jp",
                format!("{},{done}", if change.when_set { "nc" } else { "c" }),
            );
            for (i, &lane) in lanes.iter().enumerate() {
                let Some((op, byte)) = change.byte(i as u16) else {
                    continue;
                };
                if lane != "a" {
                    self.line("ld", format!("a,{lane}"));
                }
                let instruction = match op {
                    Binary::And => "and",
                    Binary::Or => "or",
                    Binary::Xor => "xor",
                    _ => unreachable!(),
                };
                self.line(instruction, byte.to_string());
                if lane != "a" {
                    self.line("ld", format!("{lane},a"));
                }
            }
            self.label(&done);
        }
        self.line("ld", format!("({base}),{low}"));
        if plan.width == 4 {
            self.line("ld", format!("({base}+2),de"));
        }
    }

    pub(super) fn fused_rotation(&mut self, at: usize, plan: &Plan) -> bool {
        if let Some(rotation) = plan.rotations.get(&at) {
            let width = rotation.width;
            match rotation.input {
                Input::Address(address) => {
                    let source = self.direct(address).expect("proved direct rotation source");
                    self.line(
                        "ld",
                        format!("{},({source})", if width == 1 { "a" } else { "hl" }),
                    );
                    if width == 4 {
                        self.line("ld", format!("de,({source}+2)"));
                    }
                }
                Input::Value(value) => {
                    if width == 1 {
                        self.load_a(value, 0);
                    } else {
                        self.load_pair(value, "hl");
                        if width == 4 {
                            self.load_pair_at(value, "de", 2);
                        }
                    }
                }
            }
            self.rotate_registers(width, rotation.left);
            let destination = self
                .direct(rotation.address)
                .expect("proved direct rotation destination");
            self.line(
                "ld",
                format!("({destination}),{}", if width == 1 { "a" } else { "hl" }),
            );
            if width == 4 {
                self.line("ld", format!("({destination}+2),de"));
            }
            return true;
        }
        if let Some(branch) = plan.branches.get(&at) {
            self.line(
                "jp",
                format!(
                    "{},{}",
                    if branch.when_set { "c" } else { "nc" },
                    self.block(branch.yes)
                ),
            );
            self.line("jp", self.block(branch.no));
            return true;
        }
        if let Some(&output) = plan.outputs.get(&at) {
            self.line("ld", "a,0");
            self.line("adc", "a,0");
            self.boolean(output);
            return true;
        }
        plan.skip.contains(&at)
    }

    /// Input/output A, HL or DE:HL. Left-one leaves the original top bit in C;
    /// none of the direct stores used above changes flags. Other counts make
    /// no carry promise and are used only by the general publication form.
    fn rotate_registers(&mut self, width: u16, left: u8) {
        let bits = width * 8;
        let forward = u16::from(left) <= bits / 2;
        let count = if forward {
            u16::from(left)
        } else {
            bits - u16::from(left)
        };
        if width == 1 {
            for _ in 0..count {
                self.line(if forward { "rlca" } else { "rrca" }, "");
            }
            return;
        }
        if width == 2 {
            if count == 8 {
                for args in ["a,h", "h,l", "l,a"] {
                    self.line("ld", args);
                }
                return;
            }
            let loop_label = self.fresh();
            if count > 2 {
                self.line("ld", format!("b,{count}"));
                self.label(&loop_label);
            }
            for _ in 0..if count > 2 { 1 } else { count } {
                self.line("ld", if forward { "a,h" } else { "a,l" });
                self.line(if forward { "rlca" } else { "rrca" }, "");
                if forward {
                    self.line("adc", "hl,hl");
                } else {
                    self.line("rr", "h");
                    self.line("rr", "l");
                }
            }
            if count > 2 {
                self.line("djnz", loop_label);
            }
            return;
        }
        match count / 8 {
            1 => {
                for args in if forward {
                    ["a,d", "d,e", "e,h", "h,l", "l,a"]
                } else {
                    ["a,l", "l,h", "h,e", "e,d", "d,a"]
                } {
                    self.line("ld", args);
                }
            }
            2 => self.line("ex", "de,hl"),
            _ => {}
        }
        let remainder = count % 8;
        let loop_label = self.fresh();
        if remainder > 1 {
            self.line("ld", format!("b,{remainder}"));
            self.label(&loop_label);
        }
        if remainder != 0 {
            self.line("ld", if forward { "a,d" } else { "a,l" });
            self.line(if forward { "rlca" } else { "rrca" }, "");
            if forward {
                self.line("adc", "hl,hl");
                self.line("rl", "e");
                self.line("rl", "d");
            } else {
                for reg in ["d", "e", "h", "l"] {
                    self.line("rr", reg);
                }
            }
        }
        if remainder > 1 {
            self.line("djnz", loop_label);
        }
    }
}
