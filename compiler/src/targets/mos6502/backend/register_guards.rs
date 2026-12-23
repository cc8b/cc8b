//! Keep a byte in A while testing whether it needs an update.
//!
//! The original store and both paths stay in the trial. Forwarding over
//! the resulting CFG must independently prove every omitted load and store.
use super::{source, Analysis, Facts, Frame, Function, LineEffects, Program, Source};
use crate::machine::{Opcode, StateSet};
use std::collections::BTreeSet;

fn first_instruction(live: &Analysis, mut at: usize) -> usize {
    while live.effects.get(at).is_some_and(|e| e.opcode.is_none()) {
        at += 1;
    }
    at
}

fn index_load(test: &LineEffects, after: StateSet) -> Option<String> {
    if test.barrier || test.global_access || test.operand.contains([',', '(']) {
        return None;
    }
    let opcode = if !after.intersects(StateSet::X) {
        Opcode::Ldx
    } else if !after.intersects(StateSet::Y) {
        Opcode::Ldy
    } else {
        return None;
    };
    Some(format!("    {} {}", opcode.mnemonic(), test.operand))
}

fn negates(arm: &[LineEffects], slot: impl Fn(&LineEffects) -> Source, saved: usize) -> bool {
    let [sec, zero, sub, ..] = arm else {
        return false;
    };
    sec.opcode == Some(Opcode::Sec)
        && zero.opcode == Some(Opcode::Lda)
        && matches!(slot(zero), Source::Constant(0))
        && sub.opcode == Some(Opcode::Sbc)
        && !sub.barrier
        && matches!(slot(sub), Source::Byte(id) if id == saved)
}

pub(in super::super) fn guarded_values(
    lines: &[String],
    private: &BTreeSet<usize>,
    live: &Analysis,
    program: &Program,
    function: &Function,
    frame: &Frame,
) -> Option<Vec<String>> {
    use Opcode::*;
    let effects = &live.effects;
    if private.is_empty() || effects.iter().any(|e| !e.known) {
        return None;
    }
    let facts = Facts::new(program, function, frame);
    let mut trial = None;
    let slot = |e: &LineEffects| source(e, private, &facts);
    let mut incoming = None;
    for (at, triple) in effects.windows(3).enumerate() {
        let [save, test, branch] = triple else {
            unreachable!()
        };
        if save.opcode != Some(Sta)
            || !matches!(branch.opcode, Some(Beq | Bne | Bpl | Bmi))
            || live.live_out[at + 2].intersects(StateSet::A)
        {
            continue;
        }
        let Source::Byte(saved) = slot(save) else {
            continue;
        };
        let &[left, right] = live.successors[at + 2].as_slice() else {
            continue;
        };
        let reload = |i| {
            effects.get(first_instruction(live, i)).is_some_and(|e| {
                e.opcode == Some(Lda) && matches!(slot(e), Source::Byte(id) if id == saved)
            })
        };
        if test.opcode == Some(Lda) {
            // Both arms want A back immediately. Borrowing an index for
            // longer paths can instead displace an entire loop counter.
            if reload(left) && reload(right) {
                if let Some(load) = index_load(test, live.live_out[at + 2]) {
                    trial.get_or_insert_with(|| lines.to_vec())[at + 1] = load;
                }
            }
            continue;
        }
        // ORA #0 refreshes N even on function entry, where flags are
        // unspecified. An existing N/Z proof can remove it later.
        if test.opcode != Some(And)
            || !matches!(slot(test), Source::Constant(128))
            || live.live_out[at + 2].intersects(StateSet::N | StateSet::Z)
            || !(reload(left) || reload(right))
        {
            continue;
        }
        let jump = match branch.opcode {
            Some(Beq) => Bpl,
            Some(Bne) => Bmi,
            _ => continue,
        };
        let next = trial.get_or_insert_with(|| lines.to_vec());
        next[at + 1] = "    ora #0".into();
        next[at + 2] = format!("    {} {}", jump.mnemonic(), branch.operand);

        // On an exclusive arm, 0 - A and ~A + 1 agree on the result and
        // all four flags in binary mode. C is set only for 0, V only for 128.
        for start in [left, right] {
            let first = first_instruction(live, start);
            if !negates(&effects[first..], slot, saved) {
                continue;
            }
            let (counts, binary) =
                incoming.get_or_insert_with(|| (live.incoming_counts(), live.binary_arithmetic()));
            if *binary && counts[start..=first].iter().all(|&n| n == 1) {
                next[first] = "    eor #$ff".into();
                next[first + 1] = "    clc".into();
                next[first + 2] = "    adc #1".into();
            }
        }
    }
    trial
}
