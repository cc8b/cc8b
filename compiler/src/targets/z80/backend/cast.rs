//! Construct conversions in registers before publishing the result.
use super::{Emitter, Known};
use crate::c99::extract::{Addition, ShiftedByte, ShiftedSum};

impl Emitter<'_> {
    pub(super) fn shifted_sum(&mut self, plan: &ShiftedSum) {
        match plan.input {
            Addition::Rounded(src) => {
                self.load_a(src, 0);
                if plan.bits == 8 {
                    self.line("rlca", "");
                    self.line("and", "1");
                    self.store_a(plan.dst, 0);
                    return;
                }
                self.line("add", format!("a,{}", 1 << (plan.bits - 1)));
            }
            Addition::Bytes(a, b) => {
                self.load_a(a, 0);
                if let Some(n) = self.immediate(b, 0) {
                    self.line("add", format!("a,{n}"));
                } else {
                    self.line("ld", "b,a");
                    self.load_a(b, 0);
                    self.line("add", "a,b");
                }
            }
        }
        self.line("rra", "");
        self.shift_accumulator_right(usize::from(plan.bits - 1));
        self.store_a(plan.dst, 0);
    }

    pub(super) fn shifted_byte(&mut self, window: ShiftedByte) -> bool {
        let ShiftedByte {
            src,
            dst,
            byte,
            bits,
        } = window;
        if bits == 0 || (byte != 0 && matches!(self.frame.known[src], Some(Known::Address(..)))) {
            return false;
        }
        self.load_pair_at(src, "hl", byte);
        match bits {
            1 => {
                self.line("ld", "a,h");
                self.line("rrca", "");
                self.line("ld", "a,l");
                self.line("rra", "");
            }
            7 => {
                self.line("ld", "a,l");
                self.line("rlca", "");
                self.line("ld", "a,h");
                self.line("rla", "");
            }
            _ => {
                // Select the upper 8-k bits of L and lower k bits of H.
                // Rotating that byte right k places puts both in position.
                self.line("ld", "a,l");
                self.line("xor", "h");
                self.line("and", (u8::MAX << bits).to_string());
                self.line("xor", "h");
                for _ in 0..bits.min(8 - bits) {
                    self.line(if bits <= 4 { "rrca" } else { "rlca" }, "");
                }
            }
        }
        self.store_a(dst, 0);
        true
    }

    pub(super) fn cast(&mut self, dst: usize, src: usize, boolean: bool) {
        if boolean {
            self.normalize(dst, src, false);
            return;
        }
        let from = self.size(src);
        let to = self.size(dst);
        if self.cfg_registers && from < to && matches!(to, 2 | 4) {
            if from == 1 {
                self.load_a(src, 0);
                self.line("ld", "l,a");
                if self.function.values[src].signed {
                    // The sign is carried into A, yielding exactly 00 or FF.
                    // L already captured the original low byte before A changes.
                    self.line("add", "a,a");
                    self.line("sbc", "a,a");
                    self.line("ld", "h,a");
                } else {
                    self.line("ld", "h,0");
                }
                self.line("ld", format!("({}),hl", self.slot(dst, 0)));
                if to == 4 {
                    // Keep the low word live in HL while constructing the high
                    // word. Overwriting HL here would force a later low reload.
                    if self.function.values[src].signed {
                        self.line("ld", "d,h");
                        self.line("ld", "e,h");
                    } else {
                        self.line("ld", "de,0");
                    }
                    self.line("ld", format!("({}),de", self.slot(dst, 2)));
                }
                return;
            }
            if from == 2 && to == 4 {
                self.load_pair(src, "hl");
                self.line("ld", format!("({}),hl", self.slot(dst, 0)));
                if self.function.values[src].signed {
                    self.line("ld", "a,h");
                    self.line("add", "a,a");
                    self.line("sbc", "a,a");
                    self.line("ld", "d,a");
                    self.line("ld", "e,a");
                } else {
                    self.line("ld", "de,0");
                }
                self.line("ld", format!("({}),de", self.slot(dst, 2)));
                return;
            }
        }

        if self.cfg_registers
            && self.spill_webs
            && from == 2
            && to == 1
            && self.frame.known[src].is_none()
        {
            self.load_pair(src, "hl");
            self.line("ld", "a,l");
            self.store_a(dst, 0);
            return;
        }
        // Preserve the established lowering when the register pass is disabled,
        // and for truncation or same-width conversions. Source/destination live
        // ranges interfere in the frame allocator, including escaped snapshots.
        let copied = from.min(to);
        if copied == 2 || copied == 4 {
            self.value_to_memory(src, &self.slot(dst, 0), copied);
        } else {
            for byte in 0..copied {
                self.load_a(src, byte);
                self.store_a(dst, byte);
            }
        }
        if to > from {
            if self.function.values[src].signed {
                self.load_a(src, from - 1);
                self.line("add", "a,a");
                self.line("sbc", "a,a");
            } else {
                self.line("ld", "a,0");
            }
            for byte in from..to {
                self.store_a(dst, byte);
            }
        }
    }
}
