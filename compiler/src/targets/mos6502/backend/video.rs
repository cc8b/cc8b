//! X16 implementation of the portable VRAM operations. The caller owns the
//! existing CTRL/FX configuration. Leave it and address generator 1 alone.
use super::*;

impl Emitter<'_> {
    pub(super) fn video_write(&mut self, [bank, offset, src, count]: [ValueId; 4], fill: bool) {
        let fixed = match self.frame.known[count] {
            Some(Known::Constant(0)) => return,
            Some(Known::Constant(n)) => Some(n),
            _ => None,
        };
        let done = self.fresh();
        if fixed.is_none() {
            self.line("ldx", self.byte(count, 0));
            self.line("beq", &done);
        }
        // Set a 17-bit destination and unit stride. Writes to DATA0 advance
        // the hardware address. Never read DATA0 or use an indexed store.
        for (byte, reg) in ["$9f20", "$9f21"].iter().enumerate() {
            self.line("lda", self.byte(offset, byte));
            self.line("sta", reg);
        }
        if let Some(Known::Constant(n)) = self.frame.known[bank] {
            self.line("lda", format!("#${:02x}", 0x10 | (n & 1)));
        } else {
            self.line("lda", self.byte(bank, 0));
            self.line("and", "#1");
            self.line("ora", "#$10");
        }
        self.line("sta", "$9f22");

        // An immediate CPY saves the LDX setup on fixed-size copies. A
        // variable length stays in X, so the loop never reloads the count.
        let step = self.fresh();
        if fill {
            if let Some(n) = fixed.filter(|&n| n != 1) {
                self.line("ldx", format!("#{n}"));
            }
            self.line("lda", self.byte(src, 0));
            self.label(&step);
        } else {
            match (self.direct_address(src), fixed) {
                (Some(base), Some(1)) => self.line("lda", base),
                (base, _) => {
                    let operand = if let Some(base) = base {
                        format!("{base},y")
                    } else {
                        self.pointer(src, "__eb_src");
                        "(__eb_src),y".into()
                    };
                    self.line("ldy", "#0");
                    self.label(&step);
                    self.line("lda", operand);
                }
            }
        }
        self.line("sta", "$9f23");
        if fixed != Some(1) {
            if !fill {
                self.line("iny", "");
            }
            match (fixed, fill) {
                (Some(n), false) => self.line("cpy", format!("#{n}")),
                _ => self.line("dex", ""),
            }
            self.line("bne", step);
        }
        if fixed.is_none() {
            self.label(&done);
        }
    }
}
