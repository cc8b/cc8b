//! Use the borrow from a byte subtraction to select its absolute value
//! or clamp a negative result to zero.
//!
//! Match the two arms before register allocation erases operand identities.
//! In binary mode SBC leaves C clear on the negative arm. Either load zero
//! or use EOR and ADC #1 to negate the result with that clear carry.
//! A, N and Z agree on both exits. C and V may differ.
use super::register_alloc::{Facts, Location};
use super::register_constants::immediate;
use super::register_liveness::Analysis;
use super::{register_globals, Function};
#[cfg(test)]
use super::{Frame, Program};
use crate::machine::{Opcode, StateSet};
use std::collections::BTreeSet;

struct Code<'a> {
    lines: &'a [String],
    live: &'a Analysis,
    facts: &'a Facts,
    private: &'a BTreeSet<usize>,
    incoming: &'a [usize],
}

struct Arm<'a> {
    store: usize,
    difference: Option<(&'a str, &'a str)>,
}

/// Both arms of a clamped subtraction return zero at equality. The
/// comparison can therefore use the boundary itself or its successor
/// (x > k becomes CMP #k+1). Never wrap a threshold of 255 to zero.
fn same_boundary(test: &str, operand: &str) -> bool {
    test == operand
        || matches!((immediate(test), immediate(operand)), (Some(t), Some(k))
            if t == k || k.checked_add(1) == Some(t))
}

impl Code<'_> {
    fn skip_labels(&self, mut at: usize) -> usize {
        while self
            .lines
            .get(at)
            .is_some_and(|s| s.trim_end().ends_with(':'))
        {
            at += 1;
        }
        at
    }

    /// Recognize a straight-line arm storing either zero or a difference.
    fn arm(&self, at: usize) -> Option<Arm<'_>> {
        use Opcode::*;
        let effects = &self.live.effects;
        let (store, difference) = match effects.get(at..)? {
            [zero, ..] if zero.opcode == Some(Lda) && immediate(&zero.operand) == Some(0) => {
                (at + 1, None)
            }
            [carry, load, sub, ..]
                if carry.opcode == Some(Sec)
                    && load.opcode == Some(Lda)
                    && sub.opcode == Some(Sbc) =>
            {
                (at + 3, Some((load.operand.as_str(), sub.operand.as_str())))
            }
            _ => return None,
        };
        (effects.get(store)?.opcode == Some(Sta)
            && !self.live.live_out[store].intersects(StateSet::C | StateSet::V))
        .then_some(Arm { store, difference })
    }

    fn fold(&self, at: usize, out: &mut Vec<String>) -> Option<usize> {
        use Opcode::*;
        let effects = &self.live.effects;
        let [lhs, rhs, branch] = effects.get(at..at + 3)? else {
            return None;
        };
        if lhs.opcode != Some(Lda) || rhs.opcode != Some(Cmp) {
            return None;
        }
        let (x, y) = (lhs.operand.as_str(), rhs.operand.as_str());
        if [x, y]
            .iter()
            .any(|s| !s.starts_with('#') && self.facts.location(s, false).is_none())
        {
            return None;
        }
        let first = self.skip_labels(at + 3);
        let left = self.arm(first)?;
        let alternate = left.store + 2;
        let second = self.skip_labels(alternate);
        let right = self.arm(second)?;
        let (positive, negative) = match branch.opcode? {
            Bcs => (right.difference, left.difference),
            Bcc => (left.difference, right.difference),
            _ => return None,
        };
        let clamped = match (positive, negative) {
            (Some(a), Some(b)) if a == (x, y) && b == (y, x) => None,
            (Some((a, b)), None) if a == x && same_boundary(y, b) => Some((a, b)),
            (None, Some((a, b))) if b == x && same_boundary(y, a) => Some((a, b)),
            _ => return None,
        };
        let (left, right) = (left.store, right.store);
        // Only the comparison may enter the arms, including through any
        // consecutive labels or switch dispatch targets.
        if self.live.successors[at + 2] != [at + 3, alternate]
            || self.incoming[at + 1..=right].iter().any(|&n| n != 1)
            || self.lines[left] != self.lines[right]
        {
            return None;
        }
        let join = right + 1;
        match effects[left + 1].opcode? {
            Jmp if self.live.successors[left + 1] == [join] => {}
            Rts if effects.get(self.skip_labels(join))?.opcode == Some(Rts) => {}
            _ => return None,
        }
        // The absolute value is symmetric. If the right input has just
        // been saved from A, subtract the left input directly instead.
        // Ordinary dead-store analysis can then remove the private spill.
        let resident = at > 0
            && self.incoming[at] == 1
            && effects[at - 1].opcode == Some(Sta)
            && matches!(self.facts.location(&rhs.operand, false),
                Some(Location::Frame(byte)) if self.private.contains(&byte)
                    && self.facts.location(&effects[at - 1].operand, true) == Some(Location::Frame(byte)));
        let subtrahend = if let Some((a, b)) = clamped {
            out.push(format!("    lda {a}"));
            b
        } else if resident {
            x
        } else {
            out.push(self.lines[at].clone());
            y
        };
        out.push("    sec".into());
        out.push(format!("    sbc {subtrahend}"));
        out.push(format!("    bcs {}", branch.operand));
        out.extend_from_slice(&self.lines[at + 3..first]);
        if clamped.is_some() {
            out.push("    lda #0".into());
        } else {
            out.push("    eor #$ff".into());
            out.push("    adc #1".into());
        }
        out.extend_from_slice(&self.lines[alternate..second]);
        out.push(self.lines[right].clone());
        Some(join)
    }
}

