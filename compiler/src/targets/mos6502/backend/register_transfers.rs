//! Select direct 6502 register and memory operations after register allocation.
//! Each replacement covers adjacent instructions, consumes only the original
//! inputs and preserves the order and number of observable memory accesses.
use super::super::register_constants::immediate;
use super::super::register_liveness::{Analysis, LineEffects};
use crate::machine::{Opcode, StateSet};

fn direct(effect: &LineEffects) -> bool {
    // LDX/Y and STX/Y cannot use the same indexed or indirect modes as A.
    !effect.barrier && !effect.operand.contains(',') && !effect.operand.starts_with('(')
}

fn round_trip(first: &LineEffects, last: &LineEffects) -> bool {
    use Opcode::*;
    matches!(
        (first.opcode, last.opcode),
        (Some(Tax), Some(Txa))
            | (Some(Txa), Some(Tax))
            | (Some(Tay), Some(Tya))
            | (Some(Tya), Some(Tay))
    )
}

fn operation(op: Opcode, arg: &LineEffects) -> String {
    format!("    {} {}", op.mnemonic(), arg.operand)
}

/// LDA and STA preserve carry. A memory shift uses the same carry input
/// and produces the same C/N/Z as the accumulator form. Its extra NMOS
/// write is unobservable only for a private, ordinary byte.
fn memory_shift(analysis: &Analysis, private: &impl Fn(&str) -> bool, at: usize) -> Option<String> {
    use Opcode::*;
    let [load, shift, store] = analysis.effects.get(at..at + 3)? else {
        return None;
    };
    if load.opcode != Some(Lda)
        || !matches!(shift.opcode, Some(Asl | Lsr | Rol | Ror))
        || !matches!(shift.operand.as_str(), "" | "a")
        || !store.known
        || store.opcode != Some(Sta)
        || load.operand != store.operand
        || analysis.live_out[at + 2].intersects(StateSet::A)
        || !private(&load.operand)
    {
        return None;
    }
    Some(operation(shift.opcode?, load))
}

pub(super) struct Output {
    pub lines: Vec<String>,
    pub bytes: usize,
    pub cycles: usize,
}

fn carry_and_load<'a>(
    first: &'a LineEffects,
    second: &'a LineEffects,
) -> Option<(Opcode, &'a LineEffects)> {
    use Opcode::*;
    match (first.opcode?, second.opcode?) {
        (carry @ (Sec | Clc), _) => Some((carry, second)),
        (_, carry @ (Sec | Clc)) => Some((carry, first)),
        _ => None,
    }
}

/// In binary mode INC/DEC give a private byte the same value and N/Z as
/// adding or subtracting one in A. The accumulator and C/V must be dead.
fn memory_step(analysis: &Analysis, private: &impl Fn(&str) -> bool, at: usize) -> Option<String> {
    use Opcode::*;
    let [first, second, arithmetic, store] = analysis.effects.get(at..at + 4)? else {
        return None;
    };
    let (carry, load) = carry_and_load(first, second)?;
    let step = match (carry, arithmetic.opcode?) {
        (Clc, Adc) => Inc,
        (Sec, Sbc) => Dec,
        _ => return None,
    };
    if load.opcode != Some(Lda)
        || immediate(&arithmetic.operand) != Some(1)
        || store.opcode != Some(Sta)
        || load.operand != store.operand
        || !private(&load.operand)
        || analysis.live_out[at + 3].intersects(StateSet::A | StateSet::C | StateSet::V)
    {
        return None;
    }
    Some(operation(step, load))
}

