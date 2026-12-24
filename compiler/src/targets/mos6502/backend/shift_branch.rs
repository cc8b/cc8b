//! Reuse a carry across a branch or replace the branch with an ADC.
use super::{
    finish,
    register_constants::immediate,
    register_liveness::{Analysis, LineEffects},
};
use crate::machine::{Opcode, StateSet};

struct Arm {
    source: usize,
    destination: usize,
    shift: Opcode,
    adjustment: Option<usize>,
    store: usize,
    end: usize,
    join: usize,
    in_memory: bool,
}

impl Arm {
    fn find(
        live: &Analysis,
        incoming: &[usize],
        start: usize,
        input_in_a: Option<usize>,
        private_byte: &impl Fn(&str) -> Option<usize>,
    ) -> Option<Self> {
        use Opcode::*;
        let e = &live.effects;
        let mut at = start;
        while e.get(at)?.opcode.is_none() && incoming[at] == 1 {
            at += 1;
        }
        let (operation, source) = if e.get(at)?.opcode == Some(Lda) {
            (at + 1, Some(private_byte(&e[at].operand)?))
        } else {
            (at, input_in_a)
        };
        let shift = e.get(operation)?.opcode?;
        if !matches!(shift, Asl | Lsr) {
            return None;
        }
        let (source, destination, adjustment, store, in_memory) =
            if matches!(e[operation].operand.as_str(), "" | "a") {
                let source = source?;
                let adjustment = e
                    .get(operation + 1)
                    .filter(|op| {
                        matches!(op.opcode, Some(And | Ora | Eor))
                            && immediate(&op.operand).is_some()
                    })
                    .map(|_| operation + 1);
                let store = operation + 1 + usize::from(adjustment.is_some());
                if e.get(store)?.opcode != Some(Sta) {
                    return None;
                }
                (
                    source,
                    private_byte(&e[store].operand)?,
                    adjustment,
                    store,
                    false,
                )
            } else if operation == at {
                let source = private_byte(&e[at].operand)?;
                (source, source, None, at, true)
            } else {
                return None;
            };
        let tail = store + 1;
        let (end, join) = if e.get(tail)?.opcode == Some(Jmp) {
            let [target] = *live.successors[tail].as_slice() else {
                return None;
            };
            (tail + 1, target)
        } else {
            (tail, tail)
        };
        incoming[start..end]
            .iter()
            .all(|&n| n == 1)
            .then_some(Self {
                source,
                destination,
                shift,
                adjustment,
                store,
                end,
                join,
                in_memory,
            })
    }
}

/// A carry-controlled increment and an in-place addition are one ADC
/// chain. The result and final N/Z agree modulo the destination width.
/// A prior wrap of the increment can change C or V, so both must be dead.
fn carried_add(
    live: &Analysis,
    private_byte: &impl Fn(&str) -> Option<usize>,
    branch: usize,
) -> Option<usize> {
    use Opcode::*;
    let e = &live.effects;
    let &[_, skip] = live.successors[branch].as_slice() else {
        return None;
    };
    let after_labels = |at: usize| (at..e.len()).find(|&i| e[i].opcode.is_some());
    let low = after_labels(branch + 1)?;
    if e[low].opcode != Some(Inc) || !live.binary_arithmetic() {
        return None;
    }
    let lo = private_byte(&e[low].operand)?;
    let (hi, done, end) = if e.get(low + 1)?.opcode == Some(Bne) {
        let &[_, done] = live.successors[low + 1].as_slice() else {
            return None;
        };
        let upper = e.get(low + 2)?;
        let hi = private_byte(&upper.operand)?;
        if upper.opcode != Some(Inc) || lo == hi {
            return None;
        }
        (Some(hi), Some(done), low + 3)
    } else {
        (None, None, low + 1)
    };
    let clear = after_labels(end)?;
    let join = end..=clear;
    if e[clear].opcode != Some(Clc)
        || !join.contains(&skip)
        || done.is_some_and(|i| !join.contains(&i))
    {
        return None;
    }
    // The only extra entries are the two branches being removed.
    let start = clear + 1;
    let mut at = start;
    for target in [Some(lo), hi].into_iter().flatten() {
        let [load, add, store] = e.get(at..at + 3)? else {
            return None;
        };
        if (load.opcode, add.opcode, store.opcode) != (Some(Lda), Some(Adc), Some(Sta))
            || private_byte(&load.operand)? != target
            || private_byte(&store.operand)? != target
        {
            return None;
        }
        if immediate(&add.operand).is_none() {
            let rhs = private_byte(&add.operand)?;
            if rhs == lo || Some(rhs) == hi {
                return None;
            }
        }
        at += 3;
    }
    let incoming = live.incoming_counts();
    if (branch + 1..at)
        .any(|i| incoming[i] != 1 + usize::from(i == skip) + usize::from(Some(i) == done))
        || live.live_out[at - 1].intersects(StateSet::C | StateSet::V)
    {
        return None;
    }
    Some(start)
}

