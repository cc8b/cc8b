//! Carry a relocated base through a loop whose word index steps across pages.
//!
//! The indirect selector already puts the low byte of the index in Y. Keep
//! the base in the compiler's scratch pointer, updating its high byte on the
//! same edge as the index high byte. No array read or write moves, including on
//! an empty range or an early return. The pointer is always the base plus
//! 256 times the current high byte, modulo 65536. Hardware still adds Y.
use super::finish;
use super::register_alloc::{memory_writes, Location};
use super::register_liveness::{Analysis, LineEffects};
use crate::machine::{Flow, MemoryEffect, Opcode, StateSet};
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
enum Page {
    X,
    Frame(usize),
}

struct Setup {
    start: usize,
    high: usize,
    end: usize,
    page: Page,
}

impl Setup {
    /// Match the bounded (zp),Y mode emitted by prepare_indirect. Require
    /// exclusive use of this scratch pair, including the consuming access.
    fn find(
        live: &Analysis,
        start: usize,
        private: &BTreeSet<usize>,
        access: &impl Fn(&LineEffects) -> Option<Location>,
    ) -> Option<Self> {
        use Opcode::*;
        let e = &live.effects;
        let base = e[start].operand.strip_prefix("#<")?;
        let lo = e.get(start + 1)?;
        if e[start].opcode != Some(Lda)
            || lo.opcode != Some(Sta)
            || !base.trim_start_matches('(').starts_with("__eb_obj_")
        {
            return None;
        }
        let ptr = lo.operand.as_str();
        let high = start + 2 + usize::from(e.get(start + 2)?.opcode == Some(Clc));
        let end = high + 2;
        let (consumer, op) = match ptr {
            "__eb_src" => (end + 1, Lda),
            "__eb_dst" if matches!(e.get(end + 1)?.opcode, Some(Lda | Txa | Tya)) => (end + 2, Sta),
            _ => return None,
        };
        let consumer_effect = e.get(consumer)?;
        if !consumer_effect.global_access
            || consumer_effect.opcode != Some(op)
            || consumer_effect.operand != format!("({ptr}),y")
            || e[high + 1].opcode != Some(Adc)
            || e[high + 1].operand.strip_prefix("#>") != Some(base)
            || e[end].opcode != Some(Sta)
            || e[end].operand != format!("{ptr}+1")
            || e.iter()
                .filter(|op| op.operand.contains(ptr))
                .take(4)
                .count()
                != 3
        {
            return None;
        }
        let page = match e[high].opcode? {
            Txa => Page::X,
            Lda => {
                let Location::Frame(byte) = access(&e[high])? else {
                    return None;
                };
                if !private.contains(&byte) {
                    return None;
                }
                Page::Frame(byte)
            }
            _ => return None,
        };
        Some(Self {
            start,
            high,
            end,
            page,
        })
    }

    /// The normal carry pass can have removed CLC on the successful side
    /// of an unsigned guard. Reconstruct it only from an exclusive path.
    fn clear_carry(&self, live: &Analysis, pred: &[Vec<usize>], head: usize) -> bool {
        let mut at = self.high;
        while let [from] = *pred[at].as_slice() {
            if from <= head || from >= at {
                break;
            }
            let e = &live.effects[from];
            match e.opcode {
                Some(Opcode::Clc) => return true,
                Some(Opcode::Bcc | Opcode::Bcs) => {
                    // Successors are sorted and deduplicated. Only a forward
                    // branch with two different successors identifies the edge.
                    let [fall, taken] = *live.successors[from].as_slice() else {
                        return false;
                    };
                    return fall == from + 1
                        && if e.opcode == Some(Opcode::Bcc) {
                            taken == at
                        } else {
                            fall == at
                        };
                }
                _ if e.flow != Flow::Next || e.writes.intersects(StateSet::C) => break,
                _ => at = from,
            }
        }
        false
    }

