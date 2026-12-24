//! Select direct 6502 register and memory operations after register allocation.
//! Each replacement covers adjacent instructions, consumes only the original
//! inputs and preserves the order and number of observable memory accesses.
use super::super::register_constants::immediate;
use super::super::register_liveness::{Analysis, LineEffects};
use crate::machine::{Opcode, StateSet};
use std::ops::Range;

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

/// An unsigned high byte plus carry can go straight into the result
/// register. Preserve A (the low byte) throughout. Both INX and INY
/// wrap just like a binary ADC, including at $ff. No status output of
/// the addition or final transfer may be observed.
fn carry_step(analysis: &Analysis, at: usize) -> Option<(String, Opcode)> {
    use Opcode::*;
    let [save, load, add, result, restore] = analysis.effects.get(at..at + 5)? else {
        return None;
    };
    let (temporary, dest, step) = match (save.opcode?, result.opcode?, restore.opcode?) {
        (Tay, Tax, Tya) => (StateSet::Y, Ldx, Inx),
        (Tax, Tay, Txa) => (StateSet::X, Ldy, Iny),
        _ => return None,
    };
    if load.opcode != Some(Lda)
        || add.opcode != Some(Adc)
        || analysis.live_out[at + 4]
            .intersects(temporary | StateSet::N | StateSet::Z | StateSet::C | StateSet::V)
    {
        return None;
    }
    let high = if immediate(&load.operand) == Some(0) {
        add
    } else if immediate(&add.operand) == Some(0) {
        load
    } else {
        return None;
    };
    high.plain_operand().then(|| (operation(dest, high), step))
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

/// In binary mode INC/DEC give a private byte the same value and N/Z as
/// adding or subtracting one in A. The accumulator and C/V must be dead.
fn memory_step(analysis: &Analysis, private: &impl Fn(&str) -> bool, at: usize) -> Option<String> {
    use Opcode::*;
    let [first, second, arithmetic, store] = analysis.effects.get(at..at + 4)? else {
        return None;
    };
    let (carry, load) = match (first.opcode?, second.opcode?) {
        (carry @ (Sec | Clc), Lda) => (carry, second),
        (Lda, carry @ (Sec | Clc)) => (carry, first),
        _ => return None,
    };
    let step = match (carry, arithmetic.opcode?) {
        (Clc, Adc) => Inc,
        (Sec, Sbc) => Dec,
        _ => return None,
    };
    if immediate(&arithmetic.operand) != Some(1)
        || store.opcode != Some(Sta)
        || load.operand != store.operand
        || !private(&load.operand)
        || analysis.live_out[at + 3].intersects(StateSet::A | StateSet::C | StateSet::V)
    {
        return None;
    }
    Some(operation(step, load))
}

struct IndexStep {
    replaced: Range<usize>,
    opcode: Opcode,
    count: usize,
    transfers: [Option<Opcode>; 2],
}

/// A promoted byte step may still take a round trip through A. In binary
/// mode the index instruction has the same wrapping result and N/Z. The
/// carry and overflow outputs of ADC/SBC must be unobservable.
fn index_step(analysis: &Analysis, at: usize) -> Option<IndexStep> {
    use Opcode::*;
    let effects = &analysis.effects;
    let [first, second] = effects.get(at..at + 2)? else {
        return None;
    };
    let (load, setup, mut replaced) = match (first.opcode?, second.opcode?) {
        (setup @ (Sec | Clc), load @ (Txa | Tya)) | (load @ (Txa | Tya), setup @ (Sec | Clc)) => {
            (load, setup, at..at + 4)
        }
        // A loop guard may consume the flags of TXA/TYA before the step.
        // Keep that transfer and branch. Only their fallthrough can reach
        // the arithmetic, so A still equals the same index on this path.
        (load @ (Txa | Tya), Beq | Bne)
            if effects.get(at + 2)?.opcode.is_none() && analysis.incoming_counts()[at + 2] == 1 =>
        {
            (load, effects.get(at + 3)?.opcode?, at + 3..at + 6)
        }
        _ => return None,
    };
    let [arithmetic, last] = effects.get(replaced.end - 2..replaced.end)? else {
        return None;
    };
    let (step, target) = match (setup, load, arithmetic.opcode?) {
        (Sec, Txa, Sbc) => (Dex, Tax),
        (Sec, Tya, Sbc) => (Dey, Tay),
        (Clc, Txa, Adc) => (Inx, Tax),
        (Clc, Tya, Adc) => (Iny, Tay),
        _ => return None,
    };
    // Allocation can copy the updated byte to both indices in either
    // order. If the other index comes first, consume the pair together.
    // DEX / TXA / TAY then defines exactly the same A, X, Y, N and Z.
    let other = match last.opcode? {
        op if op == target => None,
        op @ (Tax | Tay) if effects.get(replaced.end)?.opcode == Some(target) => {
            replaced.end += 1;
            Some(op)
        }
        _ => return None,
    };
    let live = analysis.live_out[replaced.end - 1];
    if live.intersects(StateSet::C | StateSet::V) {
        return None;
    }
    let restore = (other.is_some() || live.intersects(StateSet::A)).then_some(load);
    // Addition and subtraction are modulo 256. A small negative literal
    // is cheaper as steps in the other direction. Charge every transfer
    // and accept a tie in cycles only when at least one byte is saved.
    let delta = immediate(&arithmetic.operand)? as i8;
    let count = usize::from(delta.unsigned_abs());
    if count == 0
        || count + usize::from(restore.is_some()) + usize::from(other.is_some()) > replaced.len()
    {
        return None;
    }
    let opcode = if delta >= 0 {
        step
    } else {
        match step {
            Dex => Inx,
            Inx => Dex,
            Dey => Iny,
            Iny => Dey,
            _ => unreachable!(),
        }
    };
    Some(IndexStep {
        replaced,
        opcode,
        count,
        transfers: [restore, other],
    })
}

/// When TXA/TAY only copies an index, keep the whole run in X. Reject
/// readers of the transferred accumulator or flags, even before the first
/// indexed instruction. Retain every data access, in order.
fn copied_index(analysis: &Analysis, at: usize) -> Option<Vec<(usize, Option<String>)>> {
    let [a, b] = analysis.effects.get(at..at + 2)? else {
        return None;
    };
    if (a.opcode?, b.opcode?) != (Opcode::Txa, Opcode::Tay)
        || analysis.live_out[at + 1].intersects(StateSet::A | StateSet::N | StateSet::Z)
        || !analysis.live_out[at + 1].intersects(StateSet::Y)
    {
        return None;
    }
    let counts = analysis.incoming_counts();
    analysis.index_uses_in_x(at + 1, |next| counts[next] == 1)
}

/// A register result already tests zero and bit 7. Preserve the producer
/// and any intervening stores verbatim. Keep this a single rewrite so an
/// earlier edit cannot remove the instruction supplying N and Z.
fn flag_branch(analysis: &Analysis, i: usize, binary: bool) -> Option<(usize, String)> {
    use Opcode::*;
    let effects = &analysis.effects;
    let flags = effects[i].result_flags(binary);
    if flags == StateSet::EMPTY {
        return None;
    }
    let mut at = i + 1;
    while matches!(effects.get(at)?.opcode, Some(Sta | Stx | Sty)) {
        at += 1;
    }
    let test = effects.get(at)?;
    let branch = effects.get(at + 1)?;
    if !test.known || !branch.known {
        return None;
    }
    let register = match test.opcode? {
        And | Cmp => StateSet::A,
        Cpx => StateSet::X,
        Cpy => StateSet::Y,
        _ => return None,
    };
    let live = analysis.live_out[at + 1];
    if !flags.intersects(register) || live.intersects(StateSet::N | StateSet::Z) {
        return None;
    }
    let op = match test.opcode? {
        And if !live.intersects(StateSet::A) && immediate(&test.operand) == Some(128) => {
            match branch.opcode? {
                Beq => Bpl,
                Bne => Bmi,
                _ => return None,
            }
        }
        Cmp | Cpx | Cpy if !live.intersects(StateSet::C) => {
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
    Some((at, operation(op, branch)))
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
            && e[i + 1].plain_operand()
            && matches!(e[i + 2].opcode, Some(Adc | Sbc | And | Ora | Eor))
            && e[i + 2].plain_operand()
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
    let mut serial = None;
    while i + 1 < lines.len() {
        let a = &effects[i];
        let b = &effects[i + 1];
        let live = analysis.live_out[i + 1];
        if !a.known || !b.known {
            i += 1;
            continue;
        }
        if binary && matches!(a.opcode, Some(Tax | Tay)) && b.opcode == Some(Lda) {
            if let Some((load, step)) = carry_step(analysis, i) {
                let name = lines[0].strip_prefix("__eb_fn_")?.strip_suffix(':')?;
                let prefix = format!("{name}__internal");
                let next = serial.get_or_insert_with(|| {
                    lines
                        .iter()
                        .filter_map(|s| {
                            s.strip_prefix(&prefix)?
                                .strip_suffix(':')?
                                .parse::<usize>()
                                .ok()
                        })
                        .max()
                        .unwrap_or(0)
                });
                *next = next.checked_add(1)?;
                let done = format!("{prefix}{next}");
                out.extend_from_slice(&lines[start..i]);
                out.extend([
                    load,
                    format!("    bcc {done}"),
                    format!("    {}", step.mnemonic()),
                    format!("{done}:"),
                ]);
                // A taken branch across a page and the increment path
                // each cost at most four cycles after the load.
                bytes += 2;
                cycles += 4;
                i += 5;
                start = i;
                continue;
            }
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
        if let Some(step) = index_step(analysis, i).filter(|_| binary) {
            out.extend_from_slice(&lines[start..step.replaced.start]);
            for _ in 0..step.count {
                out.push(format!("    {}", step.opcode.mnemonic()));
            }
            let mut saved = step.replaced.len() - step.count;
            for transfer in step.transfers.into_iter().flatten() {
                out.push(format!("    {}", transfer.mnemonic()));
                saved -= 1;
            }
            // The old immediate operand accounts for one additional byte.
            bytes += saved + 1;
            cycles += 2 * saved;
            i = step.replaced.end;
            start = i;
            continue;
        }
        if let Some(uses) = copied_index(analysis, i) {
            out.extend_from_slice(&lines[start..i]);
            bytes += 2;
            cycles += 4;
            i += 2 + uses.len();
            out.extend(
                uses.into_iter()
                    .map(|(at, line)| line.unwrap_or_else(|| lines[at].clone())),
            );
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
        if let Some((test, branch)) = flag_branch(analysis, i, binary) {
            out.extend_from_slice(&lines[start..test]);
            out.push(branch);
            bytes += 2;
            cycles += 2;
            i = test + 2;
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
            (Some(Ldx), Some(Txa)) if a.plain_operand() && !live.intersects(StateSet::X) => {
                operation(Lda, a)
            }
            (Some(Ldy), Some(Tya)) if a.plain_operand() && !live.intersects(StateSet::Y) => {
                operation(Lda, a)
            }
            (Some(Lda), Some(Tax | Tay)) if a.plain_operand() && !live.intersects(StateSet::A) => {
                operation(if b.opcode == Some(Tax) { Ldx } else { Ldy }, a)
            }
            // Only the opposite index has a native load. The bounded access
            // stays within the same object even if the linker selects ZP,Y.
            // Both forms set N/Z from the byte read and leave carry alone.
            (Some(Lda), Some(transfer @ (Tax | Tay)))
                if a.global_access
                    && a.operand.starts_with("__eb_obj_")
                    && a.operand
                        .ends_with(if transfer == Tax { ",y" } else { ",x" })
                    && !live.intersects(StateSet::A) =>
            {
                let op = if transfer == Tax { Ldx } else { Ldy };
                format!("{} ; cc8b:global-load", operation(op, a))
            }
            (Some(Txa | Tya), Some(Sta | Cmp))
                if b.plain_operand()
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
                if a.plain_operand()
                    && b.plain_operand()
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
    fn high_byte_carry_needs_binary_arithmetic_and_dead_flags_and_temporary() {
        let input = "__eb_fn_get:\nget__internal8:\ntay\nlda #0\nadc #>(table+6)\ntax\ntya\nrts";
        let pair = StateSet::A | StateSet::X;
        let folded = run(input, pair).unwrap();
        assert_eq!(folded.lines.join("\n"), "__eb_fn_get:\nget__internal8:\n    ldx #>(table+6)\n    bcc get__internal9\n    inx\nget__internal9:\nrts");
        assert_eq!((folded.bytes, folded.cycles), (2, 4));
        let other = "__eb_fn_get:\ntax\nlda high\nadc #$00\ntay\ntxa\nrts";
        let folded = run(other, StateSet::A | StateSet::Y).unwrap();
        assert!(folded
            .lines
            .join("\n")
            .contains("ldy high\n    bcc get__internal1\n    iny"));
        for state in [
            StateSet::N,
            StateSet::Z,
            StateSet::C,
            StateSet::V,
            StateSet::Y,
        ] {
            assert!(run(input, pair | state).is_none());
        }
        for bad in [
            input.replace("tay", "sed\ntay"),
            input.replace("lda #0", "lda #1"),
            input.replace("adc", "sbc"),
            input.replace("adc", "other:\nadc"),
            input.replace("#>(table+6)", "(ptr),y"),
            input.replace("#>(table+6)", "table,x"),
        ] {
            assert!(
                !run(&bad, pair).is_some_and(|r| r.lines.iter().any(|s| s.contains("bcc"))),
                "{bad}"
            );
        }
    }

    #[test]
    fn indexed_load_targets_only_the_other_register_with_a_bounded_read() {
        let live = StateSet::ALL.without(StateSet::A);
        for (index, transfer, op, invalid) in
            [("y", "tax", "ldx", "tay"), ("x", "tay", "ldy", "tax")]
        {
            let read = format!("__eb_obj_items+1,{index} ; cc8b:global-load");
            let code = format!("lda {read}\n{transfer}\nrts");
            let result = run(&code, live).unwrap();
            assert_eq!(result.lines.join("\n"), format!("    {op} {read}\nrts"));
            assert!(run(&code, StateSet::ALL).is_none());
            assert!(run(&code.replace(transfer, invalid), live).is_none());
            assert!(run(&code.replace(" ; cc8b:global-load", ""), live).is_none());
        }
        assert!(run("lda (__eb_src),y ; cc8b:global-load\ntax\nrts", live).is_none());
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
    fn short_index_strides_charge_every_step_and_transfer() {
        let live = StateSet::X | StateSet::Y | StateSet::N | StateSet::Z;
        for (source, expected, count) in [
            ("clc\ntya\nadc #3\ntay", "iny", 3),
            ("txa\nclc\nadc #$fe\ntax", "dex", 2),
            ("sec\ntya\nsbc #4\ntay", "dey", 4),
            ("sec\ntxa\nsbc #255\ntax", "inx", 1),
        ] {
            let text = format!("{source}\nrts");
            let folded = run(&text, live).unwrap();
            assert_eq!(
                folded.lines.join("\n"),
                format!("{}rts", format!("    {expected}\n").repeat(count))
            );
            assert!(run(&text, live | StateSet::C).is_none());
            assert!(run(&text, live | StateSet::V).is_none());
            assert_eq!(run(&text, live | StateSet::A).is_some(), count < 4);
        }
        for amount in [0, 5, 128, 251] {
            assert!(run(&format!("clc\ntya\nadc #{amount}\ntay\nrts"), live).is_none());
        }
    }

    #[test]
    fn double_transfers_preserve_both_indices_and_the_branch_exit() {
        use StateSet as S;
        let live = S::A | S::X | S::Y | S::N | S::Z;
        for (load, step, update, pair, copy) in [
            ("txa", "sec\nsbc #1", "dex", "tay\ntax", "tay"),
            ("tya", "clc\nadc #1", "iny", "tax\ntay", "tax"),
        ] {
            let body = format!("{load}\nbeq done\nbody:\n{step}\n{pair}\ndone:\nrts");
            let out = run(&body, live).unwrap();
            assert_eq!(
                out.lines.join("\n"),
                format!(
                    "{load}\nbeq done\nbody:\n    {update}\n    {load}\n    {copy}\ndone:\nrts"
                )
            );
            assert_eq!((out.bytes, out.cycles), (2, 2));
            for flag in [S::C, S::V] {
                assert!(run(&body, live | flag).is_none());
            }
            for interrupted in [format!("{copy}\n{copy}"), pair.replace('\n', "\nentry:\n")] {
                assert!(run(&body.replace(pair, &interrupted), live).is_none());
            }
        }
    }

    #[test]
    fn guarded_index_steps_require_exclusive_fallthrough() {
        use StateSet as S;
        let scan = "txa\nbeq done\nbody:\nsec\nsbc #1\ntax\ndone:\nrts";
        let dead = run(scan, S::X).unwrap();
        assert_eq!(
            dead.lines.join("\n"),
            "txa\nbeq done\nbody:\n    dex\ndone:\nrts"
        );
        assert_eq!((dead.bytes, dead.cycles), (3, 4));
        let forward = "tya\nbne done\nbody:\nclc\nadc #1\ntay\ndone:\nrts";
        let live = run(forward, S::A | S::Y).unwrap();
        assert_eq!(
            live.lines.join("\n"),
            "tya\nbne done\nbody:\n    iny\n    tya\ndone:\nrts"
        );
        assert_eq!((live.bytes, live.cycles), (2, 2));
        for extra in ["bcc body", "sed", "plp"] {
            assert!(run(&format!("{extra}\n{scan}"), S::X).is_none());
        }
        assert!(run(scan, S::C).is_none());
        assert!(run(scan, S::V).is_none());
        assert!(run(&scan.replace("tax", "tay"), S::Y).is_none());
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
    fn retarget_every_indexed_use_or_keep_the_original_copy() {
        let body = "txa\ntay\nlda __eb_obj_a,y ; cc8b:global-load\nclc\nadc __eb_obj_b,y ; cc8b:global-load\nsta __eb_obj_a,y ; cc8b:global-store\nrts";
        let result = run(body, StateSet::A | StateSet::C).unwrap();
        assert_eq!(
            result.lines.join("\n").replace("    ", ""),
            body.strip_prefix("txa\ntay\n").unwrap().replace(",y", ",x")
        );
        for instruction in [
            "inx",
            "dey",
            "cpy #1",
            "jsr other",
            "sta (ptr),y",
            "label:",
            "beq done",
        ] {
            let trial = body
                .replace("clc", instruction)
                .replace("rts", "done:\nrts");
            assert!(run(&trial, StateSet::A).is_none(), "{trial}");
        }
        for observer in ["sta value", "bne done", "php"] {
            let trial = body
                .replace("tay\n", &format!("tay\n{observer}\n"))
                .replace("rts", "done:\nrts");
            assert!(run(&trial, StateSet::A).is_none(), "{trial}");
        }
        assert!(run(body, StateSet::Y).is_none());
        assert!(run(&body.replace(" ; cc8b:global-store", ""), StateSet::A).is_none());
    }

    #[test]
    fn sign_and_zero_tests_keep_stores_and_require_the_right_flag_source() {
        for (source, test, replacement) in [
            ("lda value\nsta port", "and #128\nbne", "bmi"),
            ("tax\nsta port\nstx mirror", "cpx #1\nbcc", "beq"),
            ("iny\nsty port", "cpy #128\nbcs", "bmi"),
            ("eor mask\nsta port", "cmp #1\nbcs", "bne"),
            ("adc #1\nsta port", "and #128\nbeq", "bpl"),
        ] {
            let body = format!("{source}\n{test} done\nnop\ndone:\nrts");
            let result = run(&body, StateSet::EMPTY).unwrap();
            assert_eq!(
                result.lines.join("\n"),
                body.replace(test, &format!("    {replacement}"))
            );
        }
        for producer in [
            "sta value",
            "sed\nadc #1",
            "plp\nsbc #1",
            "lda value\nbit port",
            "lda value\nlabel:",
            "lda value\nldx index",
            "lda value\njsr other",
        ] {
            let body = format!("{producer}\nsta port\nand #128\nbne done\nnop\ndone:\nrts");
            assert!(run(&body, StateSet::EMPTY).is_none(), "{body}");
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
