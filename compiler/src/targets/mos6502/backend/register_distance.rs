//! Use the borrow from a byte subtraction to select its absolute value.
//!
//! Recognize both orderings of a comparison with two opposite subtractions
//! before register allocation erases operand identities. In binary mode SBC
//! leaves C clear on the negative arm. EOR preserves that carry, so ADC #1
//! finishes the negation. A, N and Z agree on both exits. C and V may differ.
use super::register_alloc::{Facts, Location};
use super::register_liveness::Analysis;
use super::{register_globals, Frame, Function, Program};
use crate::machine::{Opcode, StateSet};
use std::collections::BTreeSet;

struct Code<'a> {
    lines: &'a [String],
    live: &'a Analysis,
    facts: Facts,
    private: &'a BTreeSet<usize>,
    incoming: Vec<usize>,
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

    /// Return the store index of a straight-line arm computing lhs - rhs.
    fn arm(&self, at: usize, lhs: &str, rhs: &str) -> Option<usize> {
        use Opcode::*;
        let [carry, load, sub, store] = self.live.effects.get(at..at + 4)? else {
            return None;
        };
        (carry.opcode == Some(Sec)
            && load.opcode == Some(Lda)
            && load.operand == lhs
            && sub.opcode == Some(Sbc)
            && sub.operand == rhs
            && store.opcode == Some(Sta)
            && !self.live.live_out[at + 3].intersects(StateSet::C | StateSet::V))
        .then_some(at + 3)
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
        let (x, y) = match branch.opcode? {
            Bcs => (&rhs.operand, &lhs.operand),
            Bcc => (&lhs.operand, &rhs.operand),
            _ => return None,
        };
        if [x, y]
            .iter()
            .any(|s| !s.starts_with('#') && self.facts.location(s, false).is_none())
        {
            return None;
        }
        let first = self.skip_labels(at + 3);
        let left = self.arm(first, x, y)?;
        let alternate = left + 2;
        let second = self.skip_labels(alternate);
        let right = self.arm(second, y, x)?;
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
        let subtrahend = if resident {
            &lhs.operand
        } else {
            out.push(self.lines[at].clone());
            &rhs.operand
        };
        out.push("    sec".into());
        out.push(format!("    sbc {subtrahend}"));
        out.push(format!("    bcs {}", branch.operand));
        out.extend_from_slice(&self.lines[at + 3..first]);
        out.push("    eor #$ff".into());
        out.push("    adc #1".into());
        out.extend_from_slice(&self.lines[alternate..second]);
        out.push(self.lines[right].clone());
        Some(join)
    }
}

pub(super) fn optimize(
    lines: &[String],
    live: &Analysis,
    private: &BTreeSet<usize>,
    program: &Program,
    f: &Function,
    frame: &Frame,
) -> Option<Vec<String>> {
    if !live.effects.iter().any(|e| e.opcode == Some(Opcode::Sbc))
        || live
            .effects
            .iter()
            .any(|e| !e.known || matches!(e.opcode, Some(Opcode::Sed | Opcode::Plp)))
        || !register_globals::ordinary_loads(f)
    {
        return None;
    }
    let mut incoming = vec![0; lines.len()];
    for &target in live.successors.iter().flatten() {
        incoming[target] += 1;
    }
    let code = Code {
        lines,
        live,
        facts: Facts::new(program, f, frame),
        private,
        incoming,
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
        optimize(&lines, &live, private, &Program::default(), &f, &frame)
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