pub(super) fn optimize(
    lines: &[String],
    live: &Analysis,
    private_byte: &impl Fn(&str) -> Option<usize>,
    pointer: &impl Fn(&LineEffects) -> Option<usize>,
) -> Option<Vec<String>> {
    use Opcode::*;
    if !live.all_known() {
        return None;
    }
    let incoming = live.incoming_counts();
    let e = &live.effects;
    let mut out = Vec::new();
    let mut next = 0;
    for branch in 2..lines.len() {
        if branch < next {
            continue;
        }
        let (probe, shift, taken_when_set) = match e[branch].opcode {
            Some(Bcc) => {
                if let Some(start) = carried_add(live, private_byte, branch) {
                    out.extend_from_slice(&lines[next..branch]);
                    next = start;
                }
                continue;
            }
            Some(Beq | Bne) if e[branch - 1].opcode == Some(And) => {
                let shift = match immediate(&e[branch - 1].operand) {
                    Some(128) => Asl,
                    Some(1) => Lsr,
                    _ => continue,
                };
                (branch - 1, shift, e[branch].opcode == Some(Bne))
            }
            Some(Beq | Bne) => {
                if let Some((keep, shifts)) = saved_bit(live, incoming, private_byte, next, branch)
                {
                    let opcode = if e[branch].opcode == Some(Bne) {
                        "bcs"
                    } else {
                        "bcc"
                    };
                    out.extend_from_slice(&lines[next..keep]);
                    out.extend_from_slice(&lines[shifts.end..branch - 1]);
                    out.extend_from_slice(&lines[shifts]);
                    out.push(format!("    {opcode} {}", e[branch].operand));
                    next = branch + 1;
                }
                continue;
            }
            Some(Bmi | Bpl) => (branch, Asl, e[branch].opcode == Some(Bmi)),
            _ => continue,
        };
        // The load or store immediately before the mask establishes A's
        // identity. Neither an intervening label nor a second entry is safe.
        let seed = &e[probe - 1];
        if probe < next
            || incoming[probe..=branch].iter().any(|&n| n != 1)
            || !matches!(seed.opcode, Some(Lda | Sta))
        {
            continue;
        }
        let Some(source) = private_byte(&seed.operand) else {
            continue;
        };
        if probe == branch && seed.opcode == Some(Sta) {
            let producer = &e[branch - 2];
            if incoming[branch - 1] != 1
                || !(StateSet::A | StateSet::N | StateSet::Z)
                    .without(producer.writes)
                    .is_empty()
                || !matches!(
                    producer.opcode,
                    Some(Lda | And | Ora | Eor | Txa | Tya | Pla | Asl | Lsr | Rol | Ror)
                )
            {
                continue;
            }
        }
        // The masked branch can select a value and shift once after the join.
        // Try this only on a fresh load, before looking for two shifting arms.
        if probe < branch && probe > next && seed.opcode == Some(Lda) {
            if let Some(choice) = selected_bit(live, incoming, probe - 1, private_byte, pointer) {
                out.extend_from_slice(&lines[next..probe - 1]);
                out.push(lines[choice.shift].clone());
                out.push(format!("    lda #{}", choice.default));
                out.push(format!("    {} {}", choice.test, e[branch].operand));
                out.extend_from_slice(&lines[branch + 1..choice.other_end]);
                out.push(lines[choice.taken].clone());
                out.extend_from_slice(&lines[choice.tail..choice.shift]);
                next = choice.shift + 1;
                continue;
            }
        }
        let input_in_a = (probe == branch).then_some(source);
        let [fallthrough, taken] = *live.successors[branch].as_slice() else {
            continue;
        };
        if fallthrough != branch + 1 || taken <= fallthrough {
            continue;
        }
        let Some(first) = Arm::find(live, incoming, fallthrough, input_in_a, private_byte) else {
            continue;
        };
        let Some(second) = Arm::find(live, incoming, taken, input_in_a, private_byte) else {
            continue;
        };
        if first.end != taken
            || first.join != second.join
            || second.end != second.join
            || first.source != source
            || second.source != source
            || first.destination != second.destination
            || first.shift != shift
            || second.shift != shift
            || (first.in_memory || second.in_memory)
                && live.live_in[second.join].intersects(StateSet::A)
        {
            continue;
        }
        let (adjustment, adjust_when_set) = match (first.adjustment, second.adjustment) {
            (Some(at), None) => (at, !taken_when_set),
            (None, Some(at)) => (at, taken_when_set),
            _ => continue,
        };
        // The taken arm's label had exactly one incoming edge. Reuse it as
        // the carry branch target and publish the result on both paths.
        let target = &e[branch].operand;
        let opcode = if adjust_when_set { "bcc" } else { "bcs" };
        out.extend_from_slice(&lines[next..probe]);
        out.push(format!("    {} a", shift.mnemonic()));
        out.push(format!("    {opcode} {target}"));
        out.push(lines[adjustment].clone());
        out.push(format!("{target}:"));
        let store = if first.in_memory {
            second.store
        } else {
            first.store
        };
        out.push(lines[store].clone());
        next = second.join;
    }
    if next == 0 {
        return None;
    }
    out.extend_from_slice(&lines[next..]);
    finish::branches_fit(&out.join("\n")).then_some(out)
}

