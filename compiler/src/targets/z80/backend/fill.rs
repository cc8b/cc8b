//! Forward fills never read back the destination. Both constant and
//! variable counts leave HL at the first byte past the written range.
use super::*;

impl Emitter<'_> {
    /// Loop recognition retains the pointer update when the source uses
    /// it again. A store through an unbounded pointer could have overwritten
    /// an operand of that addition, so require an isolated frame.
    pub(super) fn fill_end(&mut self, at: usize, address: ValueId, count: ValueId) -> bool {
        if !self.isolated_frame || !self.register_arithmetic {
            return false;
        }
        let Some(&Inst::Binary {
            dst,
            op: Binary::Add,
            lhs,
            rhs,
        }) = self.function.instructions.get(at + 1)
        else {
            return false;
        };
        if !((lhs == address && rhs == count) || (lhs == count && rhs == address))
            || self.frame.known[dst].is_some()
            || self.size(dst) != 2
        {
            return false;
        }
        self.line("ld", format!("({}),hl", self.slot(dst, 0)));
        true
    }

    /// Constant lengths need no parity test or runtime counter conversion.
    /// Four stores still fit inside the two-store loop plus its setup.
    fn fixed_fill(&mut self, address: ValueId, value: ValueId, n: u16) {
        self.load_pair(address, "hl");
        if n == 0 {
            return;
        }
        self.load_a(value, 0);
        let group = match n {
            1..=3 => n,
            4..=15 => 1,
            _ if n.is_multiple_of(4) => 4,
            _ => 2,
        };
        let iterations = n / group;
        if !n.is_multiple_of(group) {
            // An odd count has exactly one leading byte.
            self.line("ld", "(hl),a");
            self.line("inc", "hl");
        }
        let repeat = self.fresh();
        if iterations > 1 {
            self.line("ld", format!("b,{}", iterations as u8));
            if iterations > 256 {
                self.line("ld", format!("d,{}", iterations.div_ceil(256)));
            }
            self.label(&repeat);
        }
        for _ in 0..group {
            self.line("ld", "(hl),a");
            self.line("inc", "hl");
        }
        if iterations > 1 {
            self.line("djnz", &repeat);
            if iterations > 256 {
                self.line("dec", "d");
                self.line("jp", format!("nz,{repeat}"));
            }
        }
    }

    pub(super) fn fill(
        &mut self,
        address: usize,
        value: usize,
        count: usize,
        bounds: Option<crate::c99::range::FillCount>,
    ) {
        if let Some(n) = bounds.filter(|n| n.min == n.max) {
            self.fixed_fill(address, value, n.max);
            return;
        }
        let single_run = bounds.is_some_and(|n| n.fits_byte_counter());
        let check_zero = bounds.is_none_or(|n| n.min == 0);
        // One fewer DJNZ per pair saves 13 clocks. Keep short fills
        // compact and avoid the shift and extra branch on their hot path.
        let paired = bounds.is_some_and(|n| n.max >= 16);
        let outer = if paired {
            bounds.is_none_or(|n| n.max > 512)
        } else {
            !single_run
        };
        let done = self.fresh();
        let repeat = self.fresh();
        self.load_a(value, 0);
        self.line("ld", "c,a");
        self.load_pair(address, "hl");
        if single_run {
            self.load_a(count, 0);
            self.line("ld", "b,a");
            if check_zero {
                self.line("or", "a");
                self.line("jp", format!("z,{done}"));
            }
            if paired {
                // A zero low byte for a proven count of 256 becomes 255.
                self.line("dec", "b");
                self.line("srl", "b");
                self.line("inc", "b");
            }
        } else {
            self.load_pair(count, "de");
            if check_zero {
                self.line("ld", "a,d");
                self.line("or", "e");
                self.line("jp", format!("z,{done}"));
            }
            // The low byte counts iterations in the first run. Subsequent
            // runs begin at B=0 and execute exactly 256 iterations.
            self.line("dec", "de");
            if paired {
                self.line("srl", "d");
                self.line("rr", "e");
            }
            self.line("ld", "b,e");
            self.line("inc", "b");
            if outer {
                self.line("inc", "d");
            }
        }
        // floor((n - 1) / 2) + 1 iterations. Carry holds bit zero of
        // n - 1 across INC, so an odd count skips the first store.
        let last = self.fresh();
        if paired {
            self.line("jp", format!("nc,{last}"));
        }
        // Never read back the destination, even for a full page.
        self.label(&repeat);
        if paired {
            self.line("ld", "(hl),c");
            self.line("inc", "hl");
            self.label(&last);
        }
        self.line("ld", "(hl),c");
        self.line("inc", "hl");
        self.line("djnz", &repeat);
        if outer {
            self.line("dec", "d");
            self.line("jp", format!("nz,{repeat}"));
        }
        if check_zero {
            self.label(&done);
        }
    }
}
