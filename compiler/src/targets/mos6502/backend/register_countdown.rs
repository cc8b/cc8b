//! Fuse the guard of a descending index into DEX or DEY. With an initial
//! count in 1..=128, the loop visits N-1 through zero, then $ff. Only the
//! sentinel is negative. The other index can hold a private, invariant
//! byte throughout the walk when its old value and load flags are dead.
use super::{
    finish,
    register_alloc::{memory_writes, Location},
    register_constants::immediate,
    register_liveness::{Analysis, LineEffects},
};
use crate::machine::{Flow, MemoryEffect, Opcode, StateSet};
use std::collections::BTreeSet;

struct Countdown {
    seed: usize,
    head: usize,
    step: usize,
    exit: usize,
    reg: char,
    count: u8,
    restore_index: bool,
    restore_a: bool,
}

impl Countdown {
    fn find(live: &Analysis, incoming: &[usize], jump: usize) -> Option<Self> {
        use Opcode::*;
        let [head] = *live.successors[jump].as_slice() else {
            return None;
        };
        if head == 0 || head + 5 >= jump {
            return None;
        }
        let e = &live.effects;
        let (reg, index, load, transfer, decrement) = match e[head + 1].opcode? {
            Txa => ('x', StateSet::X, Ldx, Tax, Dex),
            Tya => ('y', StateSet::Y, Ldy, Tay, Dey),
            _ => return None,
        };
        let seed = match e[head - 1].opcode? {
            op if op == load => head - 1,
            op if op == transfer && head >= 2 && e[head - 2].opcode == Some(Lda) => head - 2,
            _ => return None,
        };
        let count = immediate(&e[seed].operand)?;
        if !(1..=128).contains(&count) {
            return None;
        }
        // A long loop branches over a return or a jump to its exit.
        let branch = head + 2;
        let [next, taken] = *live.successors[branch].as_slice() else {
            return None;
        };
        let (body, exit) = match e[branch].opcode? {
            Beq if taken == jump + 1 => (next, taken),
            Bne if taken == next + 2
                && e[next].opcode.is_none()
                && matches!(e[next + 1].opcode, Some(Jmp | Rts))
                && live.successors[next + 1]
                    .iter()
                    .all(|&t| t < head || t > jump) =>
            {
                (taken, next)
            }
            _ => return None,
        };
        let step = body + 1;
        if next != branch + 1
            || step >= jump
            || e[body].opcode.is_some()
            || e[step].opcode != Some(decrement)
            || live.live_out[step].intersects(StateSet::A)
        {
            return None;
        }
        // The literal is the only entry. Every continue must run the guard
        // and each nonempty trip must perform exactly one index update.
        let region = head..=jump;
        if incoming[head + 1..=step].iter().any(|&n| n != 1)
            || e[step + 1..jump]
                .iter()
                .any(|op| op.writes.intersects(index))
            || live.successors.iter().enumerate().any(|(from, edges)| {
                from != head - 1
                    && !region.contains(&from)
                    && edges.iter().any(|to| region.contains(to))
            })
        {
            return None;
        }
        let after = live.live_in[exit];
        let restore_index = after.intersects(index);
        let restore_a = after.intersects(StateSet::A)
            || !restore_index && after.intersects(StateSet::N | StateSet::Z);
        // Only modify a dedicated exit label. Avoid increasing the size of
        // the long-loop form which already pays for a trampoline.
        if (restore_index || restore_a) && (incoming[exit] != 1 || exit < jump) {
            return None;
        }
        Some(Self {
            seed,
            head,
            step,
            exit,
            reg,
            count,
            restore_index,
            restore_a,
        })
    }

