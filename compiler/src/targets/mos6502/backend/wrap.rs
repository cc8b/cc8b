//! Consume the carry from a complete unsigned sum or the borrow from a
//! difference. The IR comparison identifies the two snapshots. The actual
//! emitted instructions determine whether the machine flag still exists.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Produced {
    at: usize,
    end: usize,
}

impl Emitter<'_> {
    pub(super) fn arithmetic_result(&self, at: usize) -> Produced {
        Produced {
            at,
            end: self.text.len(),
        }
    }

    /// Return the branch for a *false* comparison, as required by branch_flags.
    pub(super) fn wrap_flag(&self, produced: Option<Produced>, at: usize) -> Option<&'static str> {
        let Produced { at: prior, end } = produced?;
        let code = &self.function.instructions;
        let Inst::Binary { op, lhs, rhs, .. } = code[at] else {
            return None;
        };
        if lhs == rhs || self.ty(lhs).signed || self.ty(rhs) != self.ty(lhs) {
            return None;
        }
        // Normalize to a < b or its negation. In unsigned arithmetic a sum
        // fell below an input iff it carried. A difference became larger
        // than the minuend iff it borrowed (C clear on the 6502).
        let (a, b, less) = match op {
            Binary::Lt | Binary::Ge => (lhs, rhs, op == Binary::Lt),
            Binary::Gt | Binary::Le => (rhs, lhs, op == Binary::Gt),
            _ => return None,
        };
        let set = match code[prior] {
            Inst::Binary {
                op: Binary::Add,
                dst,
                lhs,
                rhs,
            } if a == dst && (b == lhs || b == rhs) => true,
            Inst::Binary {
                op: Binary::Sub,
                dst,
                lhs,
                ..
            } if b == dst && a == lhs => false,
            Inst::BcdAdd {
                dst,
                lhs,
                rhs,
                bytes,
            } if a == dst && u16::from(bytes) == self.ty(dst).size => {
                let maxima = self.frame.operand_maxima.get(prior)?;
                let other = if b == lhs {
                    maxima[1]?
                } else if b == rhs {
                    maxima[0]?
                } else {
                    return None;
                };
                // Each packed byte adds at most $66 in adjustment. If the
                // other addend is at most $99..99, the total increment is
                // smaller than the modulus. An outgoing decimal carry then
                // strictly decreases the captured value, even for non-BCD
                // nibbles. Without carry the high byte cannot decrease; if
                // equal, it received no carry, so repeat for lower bytes.
                let max_addend = match bytes {
                    1 => 0x99,
                    2 => 0x9999,
                    4 => 0x9999_9999,
                    _ => return None,
                };
                if other > max_addend {
                    return None;
                }
                true
            }
            _ => return None,
        };
        // Values in the IR are mutable. Between the arithmetic and its
        // test, admit only pure computations on other destinations and
        // stores confined to globals or ordinary local objects. Neither
        // can reach an address-taken IR temporary.
        for (index, inst) in code.iter().enumerate().take(at).skip(prior + 1) {
            match inst {
                Inst::Store {
                    address,
                    src,
                    volatile: false,
                } if self.global_writes.get(index) == Some(&true)
                    || storage::direct_local(
                        self.function,
                        &self.frame.known[*address],
                        self.ty(*src).size,
                    )
                    .is_some() => {}
                Inst::Address { dst, .. }
                | Inst::Const { dst, .. }
                | Inst::Copy { dst, .. }
                | Inst::Cast { dst, .. }
                | Inst::Binary { dst, .. }
                | Inst::Unary { dst, .. }
                    if *dst != a && *dst != b => {}
                _ => return None,
            }
        }
        // Byte stores, extracts and index setup may intervene. Reject
        // labels, calls and every operation outside this carry-neutral set.
        if !self.text.get(end..)?.lines().all(|line| {
            matches!(
                line.split_whitespace().next(),
                Some("lda" | "ldx" | "ldy" | "sta" | "stx" | "sty" | "tax" | "tay" | "txa" | "tya")
            )
        }) {
            return None;
        }
        Some(if less == set { "bcc" } else { "bcs" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_wide_inputs_need_all_callers_and_the_current_parameter_value() {
        for (width, maximum) in [(16, u16::MAX as u32), (32, u32::MAX)] {
            let bound = |before: &str, argument: &str, public: bool| {
                let source = format!(
                    "#include <cc8b.h>\n\
                     typedef uint{width}_t word;\n\
                     word combine(word x, word y) {{ {before} return eb_bcd_add{width}(x, y); }}\n\
                     word relay(word x, word y) {{ return combine(x, y); }}\n\
                     word entry(word n) {{ if (n == 7u) return combine(n, 0x1234u);\n\
                         return relay(n, {argument}); }}"
                );
                let mut program =
                    crate::c99::compile(&source, &[], &["entry".into()], false).unwrap();
                if public {
                    program.roots.push("combine".into());
                }
                let index = program
                    .functions
                    .iter()
                    .position(|f| f.name == "combine")
                    .unwrap();
                let add = program.functions[index]
                    .instructions
                    .iter()
                    .position(|inst| matches!(inst, Inst::BcdAdd { .. }))
                    .unwrap();
                frames(&program).unwrap()[index].operand_maxima[add][1].unwrap()
            };
            assert_eq!(bound("", "42u", false), 0x1234);
            assert_eq!(bound("", "0x9a00u", false), 0x9a00);
            assert_eq!(bound("", "n", false), maximum);
            assert_eq!(bound("", "42u", true), maximum);
            assert_eq!(bound("y = x;", "42u", false), maximum);
            assert_eq!(
                bound("((uint8_t *)&y)[1] = (uint8_t)x;", "42u", false),
                maximum
            );
        }
    }
}