/// A promoted byte step may still take a round trip through A. In binary
/// mode the index instruction has the same wrapping result and N/Z. The
/// carry and overflow outputs of ADC/SBC must be unobservable.
fn index_step(analysis: &Analysis, at: usize) -> Option<(Opcode, Option<Opcode>)> {
    use Opcode::*;
    let [first, second, arithmetic, last] = analysis.effects.get(at..at + 4)? else {
        return None;
    };
    let (setup, load) = carry_and_load(first, second)?;
    let load = load.opcode?;
    let step = match (setup, load, arithmetic.opcode?, last.opcode?) {
        (Sec, Txa, Sbc, Tax) => Dex,
        (Sec, Tya, Sbc, Tay) => Dey,
        (Clc, Txa, Adc, Tax) => Inx,
        (Clc, Tya, Adc, Tay) => Iny,
        _ => return None,
    };
    let live = analysis.live_out[at + 3];
    if immediate(&arithmetic.operand) != Some(1) || live.intersects(StateSet::C | StateSet::V) {
        return None;
    }
    Some((step, live.intersects(StateSet::A).then_some(load)))
}

/// A fresh load supplies both A and N/Z. When Y dies here, use the
/// original X index directly instead of copying it via A.
fn copied_index(analysis: &Analysis, at: usize) -> Option<String> {
    use Opcode::*;
    let [a, b, load] = analysis.effects.get(at..at + 3)? else {
        return None;
    };
    if (a.opcode?, b.opcode?, load.opcode?) != (Txa, Tay, Lda)
        || analysis.live_out[at + 2].intersects(StateSet::Y)
    {
        return None;
    }
    load.indexed_by_x()
}