struct Choice {
    shift: usize,
    test: &'static str,
    default: u8,
    other_end: usize,
    taken: usize,
    tail: usize,
}

/// In `(bits & mask) ? value : 0` followed by `bits <<= 1`, a memory
/// shift both updates the private byte and supplies carry for the choice.
/// The skipped load used to leave A equal to the masked bit. Recreate
/// that value explicitly, preserving the other arm and any output store.
/// LDA and STA preserve carry. Only the shift's N and Z must be dead.
fn selected_bit(
    live: &Analysis,
    incoming: &[usize],
    start: usize,
    private_byte: &impl Fn(&str) -> Option<usize>,
    pointer: &impl Fn(&LineEffects) -> Option<usize>,
) -> Option<Choice> {
    use Opcode::*;
    let e = &live.effects;
    let branch = start + 2;
    let source = private_byte(&e[start].operand)?;
    let mask = immediate(&e[start + 1].operand)?;
    let shift = match mask {
        1 => Lsr,
        128 => Asl,
        _ => return None,
    };
    let (test, default) = match e[branch].opcode? {
        Beq => ("bcc", 0),
        Bne => ("bcs", mask),
        _ => return None,
    };
    let [fall, taken] = *live.successors[branch].as_slice() else {
        return None;
    };
    if fall != branch + 1 || taken <= fall || e.get(taken)?.opcode.is_some() {
        return None;
    }
    let load = (fall..taken).find(|&i| e[i].opcode.is_some())?;
    let other = &e[load];
    let independent = immediate(&other.operand).is_some()
        || private_byte(&other.operand).is_some_and(|byte| byte != source);
    if other.opcode != Some(Lda) || !independent {
        return None;
    }

    // Before register allocation both arms can store the selected byte
    // in a private slot. Share that store only if the physical slots match
    // and the jump lands immediately after the other arm.
    let other_end = load + 1;
    let (join, tail, spill) = if other_end == taken {
        (taken, taken + 1, None)
    } else {
        let [store, jump] = &e[other_end..taken] else {
            return None;
        };
        let [literal, save] = e.get(taken + 1..taken + 3)? else {
            return None;
        };
        let slot = private_byte(&store.operand)?;
        if store.opcode != Some(Sta)
            || slot == source
            || jump.opcode != Some(Jmp)
            || jump.operand.starts_with('(')
            || live.successors[taken - 1].as_slice() != [taken + 3]
            || literal.opcode != Some(Lda)
            || immediate(&literal.operand)? != default
            || save.opcode != Some(Sta)
            || private_byte(&save.operand)? != slot
        {
            return None;
        }
        (taken + 3, taken + 2, Some(slot))
    };
    let mut at = join;
    while e.get(at)?.opcode.is_none() {
        at += 1;
    }
    if let Some(slot) = spill {
        if e[at].opcode == Some(Ldy) {
            if private_byte(&e[at].operand)? == source {
                return None;
            }
            at += 1;
        }
        if e.get(at)?.opcode != Some(Lda) || private_byte(&e[at].operand)? != slot {
            return None;
        }
        at += 1;
    }
    // A selected byte may be stored before the shift. Preserve both
    // implicit pointer reads, even for an isolated indirect destination.
    if e.get(at)?.opcode == Some(Sta) {
        let store = &e[at];
        let disjoint = store.global_access
            || private_byte(&store.operand).is_some_and(|b| b != source)
            || pointer(store).is_some_and(|lo| !(lo..=lo + 1).contains(&source));
        if !disjoint {
            return None;
        }
        at += 1;
    }
    if e.get(at)?.opcode != Some(shift)
        || private_byte(&e[at].operand)? != source
        || live.live_out[at].intersects(StateSet::N | StateSet::Z)
        || (start + 1..=at).any(|i| incoming[i] != 1 + usize::from(i == join))
    {
        return None;
    }
    Some(Choice {
        shift: at,
        test,
        default,
        other_end,
        taken,
        tail,
    })
}