    /// The loop has one entry and always takes its first trip. Require the
    /// load on the straight-line prefix of the body, before any early exit.
    /// The seed overwrites N/Z, and no call or store can change the slot.
    fn invariant_index(
        &self,
        live: &Analysis,
        jump: usize,
        private: &BTreeSet<usize>,
        access: &impl Fn(&LineEffects) -> Option<Location>,
    ) -> Option<usize> {
        let (index, load) = match self.reg {
            'x' => (StateSet::Y, Opcode::Ldy),
            _ => (StateSet::X, Opcode::Ldx),
        };
        if self.count < 2 || live.live_in[self.head].intersects(index) {
            return None;
        }
        let body = self.step + 1..jump;
        let mut writers = body
            .clone()
            .filter(|&at| live.effects[at].writes.intersects(index));
        let at = writers.next()?;
        let op = &live.effects[at];
        if op.opcode != Some(load)
            || writers.next().is_some()
            || live.live_out[at].intersects(StateSet::N | StateSet::Z)
            || live.effects[body.start..at]
                .iter()
                .any(|e| e.flow != Flow::Next)
        {
            return None;
        }
        let Location::Frame(byte) = access(op)? else {
            return None;
        };
        if !private.contains(&byte) {
            return None;
        }
        // A return slot and a parameter can be spelled several ways. Compare
        // physical locations and reject even one unresolved memory write.
        for effect in &live.effects[body] {
            if effect.flow == Flow::Call
                || matches!(effect.memory, MemoryEffect::Stack { write: true, .. })
                || memory_writes(effect.opcode)
                    && effect.memory != MemoryEffect::None
                    && access(effect)? == Location::Frame(byte)
            {
                return None;
            }
        }
        Some(at)
    }

    /// Append just the changed instructions and return the first untouched line.
    fn emit(
        &self,
        lines: &[String],
        live: &Analysis,
        invariant: Option<usize>,
        out: &mut Vec<String>,
    ) -> usize {
        if let Some(at) = invariant {
            out.push(lines[at].clone());
        }
        let reg = self.reg;
        out.push(format!("    ld{reg} #${:02x}", self.count));
        out.push(lines[self.head].clone());
        out.push(lines[self.step].clone());
        let test = &live.effects[self.head + 2];
        let op = if test.opcode == Some(Opcode::Beq) {
            "bmi"
        } else {
            "bpl"
        };
        out.push(format!("    {op} {}", test.operand));
        out.extend_from_slice(&lines[self.head + 3..self.step]);
        let mut next = self.step + 1;
        if let Some(at) = invariant {
            out.extend_from_slice(&lines[next..at]);
            next = at + 1;
        }
        if !self.restore_index && !self.restore_a {
            return next;
        }

        // A successful decrement reproduces N/Z exactly. On exhaustion the
        // old transfer produced zero. INX/INY also restore its flags.
        out.extend_from_slice(&lines[next..=self.exit]);
        if self.restore_index {
            out.push(format!("    in{reg}"));
            if self.restore_a {
                out.push(lines[self.head + 1].clone());
            }
        } else {
            out.push("    lda #$00".into());
        }
        self.exit + 1
    }
}