pub(super) fn optimize(
    lines: &[String],
    live: &Analysis,
    private: &BTreeSet<usize>,
    facts: &Facts,
    f: &Function,
) -> Option<Vec<String>> {
    if !live.effects.iter().any(|e| e.opcode == Some(Opcode::Sbc))
        || !live.binary_arithmetic()
        || !register_globals::ordinary_loads(f)
    {
        return None;
    }
    let code = Code {
        lines,
        live,
        facts,
        private,
        incoming: live.incoming_counts(),
    };
    let mut out = Vec::new();
    let mut start = 0;
    for (at, effect) in live.effects.iter().enumerate() {
        if at < start || effect.opcode != Some(Opcode::Lda) {
            continue;
        }
        let mut replacement = Vec::new();
        if let Some(end) = code.fold(at, &mut replacement) {
            out.extend_from_slice(&lines[start..at]);
            out.append(&mut replacement);
            start = end;
        }
    }
    if start == 0 {
        return None;
    }
    out.extend_from_slice(&lines[start..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::c99::ir::ValueType;

    const SOURCE: &str = "lda __eb_frames+0
cmp __eb_frames+1
bcs right
left:
sec
lda __eb_frames+1
sbc __eb_frames+0
sta __eb_frames+2
jmp end
right:
again:
sec
lda __eb_frames+0
sbc __eb_frames+1
sta __eb_frames+2
end:
rts";

    fn run(source: &str, result: StateSet, private: &BTreeSet<usize>) -> Option<Vec<String>> {
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let live = super::super::register_liveness::analyze(
            &lines,
            &Default::default(),
            &Default::default(),
            result,
        );
        let f = Function {
            name: "delta".into(),
            params: vec![],
            return_type: Some(ValueType::BYTE),
            locals: vec![],
            values: vec![],
            instructions: vec![],
        };
        let frame = Frame {
            size: 3,
            ..Frame::default()
        };
        optimize(
            &lines,
            &live,
            private,
            &Facts::new(&Program::default(), &f, &frame),
            &f,
        )
    }

    fn folds(source: &str, result: StateSet) -> bool {
        run(source, result, &BTreeSet::new()).is_some()
    }

    #[test]
    fn use_an_already_captured_right_input_only_after_its_own_private_store() {
        for (before, private, expected) in [
            ("sta __eb_frames+1+0", 1, "sbc __eb_frames+0"),
            ("sta __eb_frames+1", 0, "sbc __eb_frames+1"),
            ("sta __eb_frames+2", 1, "sbc __eb_frames+1"),
            ("sta __eb_frames+1\nagain2:", 1, "sbc __eb_frames+1"),
        ] {
            let source = format!("{before}\n{SOURCE}");
            let lines = run(&source, StateSet::A, &BTreeSet::from([private])).unwrap();
            assert_eq!(
                lines.iter().find(|l| l.contains("sbc ")).unwrap().trim(),
                expected
            );
        }
    }

    #[test]
    fn only_dead_carry_and_overflow_allow_negation() {
        let result = StateSet::A | StateSet::N | StateSet::Z;
        assert!(folds(SOURCE, result));
        for flag in [StateSet::C, StateSet::V] {
            assert!(!folds(SOURCE, result | flag));
        }
        for before in [
            "sed",
            "plp",
            "bne left",
            "bne right",
            "bne again",
            "jmp unknown",
        ] {
            assert!(!folds(&format!("{before}\n{SOURCE}"), result));
        }
    }

    #[test]
    fn clamping_requires_the_same_boundary_and_an_unobservable_borrow() {
        let source = SOURCE
            .replace("sec\nlda __eb_frames+1\nsbc __eb_frames+0", "lda #0")
            .replace("cmp __eb_frames+1", "cmp #128")
            .replace("sbc __eb_frames+1", "sbc #$7f");
        let result = StateSet::A | StateSet::N | StateSet::Z;
        let lines = run(&source, result, &BTreeSet::new()).unwrap();
        assert!(lines.iter().any(|line| line.trim() == "sbc #$7f"));
        assert!(lines.iter().any(|line| line.trim() == "lda #0"));
        assert!(!lines.iter().any(|line| line.contains("cmp")));
        assert!(folds(&source.replace("cmp #128", "cmp #127"), result));
        for (from, to) in [
            ("cmp #128", "cmp #129"),
            ("cmp #128", "cmp #126"),
            ("lda #0", "lda #1"),
            ("bcs right", "bcc right"),
            ("sec", "clc"),
            ("jmp end", "jmp again"),
        ] {
            assert!(!folds(&source.replace(from, to), result), "{to}");
        }
        assert!(!same_boundary("#0", "#255"));
        for flag in [StateSet::C, StateSet::V] {
            assert!(!folds(&source, result | flag));
        }
        for before in ["sed", "plp", "bne left", "bne right", "bne again"] {
            assert!(!folds(&format!("{before}\n{source}"), result));
        }
    }

    #[test]
    fn require_opposite_subtractions_single_destination_and_common_exit() {
        for (old, new) in [
            ("bcs right", "bcc right"),
            ("sbc __eb_frames+0", "sbc __eb_frames+1"),
            ("sta __eb_frames+2", "sta __eb_frames+1"),
            ("jmp end", "jmp again"),
            ("sec", "clc"),
        ] {
            assert!(!folds(&SOURCE.replacen(old, new, 1), StateSet::A));
        }
        for input in ["(__eb_src),y", "__eb_frames+3", "$9f23", "user"] {
            assert!(!folds(&SOURCE.replace("__eb_frames+1", input), StateSet::A));
        }
    }
}