/// Recover a saved outgoing bit before assigning the index registers.
/// Return the prefix to keep and the shifts whose final carry feeds the
/// branch. Only the existing store analysis may erase a spill.
fn saved_bit(
    live: &Analysis,
    incoming: &[usize],
    private_byte: &impl Fn(&str) -> Option<usize>,
    next: usize,
    branch: usize,
) -> Option<(usize, std::ops::Range<usize>)> {
    use Opcode::*;
    let e = &live.effects;
    let reload = &e[branch - 1];
    if !matches!(reload.opcode, Some(Txa | Tya | Lda)) {
        return None;
    }
    let mut shift = branch - 1;
    while shift > next && matches!(e[shift - 1].opcode, Some(Asl | Lsr | Rol | Ror)) {
        shift -= 1;
    }
    let start = shift.checked_sub(5)?;
    if start < next || shift == branch - 1 || !matches!(e[shift].opcode, Some(Asl | Lsr)) {
        return None;
    }
    let [load, extract, zero, materialize, save] = &e[start..shift] else {
        return None;
    };
    let source = private_byte(&load.operand)?;
    // A rotate consumes the previous carry. Keep such chains in their
    // original order. Only a lone, independent shift may move to the end.
    let end = if e[shift..branch - 1]
        .iter()
        .any(|op| matches!(op.opcode, Some(Rol | Ror)))
    {
        branch - 1
    } else {
        shift + 1
    };
    let last = &e[end - 1];
    if load.opcode != Some(Lda)
        || !matches!(
            (extract.opcode, last.opcode),
            (Some(Asl), Some(Asl | Rol)) | (Some(Lsr), Some(Lsr | Ror))
        )
        || !matches!(extract.operand.as_str(), "" | "a")
        || zero.opcode != Some(Lda)
        || immediate(&zero.operand) != Some(0)
        || materialize.opcode != Some(Rol)
        || !matches!(materialize.operand.as_str(), "" | "a")
        || private_byte(&last.operand) != Some(source)
        || incoming[start + 1..=branch].iter().any(|&n| n != 1)
    {
        return None;
    }
    let (temporary, spill) = match (save.opcode, reload.opcode) {
        (Some(Tax), Some(Txa)) => (StateSet::X, None),
        (Some(Tay), Some(Tya)) => (StateSet::Y, None),
        (Some(Sta), Some(Lda)) => {
            let byte = private_byte(&save.operand)?;
            if byte == source || private_byte(&reload.operand) != Some(byte) {
                return None;
            }
            (StateSet::EMPTY, Some(byte))
        }
        _ => return None,
    };
    if live.live_out[branch]
        .intersects(temporary | StateSet::A | StateSet::C | StateSet::N | StateSet::Z)
    {
        return None;
    }
    for op in e[shift..end - 1].iter().chain(&e[end..branch - 1]) {
        let byte = private_byte(&op.operand)?;
        if byte == source || Some(byte) == spill {
            return None;
        }
    }
    Some((if spill.is_some() { shift } else { start }, shift..end))
}

