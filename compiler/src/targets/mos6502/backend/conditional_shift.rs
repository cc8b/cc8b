//! Apply the target-independent conditional shift proof to MOS memory and A.
use super::*;
pub(super) use crate::c99::conditional_shift::{plans, Shift};
use crate::c99::conditional_shift::{Action, Change};
#[cfg(test)]
use crate::c99::{rotate_plan, verify};

fn operation(change: &Change, i: u16) -> Option<(&'static str, u8)> {
    let (op, byte) = change.byte(i)?;
    let mnemonic = match op {
        Binary::And => "and",
        Binary::Or => "ora",
        Binary::Xor => "eor",
        _ => unreachable!(),
    };
    Some((mnemonic, byte))
}

impl Emitter<'_> {
    pub(super) fn conditional_shift(&mut self, plan: &Shift) {
        let base = self.direct_address(plan.address).unwrap();
        let changes = match &plan.action {
            Action::Carry { input, yes, no } => {
                let source = self.direct_address(*input).unwrap();
                self.line(if plan.left { "asl" } else { "lsr" }, source);
                self.line(if plan.left { "rol" } else { "ror" }, base);
                self.branch_flags("bcc", &self.block(*yes), &self.block(*no));
                return;
            }
            Action::Masks(changes) => changes,
        };
        let first = if plan.left { 0 } else { plan.width - 1 };
        let cached = plan.width == 1 || changes.len() >= 2;
        let home = format!("{base}+{first}");
        if cached {
            self.line("lda", &home);
        }
        for change in changes {
            self.line(
                if plan.left { "asl" } else { "lsr" },
                if cached { "a" } else { &home },
            );
            for n in 1..plan.width {
                let i = if plan.left { n } else { first - n };
                self.line(if plan.left { "rol" } else { "ror" }, format!("{base}+{i}"));
            }
            let done = self.fresh();
            self.line(if change.when_set { "bcc" } else { "bcs" }, &done);
            if cached {
                if let Some((op, byte)) = operation(change, first) {
                    self.line(op, format!("#{byte}"));
                }
            }
            let mut saved = false;
            for i in 0..plan.width {
                if cached && i == first {
                    continue;
                }
                if let Some((op, byte)) = operation(change, i) {
                    if cached && !saved {
                        self.line("tax", "");
                        saved = true;
                    }
                    self.line("lda", format!("{base}+{i}"));
                    self.line(op, format!("#{byte}"));
                    self.line("sta", format!("{base}+{i}"));
                }
            }
            if saved {
                self.line("txa", "");
            }
            self.label(&done);
        }
        if cached {
            self.line("sta", &home);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates(p: &Program) -> usize {
        let f = &p.functions[0];
        let layout = frame(f, p).unwrap();
        plans(p, f, &layout, &rotate_plan::Plan::default()).len()
    }

    #[test]
    fn paired_shift_requires_both_exact_updates_and_an_unobserved_carry() {
        let source = "#include <stdint.h>\nvolatile uint8_t device;\n\
            uint8_t step(uint8_t h, uint8_t l) { uint8_t c = h >> 7;\n\
            h = (l >> 7) | (h << 1); l <<= 1;\n\
            if (c) h ^= 53; return h + l; }";
        let parse = |s: &str| crate::c99::compile(s, &[], &[], true).unwrap();
        assert_eq!(candidates(&parse(source)), 1);
        for (from, to) in [
            ("h >> 7", "h >> 6"),
            ("l >> 7", "l >> 6"),
            ("h << 1", "h << 2"),
            ("l <<= 1", "l <<= 2"),
            ("l <<= 1", "l >>= 1"),
            ("l <<= 1", "device = h; l <<= 1"),
            ("uint8_t l)", "volatile uint8_t l)"),
            ("return h + l", "return h + l + c"),
            ("uint8_t h,", "int8_t h,"),
        ] {
            assert_eq!(candidates(&parse(&source.replace(from, to))), 0, "{to}");
        }
    }

    #[test]
    fn require_a_single_edge_bit_identical_shifts_and_no_other_effects() {
        let source = "#include <stdint.h>\nuint16_t a,b; volatile uint8_t device;\n\
            void act(void) { if ((a & 0x8000u) != 0u) {a = (a << 1) ^ 0x4703u;} else a <<= 1; }";
        let parse = |s: &str| crate::c99::compile(s, &[], &[], true).unwrap();
        let p = parse(source);
        assert_eq!(candidates(&p), 1);
        for (from, to) in [
            ("0x8000u", "0xc000u"),
            ("0x8000u", "1u"),
            ("0x8000u", "0x4000u"),
            ("a <<= 1", "a <<= 2"),
            ("a <<= 1", "a >>= 1"),
            ("a <<= 1", "b = a << 1"),
            ("0x4703u", "b"),
            ("{a =", "{device++; a ="),
            ("a << 1", "b << 1"),
            ("uint16_t a", "volatile uint16_t a"),
        ] {
            assert_eq!(candidates(&parse(&source.replace(from, to))), 0, "{to}");
        }
        // Reusing an otherwise private result or jumping directly into
        // either arm makes it illegal to discard the original definition.
        let mut exposed = p.clone();
        let f = &mut exposed.functions[0];
        let mask = f
            .instructions
            .iter()
            .find_map(|i| match *i {
                Inst::Binary {
                    op: Binary::And,
                    dst,
                    ..
                } => Some(dst),
                _ => None,
            })
            .unwrap();
        let dst = f.values.len();
        f.values.push(ValueType::WORD);
        f.instructions
            .insert(f.instructions.len() - 1, Inst::Copy { dst, src: mask });
        verify::verify(&exposed).unwrap();
        assert_eq!(candidates(&exposed), 0);
        let mut jumped = p;
        let f = &mut jumped.functions[0];
        let label = f
            .instructions
            .iter()
            .find_map(|i| match *i {
                Inst::Branch { yes, .. } => Some(yes),
                _ => None,
            })
            .unwrap();
        f.instructions.insert(0, Inst::Jump(label));
        verify::verify(&jumped).unwrap();
        assert_eq!(candidates(&jumped), 0);
    }
}
