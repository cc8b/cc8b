//! Materialize C comparison results. Direct branches consume processor flags
//! instead and need neither a normalized byte nor a result slot.
use super::*;
use crate::c99::ordering::order;

struct BitTest {
    value: ValueId,
    shifts: u32,
    invert: bool,
}

impl Emitter<'_> {
    /// A threshold at a power of two is just the high bit if all greater bits
    /// are clear. Equality also needs the threshold to be the last possible
    /// value. Use facts at the comparison, never a later branch's refinement.
    fn bit_test(&self, at: usize, op: Binary, lhs: ValueId, rhs: ValueId) -> Option<BitTest> {
        let bounds = self.frame.operand_maxima.get(at)?;
        let maximum = |value| bounds[usize::from(value != lhs)];
        let (value, threshold, invert) = if matches!(op, Binary::Eq | Binary::Ne) {
            let (value, constant) = if let Some(n) = self.scalar_constant(rhs) {
                (lhs, n)
            } else {
                (rhs, self.scalar_constant(lhs)?)
            };
            match constant {
                0 => (value, 1, op == Binary::Eq),
                n if n == maximum(value)? => (value, n, op == Binary::Ne),
                _ => return None,
            }
        } else {
            let test = order(op, lhs, rhs, self.ty(lhs), |v| self.scalar_constant(v));
            (test.lhs, test.constant?, test.less)
        };
        // CMP / LDA #0 / ROL costs six clocks. A longer shift chain loses.
        if !matches!(threshold, 1 | 2 | 4 | 8) || maximum(value)? >= threshold * 2 {
            return None;
        }
        Some(BitTest {
            value,
            shifts: threshold.trailing_zeros(),
            invert,
        })
    }

    pub(super) fn compare(
        &mut self,
        at: usize,
        dst: ValueId,
        op: Binary,
        lhs: ValueId,
        rhs: ValueId,
    ) {
        if let Some(test) = self.bit_test(at, op, lhs, rhs) {
            self.line("lda", self.byte(test.value, 0));
            for _ in 0..test.shifts {
                self.line("lsr", "a");
            }
            self.store_bit(dst, test.invert);
        } else if matches!(op, Binary::Eq | Binary::Ne) {
            // XOR leaves the differing bits in A. The equal path already
            // contains zero, including after the final byte of a wide value.
            let different = self.fresh();
            let width = usize::from(self.ty(lhs).size);
            for byte in 0..width {
                self.line("lda", self.byte(lhs, byte));
                self.line("eor", self.byte(rhs, byte));
                if byte + 1 < width {
                    self.line("bne", &different);
                }
            }
            self.nonzero(dst, op == Binary::Eq, Some(&different));
        } else {
            let less = self.order_carry(op, lhs, rhs);
            self.line("lda", "#0");
            self.line("rol", "a");
            self.store_bit(dst, less);
        }
    }

    pub(super) fn normalize(&mut self, dst: ValueId, src: ValueId, invert: bool) {
        self.line("lda", self.byte(src, 0));
        for byte in 1..usize::from(self.ty(src).size) {
            self.line("ora", self.byte(src, byte));
        }
        self.nonzero(dst, invert, None);
    }

    /// The fallthrough tests A. An earlier unequal byte can jump straight
    /// to the nonzero arm. Neither path needs an unconditional jump.
    fn nonzero(&mut self, dst: ValueId, invert: bool, different: Option<&str>) {
        let done = self.fresh();
        self.line("beq", &done);
        if let Some(different) = different {
            self.label(different);
        }
        self.line("lda", "#1");
        self.label(&done);
        self.store_bit(dst, invert);
    }

    fn store_bit(&mut self, dst: ValueId, invert: bool) {
        if invert {
            self.line("eor", "#1");
        }
        self.boolean_result(dst);
    }
}