#[cfg(test)]
mod tests {
    use super::super::register_liveness::analyze;
    use super::*;
    use std::collections::BTreeMap;

    fn select(
        source: &str,
        result: StateSet,
        pass: impl Fn(&[String], &Analysis, &dyn Fn(&str) -> Option<usize>) -> Option<Vec<String>>,
    ) -> Option<String> {
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let live = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), result);
        pass(&lines, &live, &|arg| match arg {
            "value" => Some(0),
            "other" => Some(1),
            "saved" | "alias" => Some(2),
            _ => None,
        })
        .map(|lines| lines.join("\n"))
    }

    #[test]
    fn carry_replaces_a_private_increment_inside_a_single_entry_chain() {
        let fold = |text: &str, result| {
            select(text, result, |lines, live, slots| {
                optimize(lines, live, &slots, &|_| None)
            })
        };
        let prefix = "    adc #17\n    sta saved\n";
        let step = "    bcc done\nplus:\n    inc value\n    bne finish\n    inc other\nfinish:\ndone:\n    clc\n";
        let low = "    lda value\n    adc saved\n    sta value";
        let high = "    lda other\n    adc #1\n    sta other";
        let word = format!("{prefix}{step}{low}\n{high}\n    rts");
        let byte = format!("{prefix}    bcc done\n    inc value\ndone:\n    clc\n{low}\n    rts");
        let flags = StateSet::N | StateSet::Z | StateSet::A;
        assert_eq!(
            fold(&word, flags).unwrap(),
            format!("{prefix}{low}\n{high}\n    rts")
        );
        assert_eq!(
            fold(&byte, flags).unwrap(),
            format!("{prefix}{low}\n    rts")
        );
        for observed in [StateSet::C, StateSet::V] {
            assert!(fold(&word, observed).is_none());
            assert!(fold(&byte, observed).is_none());
        }
        for rejected in [
            format!("    sed\n{word}"),
            format!("    plp\n{word}"),
            format!("    bne plus\n{word}"),
            format!("    jmp done\n{word}"),
            word.replace("bcc done", "bcc plus"),
            word.replace("bne finish", "beq finish"),
            word.replace("inc other", "inc other\n    lda port ; comment:"),
            word.replace("inc value", "inc other"),
            word.replace("other", "value"),
            word.replace("sta value", "sta other"),
            word.replace("lda other", "lda value"),
            word.replace("adc saved", "adc other"),
            word.replace("adc #1\n", "adc value\n"),
            word.replace("value", "alias"),
            word.replace("other", "port"),
            word.replace("adc saved", "adc port"),
            word.replace("adc saved", "adc $21"),
            word.replace("adc saved", "adc saved,x"),
            word.replace("clc", "sec"),
            byte.replace("    rts", "    adc #1\n    rts"),
        ] {
            assert!(fold(&rejected, flags).is_none(), "{rejected}");
        }
    }

    #[test]
    fn shares_the_shift_and_branches_on_the_outgoing_bit() {
        let signed_test = "start:\n    lda value\n    bpl plain\n    asl a\n    eor #17\n    sta value\n    jmp done\nplain:\n    asl value\ndone:\n    rts";
        let select_shift = |s: &str, result| {
            select(s, result, |lines, live, slots| {
                optimize(lines, live, &slots, &|_| None)
            })
        };
        let folded = select_shift(signed_test, StateSet::C).unwrap();
        assert!(folded.contains("asl a\n    bcc plain\n    eor #17\nplain:\n    sta value"));
        assert!(select_shift(signed_test, StateSet::A).is_none());
        let right = signed_test
            .replace(
                "bpl plain\n    asl a",
                "and #1\n    bne plain\n    lda value\n    lsr a",
            )
            .replace("asl value", "lsr value");
        assert!(select_shift(&right, StateSet::EMPTY)
            .unwrap()
            .contains("lsr a\n    bcs plain"));
        assert!(select_shift(&right.replace("lsr value", "lsr $9f23"), StateSet::EMPTY).is_none());
    }

    #[test]
    fn a_private_bit_keeps_its_store_for_other_consumers() {
        let text = "start:\n    lda value\n    lsr a\n    lda #0\n    rol a\n    sta saved\n    lsr value\n    asl other\n    lda alias\n    beq done\n    lda #12\ndone:\n    lda saved\n    rts";
        let fold = |s: &str| {
            select(s, StateSet::A, |lines, live, slots| {
                optimize(lines, live, &slots, &|_| None)
            })
        };
        let result = fold(text).unwrap();
        assert!(result.contains("sta saved\n    asl other\n    lsr value\n    bcc done"));
        assert!(result.ends_with("done:\n    lda saved\n    rts"));
        for bad in [
            text.replace("asl other", "asl alias"),
            text.replace("lsr value", "lsr saved"),
            text.replace("lda alias", "lda other"),
            text.replace("sta saved", "sta $9f23"),
            text.replace("lsr a", "asl a"),
            text.replace("lda #0", "lda #1"),
            text.replace("    lda saved\n    rts", "    rts"),
        ] {
            assert!(fold(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn carry_flows_through_all_lanes_without_moving_a_dependent_rotate() {
        let fold = |s: &str| {
            select(s, StateSet::EMPTY, |lines, live, slots| {
                optimize(lines, live, &slots, &|_| None)
            })
        };
        for (first, last) in [("asl", "rol"), ("lsr", "ror")] {
            let shifts = format!("    {first} other\n    {last} saved\n    {last} value");
            let text = format!("start:\n    lda value\n    {first} a\n    lda #0\n    rol a\n    tax\n{shifts}\n    txa\n    bne done\n    lda #12\ndone:\n    rts");
            assert_eq!(
                fold(&text).unwrap(),
                format!("start:\n{shifts}\n    bcs done\n    lda #12\ndone:\n    rts")
            );
            for bad in [
                text.replace(" other", " value"),
                text.replace(" saved", " value"),
                text.replace(" saved", " $9f23"),
                text.replace(&format!("{first} other"), &format!("{last} other")),
                text.replace(
                    &format!("{last} value"),
                    if last == "rol" {
                        "ror value"
                    } else {
                        "rol value"
                    },
                ),
            ] {
                assert!(fold(&bad).is_none(), "{bad}");
            }
        }
    }

    #[test]
    fn selected_byte_needs_a_single_private_join_and_an_independent_index() {
        let source = "    lda value
    and #128
    beq clear
set:
    lda other
    sta saved
    jmp merge
clear:
    lda #0
    sta alias
merge:
    ldy other
    lda saved
    sta __eb_obj_data,y ; cc8b:global-store
    asl value
    rts";
        let fold = |input: &str, flags| {
            select(input, flags, |lines, live, slots| {
                optimize(lines, live, &slots, &|_| None)
            })
        };
        let keep = StateSet::A | StateSet::C | StateSet::Y;
        let folded = fold(source, keep).unwrap();
        assert!(folded.starts_with("    asl value\n    lda #0\n    bcc clear\n"));
        assert!(folded.ends_with("clear:\n    sta alias\nmerge:\n    ldy other\n    lda saved\n    sta __eb_obj_data,y ; cc8b:global-store\n    rts"));
        let low = source
            .replace("#128", "#1")
            .replace("beq", "bne")
            .replace("#0", "#1")
            .replace("asl", "lsr");
        assert!(fold(&low, keep)
            .unwrap()
            .contains("lsr value\n    lda #1\n    bcs clear"));
        for bad in [
            source.replace("ldy other", "ldy value"),
            source.replace("lda saved", "lda other"),
            source.replace("sta alias", "sta other"),
            source.replace("sta saved", "sta value"),
            source.replace("sta alias", "sta $9f23"),
            source.replace("lda #0", "lda #3"),
            source.replace("jmp merge", "jmp clear"),
            source.replace("jmp merge", "jsr merge"),
            source.replace("lda other", "lda value"),
            source.replace("ldy other", "ldy $9f23"),
            format!("    bcc set\n{source}"),
            format!("    bcc clear\n{source}"),
            format!("    bcc merge\n{source}"),
        ] {
            assert!(fold(&bad, keep).is_none(), "{bad}");
        }
        for flag in [StateSet::N, StateSet::Z] {
            assert!(fold(source, flag).is_none());
        }
    }

    #[test]
    fn select_the_output_with_the_shift_carry() {
        let input = "    lda value
    and #128
    beq use
set:
    lda other
use:
    sta (__eb_frames+2),y ; cc8b:global-store
    asl value
    rts";
        let fold = |s: &str, result, base| {
            select(s, result, |lines, live, private| {
                optimize(lines, live, &private, &|op| {
                    (op.operand == "(__eb_frames+2),y").then_some(base)
                })
            })
        };
        let keep = StateSet::A | StateSet::C;
        assert_eq!(
            fold(input, keep, 2).unwrap(),
            "    asl value\n    lda #0\n    bcc use\nset:\n    lda other\nuse:\n    sta (__eb_frames+2),y ; cc8b:global-store\n    rts"
        );
        let low = input
            .replace("128", "1")
            .replace("asl", "lsr")
            .replace("beq", "bne")
            .replace("lda other", "lda #17");
        assert!(fold(&low, keep, 2)
            .unwrap()
            .contains("lsr value\n    lda #1\n    bcs use"));
        assert!(fold(input, keep, 0).is_none());
        let high_alias = input
            .replace("lda other", "lda #2")
            .replace("value", "other");
        assert!(fold(&high_alias, keep, 0).is_none());
        for bad in [
            input.replace("lda other", "lda value"),
            input.replace("lda other", "adc #12"),
            input.replace("asl value", "lsr value"),
            input.replace("asl value", "asl other"),
            input.replace("and #128", "and #64"),
            input.replace("sta (__eb_frames+2),y", "sta value"),
            input.replace("sta (__eb_frames+2),y", "sta (unknown),y"),
            format!("    beq use\n{input}"),
            format!("    bne set\n{input}"),
        ] {
            assert!(fold(&bad, keep, 2).is_none(), "{bad}");
        }
        for flag in [StateSet::N, StateSet::Z] {
            assert!(fold(input, flag, 2).is_none());
        }
    }

    #[test]
    fn bypasses_a_saved_bit_only_across_independent_dead_state() {
        let source = "start:\n    lda value\n    asl a\n    lda #0\n    rol a\n    tay\n    asl value\n    lsr other\n    tya\n    bne done\n    lda #12\ndone:\n    rts";
        let fold = |s: &str, result| {
            select(s, result, |lines, live, slots| {
                optimize(lines, live, &slots, &|_| None)
            })
        };
        assert_eq!(
            fold(source, StateSet::EMPTY).unwrap(),
            "start:\n    lsr other\n    asl value\n    bcs done\n    lda #12\ndone:\n    rts"
        );
        for observed in [StateSet::A, StateSet::C, StateSet::N, StateSet::Y] {
            assert!(fold(source, observed).is_none());
        }
        for alias in ["lsr value", "ror other", "lsr $9f23"] {
            assert!(fold(&source.replace("lsr other", alias), StateSet::EMPTY).is_none());
        }
        let shared = source
            .replace("start:\n", "start:\n    bcs shared\n")
            .replace("    lsr other", "shared:\n    lsr other");
        assert!(fold(&shared, StateSet::EMPTY).is_none());
    }
}
