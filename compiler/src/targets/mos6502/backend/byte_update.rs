//! Direct ordinary-object scalar updates. NMOS RMW instructions perform a dummy
//! write, so neither volatile accesses nor arbitrary numeric/pointer addresses
//! may use this lowering.
use super::*;

impl Emitter<'_> {
    pub(super) fn byte_update(&mut self, position: usize, uses: &[usize]) -> bool {
        let Inst::Binary { dst, op, lhs, rhs } = &self.function.instructions[position] else {
            return false;
        };
        let Some(Inst::Store {
            address,
            src,
            volatile: false,
        }) = self.function.instructions.get(position + 1)
        else {
            return false;
        };
        let width = usize::from(self.ty(*dst).size);
        if src != dst
            || uses[*dst] != 1
            || !matches!(width, 1 | 2 | 4)
            || (width != 1 && self.ty(*dst).signed)
        {
            return false;
        }
        let (source, step, opcode) = match op {
            Binary::Add if matches!(self.frame.known[*lhs], Some(Known::Constant(_))) => {
                (*rhs, *lhs, "inc")
            }
            Binary::Add => (*lhs, *rhs, "inc"),
            Binary::Sub => (*lhs, *rhs, "dec"),
            Binary::Shl => (*lhs, *rhs, "asl"),
            Binary::Shr if !self.ty(*lhs).signed => (*lhs, *rhs, "lsr"),
            _ => return false,
        };
        let Some(Known::Constant(amount @ 1..=255)) = self.frame.known[step] else {
            return false;
        };
        if usize::from(self.ty(source).size) != width {
            return false;
        }
        let shift = matches!(op, Binary::Shl | Binary::Shr);
        if shift {
            // C promotes shift operands independently. Only the value's
            // representation matters for a single-bit shift.
            if amount != 1 {
                return false;
            }
        } else if usize::from(self.ty(step).size) != width
            || (width != 1 && (self.ty(source).signed || self.ty(step).signed))
            || (amount != 1 && width != 2)
        {
            return false;
        }
        let Some(storage) = self.placement_store(*address, width) else {
            return false;
        };
        // Known::Storage exists only for a nonvolatile load whose snapshot
        // remains unchanged through this store. Requiring the same exact
        // object/addend also excludes a saved postfix value and alias writes.
        if self.frame.known[source] != Some(Known::Storage(storage.clone())) {
            return false;
        }
        // The arithmetic result has no observer except the immediately
        // following store. Scalar IR has no live processor-flags contract:
        // comparisons and carry chains establish their own flags, and the
        // memory-result ABI promises neither A nor flags across entries.
        if width == 1 {
            self.line(opcode, storage);
        } else if shift {
            // Start at the end that supplies zero and propagate carry
            // towards the other end. No temporary or carry setup is needed.
            let left = *op == Binary::Shl;
            let rotate = if left { "rol" } else { "ror" };
            for i in 0..width {
                let byte = if left { i } else { width - i - 1 };
                self.line(
                    if i == 0 { opcode } else { rotate },
                    format!("{storage}+{byte}"),
                );
            }
        } else if amount != 1 {
            // A byte stride changes the high byte of a word by at most
            // one. STA preserves the carry or inverted borrow from A.
            let add = *op == Binary::Add;
            let done = self.fresh();
            self.line(if add { "clc" } else { "sec" }, "");
            self.line("lda", &storage);
            self.line(if add { "adc" } else { "sbc" }, format!("#{amount}"));
            self.line("sta", &storage);
            self.line(if add { "bcc" } else { "bcs" }, &done);
            self.line(opcode, format!("{storage}+1"));
            self.label(&done);
        } else if opcode == "inc" {
            let done = self.fresh();
            for byte in 0..width {
                self.line("inc", format!("{storage}+{byte}"));
                if byte + 1 < width {
                    self.line("bne", &done);
                }
            }
            self.label(&done);
        } else {
            // Borrow is needed exactly while lower original bytes are zero.
            // Test them before changing them, then decrement the affected
            // suffix from high to low. Intermediate order is unobservable for
            // these bounded ordinary objects; volatile/device paths never enter.
            let labels: Vec<_> = (0..width - 1).map(|_| self.fresh()).collect();
            for (byte, label) in labels.iter().enumerate() {
                self.line("lda", format!("{storage}+{byte}"));
                self.line("bne", label);
            }
            self.line("dec", format!("{storage}+{}", width - 1));
            for (byte, label) in labels.iter().enumerate().rev() {
                self.label(label);
                self.line("dec", format!("{storage}+{byte}"));
            }
        }
        true
    }
}
