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
        let (source, one, opcode) = match op {
            Binary::Add if self.frame.known[*lhs] == Some(Known::Constant(1)) => {
                (*rhs, *lhs, "inc")
            }
            Binary::Add => (*lhs, *rhs, "inc"),
            Binary::Sub => (*lhs, *rhs, "dec"),
            _ => return false,
        };
        if usize::from(self.ty(source).size) != width
            || usize::from(self.ty(one).size) != width
            || (width != 1 && (self.ty(source).signed || self.ty(one).signed))
            || self.frame.known[one] != Some(Known::Constant(1))
        {
            return false;
        }
        let Some(Known::Address(name, offset)) = &self.frame.known[*address] else {
            return false;
        };
        // Known::Storage exists only for a nonvolatile load whose snapshot
        // remains unchanged through this store. Requiring the same exact
        // object/addend also excludes a saved postfix value and alias writes.
        let storage = if *offset == 0 {
            name.clone()
        } else {
            format!("{name}{offset:+}")
        };
        if self.frame.known[source] != Some(Known::Storage(storage.clone())) {
            return false;
        }
        let end = usize::try_from(*offset)
            .ok()
            .and_then(|offset| offset.checked_add(width));
        let ordinary = end.is_some_and(|end| {
            self.program.objects.iter().any(|object| {
                !object.read_only
                    && *name == global_symbol(self.program, &object.name)
                    && end <= object.data.len()
            }) || self.function.locals.iter().enumerate().any(|(id, local)| {
                !local.volatile
                    && *name == local_symbol(self.function, id)
                    && end <= usize::from(local.size)
            })
        });
        if !ordinary {
            return false;
        }
        // The arithmetic result has no observer except the immediately
        // following store. Scalar IR has no live processor-flags contract:
        // comparisons and carry chains establish their own flags, and the
        // memory-result ABI promises neither A nor flags across entries.
        if width == 1 {
            self.line(opcode, storage);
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