    /// Walk backward from the latch. A path that leaves the loop may
    /// clobber the address after its last use. Every path that reaches the
    /// latch must enter at the header and preserve both the page and pointer.
    fn induction(
        &self,
        live: &Analysis,
        pred: &[Vec<usize>],
        jump: usize,
        access: &impl Fn(&LineEffects) -> Option<Location>,
    ) -> Option<(usize, usize)> {
        use Opcode::*;
        let [head] = *live.successors[jump].as_slice() else {
            return None;
        };
        let e = &live.effects;
        let clobbers = StateSet::A | StateSet::C | StateSet::V | StateSet::N | StateSet::Z;
        if head == 0
            || head >= self.start
            || pred[head] != [head - 1, jump]
            || e[jump].operand.starts_with('(')
            || e[head - 1].flow != Flow::Next
            || live.live_in[head].intersects(clobbers)
            || live.live_out[self.end].intersects(clobbers)
            || !self.clear_carry(live, pred, head)
        {
            return None;
        }
        let step = (self.end + 1..jump)
            .rev()
            .find(|&at| e[at].opcode.is_some())?;
        let update = &e[step];
        match self.page {
            Page::X if update.opcode == Some(Inx) => {}
            Page::Frame(byte)
                if update.opcode == Some(Inc) && access(update) == Some(Location::Frame(byte)) => {}
            _ => return None,
        }
        if live.live_out[step].intersects(StateSet::N | StateSet::Z)
            || !matches!(e[step - 1].opcode, Some(Bne | Bcc))
            || !live.successors[step - 1]
                .iter()
                .any(|&to| to > step && to <= jump)
        {
            return None;
        }
        // The conditional high-byte step can execute only at the end of
        // the body. Mirroring it also covers an index which wraps to zero.
        let mut pending = vec![jump];
        let mut seen = vec![false; jump - head];
        while let Some(to) = pending.pop() {
            for &from in &pred[to] {
                if from == head {
                    continue;
                }
                if !(head..jump).contains(&from) {
                    return None;
                }
                if std::mem::replace(&mut seen[from - head], true) {
                    continue;
                }
                pending.push(from);
                if from == step || (self.start..=self.end).contains(&from) {
                    continue;
                }
                let op = &e[from];
                if op.flow == Flow::Call
                    || matches!(self.page, Page::X) && op.writes.intersects(StateSet::X)
                {
                    return None;
                }
                // The machine model reports linker symbols as Unknown.
                // Resolve even reads so that no hidden alias can observe
                // the scratch pair. Compare writes by physical frame byte.
                if op.memory != MemoryEffect::None {
                    let location = access(op)?;
                    if memory_writes(op.opcode)
                        && matches!(self.page, Page::Frame(byte) if location == Location::Frame(byte))
                    {
                        return None;
                    }
                }
            }
        }
        seen[self.start - head].then_some((head, step))
    }

    fn emit(
        &self,
        lines: &[String],
        live: &Analysis,
        head: usize,
        step: usize,
    ) -> Option<Vec<String>> {
        let mut out = Vec::with_capacity(lines.len() + 2);
        out.extend_from_slice(&lines[..head]);
        out.extend_from_slice(&lines[self.start..self.start + 2]);
        out.push("    clc".into());
        out.extend_from_slice(&lines[self.high..=self.end]);
        out.extend_from_slice(&lines[head..self.start]);
        out.extend_from_slice(&lines[self.end + 1..=step]);
        out.push(format!("    inc {}", live.effects[self.end].operand));
        out.extend_from_slice(&lines[step + 1..]);
        finish::branches_fit(&out.join("\n")).then_some(out)
    }
}

