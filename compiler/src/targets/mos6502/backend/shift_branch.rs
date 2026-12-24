//! Reuse carry when a branch and a shift consume the same edge bit.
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

pub(super) fn optimize(
    lines: &[String],
    live: &Analysis,
    private_byte: &impl Fn(&str) -> Option<usize>,
) -> Option<Vec<String>> {
    use Opcode::*;
    if live.effects.iter().any(|effect| !effect.known) {
        return None;
    }
    let incoming = live.incoming_counts();
    let e = &live.effects;
    let mut out = Vec::new();
    let mut next = 0;
    for branch in 2..lines.len() {
        let (probe, shift, taken_when_set) = match e[branch].opcode {
            Some(Beq | Bne) if e[branch - 1].opcode == Some(And) => {
                let shift = match immediate(&e[branch - 1].operand) {
                    Some(128) => Asl,
                    Some(1) => Lsr,
                    _ => continue,
                };
                (branch - 1, shift, e[branch].opcode == Some(Bne))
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
        let input_in_a = (probe == branch).then_some(source);
        let [fallthrough, taken] = *live.successors[branch].as_slice() else {
            continue;
        };
        if fallthrough != branch + 1 || taken <= fallthrough {
            continue;
        }
        let Some(first) = Arm::find(live, &incoming, fallthrough, input_in_a, private_byte) else {
            continue;
        };
        let Some(second) = Arm::find(live, &incoming, taken, input_in_a, private_byte) else {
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
) -> Option<(usize, &'static str, u8)> {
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
    let [fall, join] = *live.successors[branch].as_slice() else {
        return None;
    };
    if fall != branch + 1 || join <= fall || e[fall..join - 1].iter().any(|op| op.opcode.is_some())
    {
        return None;
    }
    let other = &e[join - 1];
    let independent = immediate(&other.operand).is_some()
        || private_byte(&other.operand).is_some_and(|byte| byte != source);
    if other.opcode != Some(Lda) || !independent {
        return None;
    }

    let mut at = join;
    while e.get(at)?.opcode.is_none() {
        at += 1;
    }
    // A selected byte may be stored before the shift. Preserve both
    // implicit pointer reads, even for an isolated indirect destination.
    if e[at].opcode == Some(Sta) {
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
    Some((at, test, default))
}

/// A materialized edge bit can be consumed directly after shifting its source.
/// Independent ASL/LSR operations on private bytes may run before that shift.
pub(super) fn eliminate_saved_bit(
    lines: &[String],
    live: &Analysis,
    private_byte: &impl Fn(&str) -> Option<usize>,
    pointer: &impl Fn(&LineEffects) -> Option<usize>,
) -> Option<Vec<String>> {
    use Opcode::*;
    if live.effects.iter().any(|effect| !effect.known) {
        return None;
    }
    let incoming = live.incoming_counts();
    let e = &live.effects;
    let mut out = Vec::new();
    let mut next = 0;
    for start in 0..lines.len().saturating_sub(6) {
        let [load, extract, zero, materialize, save, shift] = &e[start..start + 6] else {
            unreachable!()
        };
        if start < next || load.opcode != Some(Lda) {
            continue;
        }
        if extract.opcode == Some(And) {
            if let Some((at, test, default)) =
                selected_bit(live, &incoming, start, private_byte, pointer)
            {
                out.extend_from_slice(&lines[next..start]);
                out.push(lines[at].clone());
                out.push(format!("    lda #{default}"));
                out.push(format!("    {test} {}", e[start + 2].operand));
                out.extend_from_slice(&lines[start + 3..at]);
                next = at + 1;
            }
            continue;
        }
        if !matches!(extract.opcode, Some(Asl | Lsr))
            || !matches!(extract.operand.as_str(), "" | "a")
            || zero.opcode != Some(Lda)
            || immediate(&zero.operand) != Some(0)
            || materialize.opcode != Some(Rol)
            || !matches!(materialize.operand.as_str(), "" | "a")
            || shift.opcode != extract.opcode
        {
            continue;
        }
        let (reload, temporary) = match save.opcode {
            Some(Tax) => (Txa, StateSet::X),
            Some(Tay) => (Tya, StateSet::Y),
            _ => continue,
        };
        let Some(source) = private_byte(&load.operand) else {
            continue;
        };
        if private_byte(&shift.operand) != Some(source) {
            continue;
        }
        let first_independent = start + 6;
        let mut at = first_independent;
        while e.get(at).is_some_and(|op| {
            matches!(op.opcode, Some(Asl | Lsr))
                && private_byte(&op.operand).is_some_and(|byte| byte != source)
        }) {
            at += 1;
        }
        let branch = at + 1;
        if e.get(at).and_then(|op| op.opcode) != Some(reload) {
            continue;
        }
        let branch_on = match e.get(branch).and_then(|op| op.opcode) {
            Some(Bne) => "bcs",
            Some(Beq) => "bcc",
            _ => continue,
        };
        if incoming[start + 1..=branch].iter().any(|&n| n != 1)
            || live.live_out[branch]
                .intersects(temporary | StateSet::A | StateSet::C | StateSet::N | StateSet::Z)
        {
            continue;
        }
        out.extend_from_slice(&lines[next..start]);
        out.extend_from_slice(&lines[first_independent..at]);
        out.push(lines[start + 5].clone());
        out.push(format!("    {branch_on} {}", e[branch].operand));
        next = branch + 1;
    }
    if next == 0 {
        return None;
    }
    out.extend_from_slice(&lines[next..]);
    finish::branches_fit(&out.join("\n")).then_some(out)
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
            _ => None,
        })
        .map(|lines| lines.join("\n"))
    }

    #[test]
    fn shares_the_shift_and_branches_on_the_outgoing_bit() {
        let signed_test = "start:\n    lda value\n    bpl plain\n    asl a\n    eor #17\n    sta value\n    jmp done\nplain:\n    asl value\ndone:\n    rts";
        let select_shift = |s: &str, result| {
            select(s, result, |lines, live, slots| {
                optimize(lines, live, &slots)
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
                eliminate_saved_bit(lines, live, &private, &|op| {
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
                eliminate_saved_bit(lines, live, &slots, &|_| None)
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