/// A byte load already tests zero and bit 7. Use the corresponding flag
/// when no successor observes the discarded comparison's other results.
/// Keep the load itself, including an indexed or volatile access.
fn flag_branch(analysis: &Analysis, i: usize) -> Option<String> {
    use Opcode::*;
    let [load, test, branch] = analysis.effects.get(i..i + 3)? else {
        return None;
    };
    if !branch.known {
        return None;
    }
    let live = analysis.live_out[i + 2];
    let nz = StateSet::N | StateSet::Z;
    let op = match (load.opcode?, test.opcode?) {
        (Lda | Txa | Tya, And)
            if !live.intersects(nz | StateSet::A) && immediate(&test.operand) == Some(128) =>
        {
            match branch.opcode? {
                Beq => Bpl,
                Bne => Bmi,
                _ => return None,
            }
        }
        (Lda | Txa | Tya, Cmp) | (Ldx, Cpx) | (Ldy, Cpy) if !live.intersects(nz | StateSet::C) => {
            match (immediate(&test.operand)?, branch.opcode?) {
                (1, Bcc) => Beq,
                (1, Bcs) => Bne,
                (128, Bcc) => Bpl,
                (128, Bcs) => Bmi,
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(operation(op, branch))
}

// Recover short register shuffles introduced while selecting the A/X word
// ABI. Only bypass a private frame read. Keep the store until dead-store
// elimination proves that no other use (including indirect addressing) needs it.
fn reload(
    lines: &[String],
    analysis: &Analysis,
    private: &impl Fn(&str) -> bool,
    i: usize,
) -> Option<(usize, Vec<String>, usize)> {
    use Opcode::*;
    let e = &analysis.effects;
    let nz = StateSet::N | StateSet::Z;
    let stored = |a: usize, b: usize| e[a].operand == e[b].operand && private(&e[a].operand);
    // Low byte parked in X, high byte calculated in A. Park the low byte
    // in Y instead so TAX can deliver the high byte directly to the caller.
    if e[i].opcode == Some(Tax) {
        let end = i + 5;
        if e.get(end)?.opcode == Some(Ldx)
            && !analysis.live_out[end].intersects(nz | StateSet::Y)
            && e[i + 1].opcode == Some(Lda)
            && direct(&e[i + 1])
            && matches!(e[i + 2].opcode, Some(Adc | Sbc | And | Ora | Eor))
            && direct(&e[i + 2])
            && e[i + 3].opcode == Some(Sta)
            && e[i + 4].opcode == Some(Txa)
            && stored(i + 3, end)
            && e[i..=end].iter().all(|op| op.known)
        {
            let mut new = vec!["    tay".to_string()];
            new.extend_from_slice(&lines[i + 1..i + 4]);
            new.extend(["    tax".to_string(), "    tya".to_string()]);
            return Some((6, new, 1));
        }
        return None;
    }
    let store = e[i].opcode?;
    if !matches!(store, Sta | Stx | Sty) {
        return None;
    }
    for last in [i + 1, i + 2] {
        let effect = e.get(last)?;
        if !effect.known || !stored(i, last) {
            continue;
        }
        let load = effect.opcode?;
        let flags_live = analysis.live_out[last].intersects(nz);
        // A middle load or transfer must preserve the new destination and
        // must neither depend on its old value nor consume the previous N/Z.
        if last == i + 2 {
            let mid = &e[i + 1];
            if flags_live
                || !matches!(load, Ldx | Ldy)
                || !matches!(mid.opcode, Some(Lda | Txa | Tya))
                || mid.reads.intersects(effect.writes)
                || mid.writes.intersects(effect.writes.without(nz))
            {
                continue;
            }
        }
        let op = match (store, load) {
            (Sta, Ldx) => Some(Tax),
            (Sta, Ldy) => Some(Tay),
            (Stx, Lda) => Some(Txa),
            (Sty, Lda) => Some(Tya),
            (Stx, Ldx) | (Sty, Ldy) if !flags_live => None,
            _ => continue,
        };
        let mut new = vec![lines[i].clone()];
        if let Some(op) = op {
            new.push(format!("    {}", op.mnemonic()));
        }
        new.extend_from_slice(&lines[i + 1..last]);
        return Some((last - i + 1, new, if op.is_some() { 1 } else { 2 }));
    }
    None
}

pub(super) fn optimize(
    lines: &[String],
    analysis: &Analysis,
    private: &impl Fn(&str) -> bool,
) -> Option<Output> {
    use Opcode::*;
    let effects = &analysis.effects;
    if lines.len() != effects.len() || analysis.live_out.len() != lines.len() {
        return None;
    }
    let mut out = Vec::new();
    let mut bytes = 0;
    let mut cycles = 0;
    let mut start = 0;
    let mut i = 0;
    let binary = analysis.binary_arithmetic();
    while i + 1 < lines.len() {
        let a = &effects[i];
        let b = &effects[i + 1];
        let live = analysis.live_out[i + 1];
        if !a.known || !b.known {
            i += 1;
            continue;
        }
        if let Some(line) = memory_shift(analysis, private, i) {
            out.extend_from_slice(&lines[start..i]);
            out.push(line);
            // Charge the smaller zero-page savings before frame placement.
            bytes += 3;
            cycles += 3;
            i += 3;
            start = i;
            continue;
        }
        if let Some(line) = memory_step(analysis, private, i).filter(|_| binary) {
            out.extend_from_slice(&lines[start..i]);
            out.push(line);
            // A zero-page load and store give the minimum possible savings.
            bytes += 5;
            cycles += 5;
            i += 4;
            start = i;
            continue;
        }
        if let Some((step, restore)) = index_step(analysis, i).filter(|_| binary) {
            out.extend_from_slice(&lines[start..i]);
            out.push(format!("    {}", step.mnemonic()));
            if let Some(load) = restore {
                out.push(format!("    {}", load.mnemonic()));
            }
            bytes += 4 - usize::from(restore.is_some());
            cycles += 6 - 2 * usize::from(restore.is_some());
            i += 4;
            start = i;
            continue;
        }
        if let Some(line) = copied_index(analysis, i) {
            out.extend_from_slice(&lines[start..i]);
            out.push(line);
            bytes += 2;
            cycles += 4;
            i += 3;
            start = i;
            continue;
        }
        if let Some((length, replacement, saved)) = reload(lines, analysis, private, i) {
            out.extend_from_slice(&lines[start..i]);
            out.extend(replacement);
            // Minimum savings even with a two-byte zero-page load.
            bytes += saved;
            cycles += 2 * saved - 1;
            i += length;
            start = i;
            continue;
        }
        let mut length = 2;
        let mut saved = 1;
        let mut saved_cycles = 2;
        let mut extra = None;
        if let Some(branch) = flag_branch(analysis, i) {
            out.extend_from_slice(&lines[start..=i]);
            out.push(branch);
            bytes += 2;
            cycles += 2;
            i += 3;
            start = i;
            continue;
        }
        let replacement = match (a.opcode, b.opcode) {
            // Round trips preserve the first transfer's N/Z exactly. The
            // first transfer may still supply a live index or branch flags.
            (Some(Tax | Tay | Txa | Tya), _) if round_trip(a, b) => lines[i].clone(),
            (Some(Tax | Tay | Txa | Tya), Some(Clc | Sec | Sta | Stx | Sty))
                if effects
                    .get(i + 2)
                    .is_some_and(|c| c.known && round_trip(a, c)) =>
            {
                // None of the intervening instructions touches A/X/Y or N/Z.
                length = 3;
                extra = Some(lines[i + 1].clone());
                lines[i].clone()
            }
            (Some(Ldx), Some(Txa)) if direct(a) && !live.intersects(StateSet::X) => {
                operation(Lda, a)
            }
            (Some(Ldy), Some(Tya)) if direct(a) && !live.intersects(StateSet::Y) => {
                operation(Lda, a)
            }
            (Some(Lda), Some(Tax | Tay)) if direct(a) && !live.intersects(StateSet::A) => {
                operation(if b.opcode == Some(Tax) { Ldx } else { Ldy }, a)
            }
            (Some(Txa | Tya), Some(Sta | Cmp))
                if direct(b)
                    && !live.intersects(StateSet::A)
                    && (b.opcode == Some(Cmp) || !live.intersects(StateSet::N | StateSet::Z)) =>
            {
                // CPX/CPY define exactly CMP's C/N/Z. STX/STY leave N/Z
                // untouched, so the transfer's flag result must be dead.
                let op = match (a.opcode, b.opcode) {
                    (Some(Txa), Some(Sta)) => Stx,
                    (Some(Tya), Some(Sta)) => Sty,
                    (Some(Txa), _) => Cpx,
                    _ => Cpy,
                };
                operation(op, b)
            }
            // Keep a store between the load and transfer, using the same
            // index register for both. No store can change status flags.
            (Some(Lda), Some(Sta))
                if direct(a)
                    && direct(b)
                    && effects
                        .get(i + 2)
                        .is_some_and(|c| c.known && matches!(c.opcode, Some(Tax | Tay)))
                    && !analysis.live_out[i + 2].intersects(StateSet::A) =>
            {
                let (load, store) = if effects[i + 2].opcode == Some(Tax) {
                    (Ldx, Stx)
                } else {
                    (Ldy, Sty)
                };
                length = 3;
                extra = Some(operation(store, b));
                operation(load, a)
            }
            (Some(Lda), Some(Cmp)) | (Some(Ldx), Some(Cpx)) | (Some(Ldy), Some(Cpy))
                if matches!(b.operand.as_str(), "#0" | "#$00" | "#$0")
                    && !live.intersects(StateSet::C) =>
            {
                saved = 2;
                lines[i].clone()
            }
            // LSR moves bit zero to carry. Only the branch may consume
            // the test when the shifted byte and C/N/Z differ afterwards.
            (Some(And), Some(Beq | Bne))
                if immediate(&a.operand) == Some(1)
                    && !live.intersects(StateSet::A | StateSet::C | StateSet::N | StateSet::Z) =>
            {
                extra = Some(operation(if b.opcode == Some(Beq) { Bcc } else { Bcs }, b));
                saved_cycles = 0;
                "    lsr a".into()
            }
            _ => {
                i += 1;
                continue;
            }
        };
        out.extend_from_slice(&lines[start..i]);
        out.push(replacement);
        out.extend(extra);
        bytes += saved;
        cycles += saved_cycles;
        i += length;
        start = i;
    }
    if bytes == 0 {
        return None;
    }
    out.extend_from_slice(&lines[start..]);
    Some(Output {
        lines: out,
        bytes,
        cycles,
    })
}

#[cfg(test)]
mod tests {
    use super::super::super::peephole;
    use super::super::super::register_liveness::analyze;
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn run(input: &str, live: StateSet) -> Option<Output> {
        run_with(input, live, &BTreeSet::new())
    }

    fn run_with(input: &str, live: StateSet, private: &BTreeSet<usize>) -> Option<Output> {
        let lines: Vec<String> = input.lines().map(str::to_owned).collect();
        let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), live);
        optimize(&lines, &analysis, &|arg| {
            peephole::offset(arg).is_some_and(|p| private.contains(&p))
        })
    }

    #[test]
    fn memory_shifts_keep_flags_and_require_a_private_byte_and_dead_accumulator() {
        let private = BTreeSet::from([1]);
        let flags = StateSet::C | StateSet::V | StateSet::N | StateSet::Z;
        for op in ["asl", "lsr", "rol", "ror"] {
            let input = format!("lda __eb_frames+1\n{op} a\nsta __eb_frames+1\nrts");
            let result = run_with(&input, flags, &private).unwrap();
            assert_eq!(
                result.lines.join("\n"),
                format!("    {op} __eb_frames+1\nrts")
            );
            assert!(run(&input, flags).is_none());
            assert!(run_with(&input, flags | StateSet::A, &private).is_none());
            for invalid in [
                input.replace("sta __eb_frames+1", "sta __eb_frames+0"),
                input.replace("__eb_frames+1", "device"),
                input.replace(" a\n", " __eb_frames+1\n"),
                input.replace("sta ", "entry:\nsta "),
                input.replace("rts", "bcs exit\ntax\nexit:\nrts"),
            ] {
                assert!(run_with(&invalid, flags, &private).is_none(), "{invalid}");
            }
        }
    }

    #[test]
    fn memory_steps_leave_the_branch_flags_and_require_dead_arithmetic_outputs() {
        use StateSet as S;
        let private = BTreeSet::from([1]);
        let flags = S::N | S::Z;
        let end = "sta __eb_frames+1\nbne done\nnop\ndone:\nrts";
        for (step, input) in [
            ("dec", "sec\nlda __eb_frames+1\nsbc #$01"),
            ("inc", "lda __eb_frames+1\nclc\nadc #$01"),
        ] {
            let body = format!("{input}\n{end}");
            let folded = run_with(&body, flags, &private).unwrap();
            assert_eq!(
                folded.lines.join("\n"),
                format!("    {step} __eb_frames+1\nbne done\nnop\ndone:\nrts"),
            );
            assert_eq!((folded.bytes, folded.cycles), (5, 5));
            assert!(run(&body, flags).is_none());
            for observed in [S::A, S::C, S::V] {
                assert!(run_with(&body, flags | observed, &private).is_none());
            }
            for invalid in [
                format!("sed\n{body}"),
                body.replace("#$01", "#$02"),
                body.replace("sta __eb_frames+1", "sta __eb_frames+2"),
                body.replace("sta ", "entry:\nsta "),
            ] {
                assert!(run_with(&invalid, flags, &private).is_none(), "{invalid}");
            }
        }
    }

    #[test]
    fn index_steps_preserve_live_results_and_require_binary_mode_and_dead_carry_and_overflow() {
        use StateSet as S;
        for (input, step, restore) in [
            ("sec\ntxa\nsbc #$01\ntax", "dex", "txa"),
            ("tya\nsec\nsbc #1\ntay", "dey", "tya"),
            ("txa\nclc\nadc #1\ntax", "inx", "txa"),
            ("clc\ntya\nadc #$01\ntay", "iny", "tya"),
        ] {
            let live = S::N | S::Z | S::X | S::Y;
            let body = format!("{input}\nrts");
            let folded = run(&body, live).unwrap();
            assert_eq!(folded.lines.join("\n"), format!("    {step}\nrts"));
            let kept = run(&body, live | S::A).unwrap();
            assert_eq!(
                kept.lines.join("\n"),
                format!("    {step}\n    {restore}\nrts")
            );
            for flag in [S::C, S::V] {
                assert!(run(&body, live | flag).is_none());
            }
            for prefix in ["sed", "plp", "unknown"] {
                assert!(run(&format!("{prefix}\n{body}"), live).is_none());
            }
        }
    }

    #[test]
    fn copied_index_requires_a_bounded_load_and_dead_y() {
        let body = "txa\ntay\nlda __eb_obj_data+3,y ; cc8b:global-load\nrts";
        let folded = run(body, StateSet::A).unwrap();
        assert_eq!(
            folded.lines[0],
            "    lda __eb_obj_data+3,x ; cc8b:global-load"
        );
        assert!(run(body, StateSet::A | StateSet::Y).is_none());
        for bad in [
            body.replace(" ; cc8b:global-load", ""),
            body.replace("lda __eb_obj_data+3,y", "lda (__eb_src),y"),
            body.replace("lda", "adc"),
        ] {
            assert!(run(&bad, StateSet::A).is_none());
        }
    }

    #[test]
    fn bit_and_threshold_branches_preserve_reads_and_live_results() {
        for (load, test, branch, replacement) in [
            ("lda (__eb_src),y", "and #$80", "beq", "bpl"),
            ("lda data,x", "and #128", "bne", "bmi"),
            ("txa", "cmp #1", "bcc", "beq"),
            ("ldx data", "cpx #$01", "bcs", "bne"),
            ("ldy data", "cpy #128", "bcc", "bpl"),
            ("lda data", "cmp #$80", "bcs", "bmi"),
            ("lda data", "and #1", "beq", "bcc"),
        ] {
            let source = format!("{load}\n{test}\n{branch} done\nnop\ndone:\nrts");
            let folded = run(&source, StateSet::EMPTY).unwrap();
            assert_eq!(folded.lines[0], load);
            assert!(folded.lines.contains(&format!("    {replacement} done")));
            let live = if test.starts_with("and") {
                StateSet::A
            } else {
                StateSet::C
            };
            // TXA/CMP can still become CPX. That preserves the original
            // comparison flags and must leave the original branch intact.
            for needed in [StateSet::N, StateSet::Z, live] {
                if let Some(out) = run(&source, needed) {
                    assert!(
                        out.lines
                            .iter()
                            .any(|line| line.trim() == format!("{branch} done")),
                        "{source} with {needed:?} became {:?}",
                        out.lines
                    );
                }
            }
        }
        assert!(run("and #1\nbne done\nnop\ndone:\nrts", StateSet::C).is_none());
    }

    #[test]
    fn frame_forwarding_keeps_stores_and_obeys_flags_and_index_uses() {
        let slots = BTreeSet::from([5]);
        let nz = StateSet::N | StateSet::Z;
        let run = |source: &str, live| {
            run_with(source, live, &slots).map(|v| {
                v.lines
                    .iter()
                    .map(|s| s.trim())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        };
        let swap = "tax\nlda hi\nadc #4\nsta __eb_frames+5\ntxa\nldx __eb_frames+5";
        assert_eq!(
            run(swap, StateSet::A | StateSet::X).unwrap(),
            "tay\nlda hi\nadc #4\nsta __eb_frames+5\ntax\ntya"
        );
        for live in [StateSet::Y, StateSet::N, StateSet::Z] {
            assert_eq!(run(swap, live), None);
        }
        let pair = "sta __eb_frames+5\ntya\nldx __eb_frames+5";
        assert_eq!(
            run(pair, StateSet::ALL.without(nz)).unwrap(),
            "sta __eb_frames+5\ntax\ntya"
        );
        assert_eq!(run(pair, nz), None);
        for invalid in [
            pair.replace("tya", "txa"),
            pair.replace("tya", "lda table,x"),
            pair.replace("+5", "+6"),
            pair.replace("__eb_frames+5", "port"),
            pair.replace("tya", "join:"),
            swap.replace("lda hi", "lda table,y"),
        ] {
            assert_eq!(run(&invalid, StateSet::EMPTY), None, "{invalid}");
        }
    }

    #[test]
    fn index_loads_stores_and_compares_preserve_order_and_live_flags() {
        for (before, after, dead) in [
            ("lda src\ntax", "ldx src", StateSet::A),
            ("lda #$80\ntay", "ldy #$80", StateSet::A),
            ("ldx src\ntxa", "lda src", StateSet::X),
            ("ldy #0\ntya", "lda #0", StateSet::Y),
            ("lda port\nsta port\ntax", "ldx port\nstx port", StateSet::A),
            ("lda src\nsta dst\ntay", "ldy src\nsty dst", StateSet::A),
            ("txa\ncmp #$ff", "cpx #$ff", StateSet::A),
            ("tya\ncmp port", "cpy port", StateSet::A),
            (
                "txa\nsta port",
                "stx port",
                StateSet::A | StateSet::N | StateSet::Z,
            ),
            (
                "tya\nsta port",
                "sty port",
                StateSet::A | StateSet::N | StateSet::Z,
            ),
        ] {
            let result = run(before, StateSet::ALL.without(dead)).unwrap();
            let text = result
                .lines
                .iter()
                .map(|s| s.trim())
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(text, after);
            assert_eq!((result.bytes, result.cycles), (1, 2));
            assert!(run(before, StateSet::ALL).is_none(), "{before}");
        }
    }

    #[test]
    fn round_trips_keep_the_first_transfer_and_preserve_status() {
        for (forward, back) in [
            ("tax", "txa"),
            ("tay", "tya"),
            ("txa", "tax"),
            ("tya", "tay"),
        ] {
            for middle in [
                "",
                "clc\n",
                "sec\n",
                "sta port\n",
                "stx slot\n",
                "sty slot\n",
            ] {
                let input = format!("{forward}\n{middle}{back}");
                let result = run(&input, StateSet::ALL).unwrap();
                assert_eq!(
                    result.lines.join("\n"),
                    input.strip_suffix(back).unwrap().trim_end()
                );
            }
        }
    }

    #[test]
    fn compare_zero_only_when_load_already_provides_nz_and_carry_is_dead() {
        for input in ["lda port\ncmp #$00", "ldx src\ncpx #0", "ldy src\ncpy #$0"] {
            let result = run(input, StateSet::ALL.without(StateSet::C)).unwrap();
            assert_eq!((result.bytes, result.cycles), (2, 2));
            assert_eq!(result.lines.len(), 1);
            assert!(run(input, StateSet::C).is_none());
        }
        for input in [
            "lda src\ncmp #1",
            "ldx src\ncpy #0",
            "lda src\ncmp #0\nbeq done\nrol a\ndone:\nrts",
            "tya\nsta port\nbmi done\ndone:\nrts",
            "txa\nsta port\nbeq done\ndone:\nrts",
            "lda src\ntax\nbne done\nsta port\ndone:\nrts",
            "lda src\ntax\njsr unknown",
        ] {
            assert!(run(input, StateSet::EMPTY).is_none(), "{input}");
        }
    }

    #[test]
    fn no_indexed_indirect_or_cross_block_rewrites() {
        for input in [
            "lda src,x\ntax",
            "lda (ptr),y\ntay",
            "ldx src,y\ntxa",
            "txa\nsta dst,x",
            "tya\nsta (ptr),y",
            "tya\ncmp src,x",
            "lda src\nsta dst,y\ntax",
            "tax\nentry:\ntxa",
            "tax\ninx\ntxa",
            "tax\ncmp #1\ntxa",
            "tax\nlda other\ntxa",
            "tax\ntya",
        ] {
            assert!(run(input, StateSet::EMPTY).is_none(), "{input}");
        }
    }
}