pub(super) fn optimize(
    lines: &[String],
    live: &Analysis,
    private: &BTreeSet<usize>,
    access: &impl Fn(&LineEffects) -> Option<Location>,
) -> Option<Vec<String>> {
    let e = &live.effects;
    if !e.iter().any(|op| {
        op.global_access && matches!(op.operand.as_str(), "(__eb_src),y" | "(__eb_dst),y")
    }) || !live.binary_arithmetic()
    {
        return None;
    }
    let pred = live.predecessors()?;
    for at in 0..e.len() {
        let Some(setup) = Setup::find(live, at, private, access) else {
            continue;
        };
        for (jump, op) in e.iter().enumerate().skip(setup.end + 1) {
            if op.opcode != Some(Opcode::Jmp) {
                continue;
            }
            if let Some((head, step)) = setup.induction(live, &pred, jump, access) {
                return setup.emit(lines, live, head, step);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::register_liveness::analyze;
    use super::*;
    use std::collections::BTreeMap;

    const SEARCH: &str = "    ldx #0
    ldy #0
head:
    cpx #3
    bcs done
body:
    lda #<(__eb_obj_data+17)
    sta __eb_src
    txa
    adc #>(__eb_obj_data+17)
    sta __eb_src+1
    lda (__eb_src),y ; cc8b:global-load
    beq done
    iny
    bne again
    inx
again:
    jmp head
done:
    rts";

    fn rewrite(source: &str) -> Option<String> {
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let calls = BTreeMap::from([
            ("report".into(), StateSet::EMPTY),
            ("poll".into(), StateSet::EMPTY),
        ]);
        let live = analyze(&lines, &BTreeMap::new(), &calls, StateSet::EMPTY);
        optimize(
            &lines,
            &live,
            &BTreeSet::from([4]),
            &|op| match op.operand.as_str() {
                "page" | "alias" => Some(Location::Frame(4)),
                "escaped" => Some(Location::Frame(5)),
                _ if op.global_access => Some(Location::Other),
                _ => None,
            },
        )
        .map(|v| v.join("\n"))
    }

    fn fill() -> String {
        SEARCH
            .replace("__eb_src", "__eb_dst")
            .replace("txa", "clc\n    lda page")
            .replace("cpx #3", "lda page\n    cmp #3")
            .replace(
                "lda (__eb_dst),y ; cc8b:global-load\n    beq done",
                "lda #7\n    sta (__eb_dst),y ; cc8b:global-store",
            )
            .replace("inx", "inc alias")
    }

    #[test]
    fn mirror_only_the_conditional_high_step() {
        let search = rewrite(SEARCH).unwrap();
        assert!(search.contains("sta __eb_src\n    clc\n    txa\n    adc #>(__eb_obj_data+17)\n    sta __eb_src+1\nhead:"));
        assert!(search.contains("body:\n    lda (__eb_src),y ; cc8b:global-load"));
        assert!(search.contains("bne again\n    inx\n    inc __eb_src+1\nagain:"));
        let store = rewrite(&fill()).unwrap();
        assert!(store.contains("sta __eb_dst+1\nhead:"));
        assert!(store.contains("body:\n    lda #7\n    sta (__eb_dst),y"));
        assert!(store.contains("inc alias\n    inc __eb_dst+1\nagain:"));
        let guard = SEARCH.replace("bcs done", "bcc body\n    jmp done");
        assert!(rewrite(&guard).is_some());
        // A call after leaving the loop cannot spoil the next iteration.
        assert!(rewrite(&SEARCH.replace(
            "done:\n    rts",
            "done:\n    lda #1\n    jsr report\n    rts"
        ))
        .is_some());
    }

    #[test]
    fn require_a_closed_loop_and_a_disjoint_private_page() {
        for bad in [
            SEARCH.replace("bcs done", "bcc done"),
            SEARCH.replace("bcs done", "bcs body"),
            SEARCH.replace("cpx #3", "beq done\n    cpx #3"),
            SEARCH.replace("beq done", "bvs done"),
            SEARCH.replace("ldy #0", "ldy #0\n    beq body"),
            SEARCH.replace("iny", "inx\n    iny"),
            SEARCH.replace("iny", "jsr poll\n    iny"),
            SEARCH.replace("iny", "lda __eb_src+1\n    iny"),
            SEARCH.replace("iny", "sta (ptr),y\n    iny"),
            SEARCH.replace("iny", "lda (ptr),y\n    iny"),
            SEARCH.replace("iny", "pha\n    pla\n    iny"),
            SEARCH.replace("ldy #0", "ldy #0\n    sed"),
            SEARCH.replace("cc8b:global-load", "unbounded"),
            SEARCH.replace("#>(__eb_obj_data+17)", "#>__eb_obj_data"),
            fill()
                .replace("page", "escaped")
                .replace("alias", "escaped"),
            fill().replace("iny", "sta alias\n    iny"),
            fill().replace("iny", "asl page\n    iny"),
            fill().replace("inc alias", "inc escaped"),
        ] {
            assert!(rewrite(&bad).is_none(), "{bad}");
        }
    }
}