pub(super) fn optimize(
    lines: &[String],
    live: &Analysis,
    private: &BTreeSet<usize>,
    access: &impl Fn(&LineEffects) -> Option<Location>,
) -> Option<Vec<String>> {
    if live.effects.iter().any(|effect| !effect.known) {
        return None;
    }
    let mut incoming = None;
    let mut next = 0;
    let mut out = Vec::new();
    for (jump, effect) in live.effects.iter().enumerate() {
        if effect.opcode != Some(Opcode::Jmp) || effect.operand.starts_with('(') {
            continue;
        }
        let counts = incoming.get_or_insert_with(|| live.incoming_counts());
        let Some(plan) = Countdown::find(live, counts, jump) else {
            continue;
        };
        if plan.seed >= next {
            out.extend_from_slice(&lines[next..plan.seed]);
            let invariant = plan.invariant_index(live, jump, private, access);
            next = plan.emit(lines, live, invariant, &mut out);
        }
    }
    if out.is_empty() {
        return None;
    }
    out.extend_from_slice(&lines[next..]);
    finish::branches_fit(&out.join("\n")).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::super::register_liveness::{analyze_with_calls, CallSummary};
    use super::*;
    use std::collections::BTreeMap;

    const SEARCH: &str = "    ldx #128
top:
    txa
    beq done
body:
    dex
    lda table,x
    bne top
    jmp top
done:
    rts";

    const LONG: &str = "    lda #8
    tay
top:
    tya
    bne body
exit:
    rts
body:
    dey
    lda table,y
    jsr leaf
    jmp top";

    fn fold(source: &str, result: StateSet, preserved: StateSet) -> Option<String> {
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let summary = CallSummary {
            preserved,
            isolated: false,
        };
        let live = analyze_with_calls(
            &lines,
            &BTreeMap::new(),
            &BTreeMap::from([("leaf".into(), StateSet::A)]),
            &BTreeMap::from([("leaf".into(), summary)]),
            result,
        );
        let access = |effect: &LineEffects| match effect.operand.as_str() {
            "slot" | "alias" => Some(Location::Frame(0)),
            "result" => Some(Location::Frame(1)),
            "port" => Some(Location::Other),
            _ => None,
        };
        optimize(&lines, &live, &BTreeSet::from([0]), &access).map(|v| v.join("\n"))
    }

    #[test]
    fn restore_only_observable_state_on_exhaustion() {
        use StateSet as S;
        let bare = fold(SEARCH, S::C | S::V, S::EMPTY).unwrap();
        assert!(bare.contains("top:\n    dex\n    bmi done\nbody:\n    lda table,x"));
        assert!(bare.ends_with("done:\n    rts"));
        for result in [S::A, S::Z, S::N] {
            assert!(fold(SEARCH, result, S::EMPTY)
                .unwrap()
                .ends_with("done:\n    lda #$00\n    rts"));
        }
        let both = fold(SEARCH, S::ALL, S::EMPTY).unwrap();
        assert!(both.ends_with("done:\n    inx\n    txa\n    rts"));
    }

    #[test]
    fn hoist_only_a_private_stable_index_with_dead_load_flags() {
        use StateSet as S;
        let scan = SEARCH.replace("lda table,x", "lda table,x\n    ldy slot\n    cmp table,y");
        let hoists = |source: &str, result| {
            let code = fold(source, result, S::X | S::Y).unwrap();
            code.starts_with("    ldy slot\n    ldx #$80\n")
                && code.matches("ldy slot").count() == 1
        };
        assert!(hoists(&scan, S::A));
        assert!(!hoists(&scan, S::Y));
        let found = scan.replace("bne top", "bne top\n    lda #1\n    sta result\n    rts");
        assert!(hoists(&found, S::A));
        for change in [
            "ldy port",
            "ldy result",
            "bne top\n    ldy slot",
            "tya\n    ldy slot",
            "ldy slot\n    beq top",
            "ldy slot\n    iny",
            "ldy slot\n    sta alias",
            "ldy slot\n    sta (ptr),y",
            "ldy slot\n    jsr leaf",
        ] {
            let source = scan.replace("ldy slot", change);
            let result = fold(&source, S::A, S::X | S::Y).unwrap();
            assert!(result.starts_with("    ldx #$80\n"), "{change}\n{result}");
        }
    }

    #[test]
    fn require_a_bounded_seed_and_exclusive_guard() {
        let accepts = |source: &str| fold(source, StateSet::A, StateSet::EMPTY).is_some();
        for n in 0..=255 {
            assert_eq!(
                accepts(&SEARCH.replace("#128", &format!("#{n}"))),
                (1..=128).contains(&n)
            );
        }
        for change in [
            "inx",
            "ldx #3",
            "jsr unknown",
            "sta result",
            "bne body",
            "beq done",
        ] {
            assert!(!accepts(&SEARCH.replace("lda table,x", change)), "{change}");
        }
        for label in ["top", "body", "skip"] {
            let src = SEARCH.replace("    lda table,x", "skip:\n    lda table,x");
            assert!(!accepts(&format!("    bcc {label}\n{src}")));
        }
    }

    #[test]
    fn long_loop_needs_preserved_index_and_dead_exit_state() {
        use StateSet as S;
        let out = fold(LONG, S::EMPTY, S::Y).unwrap();
        assert!(out.starts_with("    ldy #$08\ntop:\n    dey\n    bpl body"));
        assert!(fold(LONG, S::EMPTY, S::X).is_none());
        for result in [S::A, S::N, S::Y, S::Z] {
            assert!(fold(LONG, result, S::Y).is_none());
        }
        assert!(fold(&LONG.replace("rts", "jmp top"), S::EMPTY, S::Y).is_none());
    }
}
