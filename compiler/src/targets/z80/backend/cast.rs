//! Construct widened integers in register pairs before publishing snapshots.
//! Byte-to-word conversions frequently feed address arithmetic. Keeping the
//! result in HL lets the machine pass reuse it directly instead of storing two
//! individual bytes and immediately reloading the same word.
use super::Emitter;

impl Emitter<'_> {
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
