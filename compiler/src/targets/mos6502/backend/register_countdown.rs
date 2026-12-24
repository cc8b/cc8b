//! Fuse the guard of a descending index into DEX, DEY or DEC. With an initial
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

/// A loop header with a single entry, a zero test and an unconditional
/// step on the nonempty path. The backedges all pass through the test.
#[derive(Clone, Copy)]
struct Guard {
    head: usize,
    step: usize,
    exit: usize,
}

struct FrameIndex {
    reg: char,
    carried: bool,
}

impl Guard {
    fn find(live: &Analysis, incoming: &[usize], jump: usize) -> Option<Self> {
        use Opcode::*;
        let [head] = *live.successors[jump].as_slice() else {
            return None;
        };
        if head == 0 || head + 5 >= jump {
            return None;
        }
        let e = &live.effects;
        if !matches!(e[head + 1].opcode, Some(Txa | Tya | Lda)) {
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
            || !matches!(e[step].opcode, Some(Sec | Dex | Dey))
        {
            return None;
        }
        // The literal is the only entry. Every continue must run the guard
        // and each nonempty trip must perform exactly one index update.
        let region = head..=jump;
        if incoming[head + 1..=step].iter().any(|&n| n != 1)
            || live.successors.iter().enumerate().any(|(from, edges)| {
                from != head - 1
                    && !region.contains(&from)
                    && edges.iter().any(|to| region.contains(to))
            })
        {
            return None;
        }
        Some(Self { head, step, exit })
    }

    fn emit_branch(self, lines: &[String], live: &Analysis, out: &mut Vec<String>) {
        let test = &live.effects[self.head + 2];
        let op = if test.opcode == Some(Opcode::Beq) {
            "bmi"
        } else {
            "bpl"
        };
        out.push(format!("    {op} {}", test.operand));
        out.extend_from_slice(&lines[self.head + 3..self.step]);
    }

    /// Trace every continue edge back to the end of the step. An early
    /// return may clobber the counter or index without affecting another
    /// iteration. Guard::find has already excluded entries from outside.
    fn returning_body(self, live: &Analysis, start: usize, jump: usize) -> Option<Vec<usize>> {
        let predecessors = live.predecessors()?;
        let mut seen = vec![false; jump + 1 - start];
        let mut work = vec![self.head];
        let mut body = Vec::new();
        while let Some(to) = work.pop() {
            for &from in &predecessors[to] {
                if (start..=jump).contains(&from) && !seen[from - start] {
                    seen[from - start] = true;
                    work.push(from);
                    body.push(from);
                }
            }
        }
        Some(body)
    }

    /// Match LDA slot / guard / SEC / SBC #1 / store and index transfer.
    /// Prefer an index that survives every path to the guard. Keep the
    /// store on each successful trip so even early exits see the right
    /// byte. Otherwise count in the slot itself, which leaves $ff there
    /// on exhaustion. Only a private slot with an immediate return qualifies.
    fn frame_index(
        self,
        live: &Analysis,
        jump: usize,
        private: &BTreeSet<usize>,
        access: &impl Fn(&LineEffects) -> Option<Location>,
    ) -> Option<FrameIndex> {
        use Opcode::*;
        let Self { head, step, exit } = self;
        let e = &live.effects;
        if head < 2
            || step + 3 >= jump
            || e[head + 1].opcode != Some(Lda)
            || e[head - 2].opcode != Some(Lda)
            || e[head - 1].opcode != Some(Sta)
            || !(1..=128).contains(&immediate(&e[head - 2].operand)?)
            || e.get(exit + 1)?.opcode != Some(Rts)
            || live.live_in[exit].intersects(StateSet::A | StateSet::N | StateSet::Z)
            || e[step].opcode != Some(Sec)
            || e[step + 1].opcode != Some(Sbc)
            || immediate(&e[step + 1].operand) != Some(1)
            || live.live_out[step + 3].intersects(StateSet::A | StateSet::C | StateSet::V)
            || !live.binary_arithmetic()
        {
            return None;
        }
        // A private direct store neither consumes the new index nor
        // changes flags. Earlier register allocation may put it on either
        // side of the transfer. Both orders leave N/Z describing the step.
        let (store, transfer) = match (e[step + 2].opcode?, e[step + 3].opcode?) {
            (Sta, transfer) => (step + 2, transfer),
            (transfer, Sta) => (step + 3, transfer),
            _ => return None,
        };
        let (reg, index) = match transfer {
            Tax => ('x', StateSet::X),
            Tay => ('y', StateSet::Y),
            _ => return None,
        };
        let slot = access(&e[head + 1])?;
        let Location::Frame(byte) = slot else {
            return None;
        };
        if !private.contains(&byte) || access(&e[head - 1])? != slot || access(&e[store])? != slot {
            return None;
        }
        let body = self.returning_body(live, step + 4, jump)?;
        unchanged(body.iter().map(|&at| &e[at]), byte, access)?;
        let carried = !live.live_in[head].intersects(index)
            && (!body.iter().any(|&at| e[at].writes.intersects(index))
                || self.restores_index(live, slot, index, access));
        Some(FrameIndex { reg, carried })
    }

    /// A clobber is harmless if every continue reestablishes the private
    /// counter in its index. Simulate the proposed seed and step. The slot
    /// has already been proved immutable along every path back to the guard.
    fn restores_index(
        self,
        live: &Analysis,
        slot: Location,
        index: StateSet,
        access: &impl Fn(&LineEffects) -> Option<Location>,
    ) -> bool {
        use Opcode::*;
        let incoming = super::register_forward::solve(
            live,
            StateSet::EMPTY,
            |a, b| *a & *b,
            |at, &before| {
                if at == self.head - 1 || at == self.step + 3 {
                    return index;
                }
                let effect = &live.effects[at];
                let after = effect.copies(before);
                let loaded = match effect.opcode {
                    Some(Lda) => StateSet::A,
                    Some(Ldx) => StateSet::X,
                    Some(Ldy) => StateSet::Y,
                    _ => return after,
                };
                if access(effect) == Some(slot) {
                    after | loaded
                } else {
                    after
                }
            },
        );
        incoming.is_some_and(|facts| facts[self.head].is_some_and(|regs| regs.intersects(index)))
    }
}

fn unchanged<'a>(
    effects: impl IntoIterator<Item = &'a LineEffects>,
    byte: usize,
    access: &impl Fn(&LineEffects) -> Option<Location>,
) -> Option<()> {
    // A return slot and a parameter can be spelled several ways. Compare
    // physical locations and reject even one unresolved memory write.
    for effect in effects {
        if effect.isolated_call {
            continue;
        }
        if effect.flow == Flow::Call
            || matches!(effect.memory, MemoryEffect::Stack { write: true, .. })
            || memory_writes(effect.opcode)
                && effect.memory != MemoryEffect::None
                && access(effect)? == Location::Frame(byte)
        {
            return None;
        }
    }
    Some(())
}

enum LoopShape {
    Guarded,
    Rotate(usize),
    Search(Search),
}

struct Search {
    key: usize,
    item: usize,
    branch: usize,
    retry: usize,
}

impl Search {
    fn emit(
        &self,
        plan: &Countdown,
        lines: &[String],
        live: &Analysis,
        out: &mut Vec<String>,
    ) -> Option<usize> {
        let Guard { head, step, .. } = plan.guard;
        // Guard::find proved the old body label has no other entries.
        let label = lines[step - 1].trim().strip_suffix(':')?;
        let op = lines[self.retry].split_whitespace().next()?;
        // LDA and CMP have the same addressing modes. Keep the operand
        // and its emitter bounds annotation together when exchanging them.
        let operand = |at: usize| {
            lines[at]
                .trim_start()
                .split_once(char::is_whitespace)
                .map(|(_, arg)| arg)
        };
        let (key, item) = (operand(self.key)?, operand(self.item)?);
        out.push(format!("    ld{} #${:02x}", plan.reg, plan.count));
        out.push(lines[head].clone());
        out.push(format!("    lda {key}"));
        out.push(lines[step - 1].clone());
        out.push(lines[step].clone());
        out.push(format!("    bmi {}", live.effects[head + 2].operand));
        out.push(format!("    cmp {item}"));
        out.extend_from_slice(&lines[self.branch..self.retry]);
        out.push(format!("    {op} {label}"));
        Some(self.retry + 1)
    }
}

struct Countdown {
    guard: Guard,
    seed: usize,
    reg: char,
    count: u8,
    restore_index: bool,
    restore_a: bool,
}

impl Countdown {
    fn find(guard: Guard, live: &Analysis, incoming: &[usize], jump: usize) -> Option<Self> {
        use Opcode::*;
        let Guard { head, step, exit } = guard;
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
        if e[step].opcode != Some(decrement)
            || live.live_out[step].intersects(StateSet::A)
            || e[step + 1..jump]
                .iter()
                .any(|op| op.writes.intersects(index))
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
            guard,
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
        if self.count < 2 || live.live_in[self.guard.head].intersects(index) {
            return None;
        }
        let body = self.guard.step + 1..jump;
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
        unchanged(&live.effects[body], byte, access)?;
        Some(at)
    }

    /// Keep the search key in A across a direct retry. Other continues
    /// still reload the key, so a slow path may change A or the key itself.
    ///
    ///     top: DEX / BMI done / LDA items,X / CMP key / BNE top
    ///     top: LDA key / body: DEX / BMI done / CMP items,X / BNE body
    ///
    /// The first trip is guaranteed. A final slow retry can read the key
    /// on exhaustion, so require ordinary storage and a stable address.
    fn search(
        &self,
        live: &Analysis,
        incoming: &[usize],
        jump: usize,
        invariant: Option<usize>,
        private: &BTreeSet<usize>,
        access: &impl Fn(&LineEffects) -> Option<Location>,
    ) -> Option<Search> {
        use Opcode::*;
        let Guard { head, step, exit } = self.guard;
        if self.count < 2 || exit < jump {
            return None;
        }
        let e = &live.effects;
        let mut body = (step + 1..jump).filter(|&at| Some(at) != invariant);
        let (load, cmp, branch) = (body.next()?, body.next()?, body.next()?);
        if e[load].opcode != Some(Lda)
            || e[cmp].opcode != Some(Cmp)
            || !matches!(e[branch].opcode, Some(Beq | Bne))
            || invariant.is_some_and(|at| at >= branch)
        {
            return None;
        }

        // A long branch skips a JMP through one or more labels. Do not
        // retarget a jump shared with a predecessor that may have changed A.
        let mut retry = branch;
        if !live.successors[branch].contains(&head) {
            retry = (branch + 1..=jump).find(|&at| e[at].opcode.is_some())?;
            if e[retry].opcode != Some(Jmp)
                || live.successors[retry] != [head]
                || incoming[branch + 1..=retry].iter().any(|&n| n != 1)
            {
                return None;
            }
        }

        let counter = if self.reg == 'x' {
            StateSet::X
        } else {
            StateSet::Y
        };
        let (key, item) = if e[load].reads.intersects(counter) {
            // Reversing CMP preserves Z and V, but changes A, N and C.
            if live.live_out[cmp].intersects(StateSet::A | StateSet::N | StateSet::C) {
                return None;
            }
            (cmp, load)
        } else {
            (load, cmp)
        };
        let index = e[key].reads & (StateSet::X | StateSet::Y);
        if !e[item].reads.intersects(counter)
            || index.intersects(counter)
            || (step + 1..jump).any(|at| Some(at) != invariant && e[at].writes.intersects(index))
            || access(&e[item]) != Some(Location::Other)
        {
            return None;
        }
        if immediate(&e[key].operand).is_none() {
            if let Location::Frame(byte) = access(&e[key])? {
                if !private.contains(&byte) {
                    return None;
                }
            }
        }
        Some(Search {
            key,
            item,
            branch,
            retry,
        })
    }

    /// With only a fallthrough and one backedge, put the step at the end
    /// of the body and replace the jump with BPL. The entry load produces
    /// the same index and N/Z as the first decrement, including count = 1.
    /// Keep the header test for loops with continue edges. Moving that
    /// test could add a taken branch on their most frequent path.
    fn rotate(
        &self,
        lines: &[String],
        jump: usize,
        invariant: Option<usize>,
        out: &mut Vec<String>,
    ) -> Option<usize> {
        let Guard { head, step, exit } = self.guard;
        let label = lines[step - 1].trim().strip_suffix(':')?;
        let body = &lines[step + 1..jump];
        // Leave room for DEX/DEY and the backward branch itself. Check
        // all other displacements once the entire function is assembled.
        if super::selection::body_bytes(body.iter().map(String::as_str))? + 3 > 128 {
            return None;
        }
        out.push(format!("    ld{} #${:02x}", self.reg, self.count - 1));
        out.push(lines[step - 1].clone());
        if let Some(at) = invariant {
            out.extend_from_slice(&lines[step + 1..at]);
            out.extend_from_slice(&lines[at + 1..jump]);
        } else {
            out.extend_from_slice(body);
        }
        out.push(lines[head].clone());
        out.push(lines[step].clone());
        out.push(format!("    bpl {label}"));
        if exit < jump {
            out.extend_from_slice(&lines[exit..step - 1]);
        }
        Some(jump + 1)
    }

    /// Append just the changed instructions and return the first untouched line.
    fn emit(
        &self,
        lines: &[String],
        live: &Analysis,
        invariant: Option<usize>,
        shape: LoopShape,
        out: &mut Vec<String>,
    ) -> usize {
        if let Some(at) = invariant {
            out.push(lines[at].clone());
        }
        let reg = self.reg;
        let next = match shape {
            LoopShape::Rotate(jump) => self.rotate(lines, jump, invariant, out),
            LoopShape::Search(search) => search.emit(self, lines, live, out),
            LoopShape::Guarded => None,
        }
        .unwrap_or_else(|| {
            out.push(format!("    ld{reg} #${:02x}", self.count));
            out.push(lines[self.guard.head].clone());
            out.push(lines[self.guard.step].clone());
            self.guard.emit_branch(lines, live, out);
            let mut next = self.guard.step + 1;
            if let Some(at) = invariant {
                out.extend_from_slice(&lines[next..at]);
                next = at + 1;
            }
            next
        });
        if !self.restore_index && !self.restore_a {
            return next;
        }

        // A successful decrement reproduces N/Z exactly. On exhaustion the
        // old transfer produced zero. INX/INY also restore its flags.
        out.extend_from_slice(&lines[next..=self.guard.exit]);
        if self.restore_index {
            out.push(format!("    in{reg}"));
            if self.restore_a {
                out.push(lines[self.guard.head + 1].clone());
            }
        } else {
            out.push("    lda #$00".into());
        }
        self.guard.exit + 1
    }
}

/// A byte step gives the flags of a private reload or a transfer to A.
/// For an OR reduction, only the nonzero implication holds. In that
/// case keep the jump back to the full test on the zero path.
struct Step<'a> {
    body: &'a str,
    retest_zero: bool,
}

fn nonzero_step<'a>(
    lines: &'a [String],
    live: &Analysis,
    jump: usize,
    private: &BTreeSet<usize>,
    access: &impl Fn(&LineEffects) -> Option<Location>,
    speed: bool,
) -> Option<Step<'a>> {
    use Opcode::*;
    let e = &live.effects;
    let update = &e[jump.checked_sub(1)?];
    if !matches!(update.opcode, Some(Inc | Dec | Inx | Dex | Iny | Dey)) {
        return None;
    }
    let [head] = *live.successors[jump].as_slice() else {
        return None;
    };
    if head + 4 >= jump {
        return None;
    }
    let byte = |effect: &LineEffects| match access(effect)? {
        Location::Frame(slot) if private.contains(&slot) => Some(slot),
        _ => None,
    };
    let test = &e[head + 1];
    let (changed, mut tested) = match (update.opcode?, test.opcode?) {
        (Inx | Dex, Txa) | (Iny | Dey, Tya) => (None, true),
        (Inc | Dec, Lda) => {
            let slot = byte(update)?;
            (Some(slot), byte(test)? == slot)
        }
        _ => return None,
    };
    let mut branch = head + 2;
    while branch < jump && e[branch].opcode == Some(Ora) {
        tested |= Some(byte(&e[branch])?) == changed;
        branch += 1;
    }
    let single = branch == head + 2;
    if !tested || !single && !speed {
        return None;
    }
    let [next, taken] = *live.successors[branch].as_slice() else {
        return None;
    };
    let (body, exit) = match e[branch].opcode? {
        Beq => (next, taken),
        Bne => (taken, next),
        _ => return None,
    };
    // The new fallthrough must be the very same zero exit. N and Z
    // agree with the skipped test, but A still holds its old value.
    if single && (exit != jump + 1 || live.live_in[exit].intersects(StateSet::A)) {
        return None;
    }
    // Z is known clear on this edge. A and N can differ after an OR.
    if !(branch + 1..jump).contains(&body)
        || live.live_in[body].intersects(StateSet::A)
        || !single && live.live_in[body].intersects(StateSet::N)
        || jump - body > 128
        || super::selection::body_bytes(lines[body..jump].iter().map(String::as_str))? + 2 > 128
    {
        return None;
    }
    Some(Step {
        body: lines[body].trim().strip_suffix(':')?,
        retest_zero: !single,
    })
}

/// An index copied at the top of a post-tested loop can itself supply
/// the step and zero flag. Keep the memory write on every trip, so even
/// a read through an unknown pointer observes the original counter.
struct PostIndex {
    head: usize,
    step: usize,
    test: usize,
    reg: char,
}

fn post_index(
    live: &Analysis,
    incoming: &[usize],
    jump: usize,
    private: &BTreeSet<usize>,
    access: &impl Fn(&LineEffects) -> Option<Location>,
) -> Option<PostIndex> {
    use Opcode::*;
    let e = &live.effects;
    let (branch, head, exit) = match (e[jump].opcode?, live.successors[jump].as_slice()) {
        // Successors are sorted by position. On a backward branch the
        // taken edge precedes the fallthrough.
        (Bne, &[head, exit]) if exit == jump + 1 => (jump, head, exit),
        (Jmp, &[head]) if jump > 0 && incoming[jump] == 1 && e[jump - 1].opcode == Some(Beq) => {
            (jump - 1, head, *live.successors[jump - 1].get(1)?)
        }
        _ => return None,
    };
    let test = branch.checked_sub(1)?;
    if head == 0
        || head + 2 >= test
        || jump - head > 256
        || e[head].opcode.is_some()
        || e[head - 1].opcode != Some(Sta)
        || e[test].opcode != Some(Lda)
        || incoming[head] != 2
        || incoming[head + 1] != 1
        || exit <= jump
    {
        return None;
    }
    let (reg, state) = match e[head + 1].opcode? {
        Tax => ('x', StateSet::X),
        Tay => ('y', StateSet::Y),
        _ => return None,
    };
    let mut step = test.checked_sub(1)?;
    while step > head + 1 && e[step].opcode.is_none() {
        step -= 1;
    }
    if !matches!(e[step].opcode, Some(Inc | Dec))
        || incoming[step + 1..=branch].iter().any(|&n| n != 1)
        || live.live_out[head + 1].intersects(StateSet::A)
        || live.live_in.get(exit)?.intersects(StateSet::A | state)
        || e[head + 2..step]
            .iter()
            .any(|op| op.writes.intersects(state))
    {
        return None;
    }
    let slot = access(&e[step])?;
    let Location::Frame(byte) = slot else {
        return None;
    };
    if !private.contains(&byte) || access(&e[head - 1])? != slot || access(&e[test])? != slot {
        return None;
    }
    if !single_entry(live, head, jump) {
        return None;
    }
    unchanged(e[head + 2..step].iter(), byte, access)?;
    Some(PostIndex {
        head,
        step,
        test,
        reg,
    })
}

// After proving the fallthrough entry, exclude every other incoming edge.
fn single_entry(live: &Analysis, head: usize, jump: usize) -> bool {
    let internal = live.successors[head..=jump]
        .iter()
        .flatten()
        .filter(|to| (head..=jump).contains(to))
        .count();
    live.incoming_counts()[head..=jump].iter().sum::<usize>() == internal + 1
}

// A repeated value can stay in A across joins when each operation either
// preserves it or immediately writes its replacement to the same private
// byte. Use the first data load as the only candidate. Never try combinations.
fn carry_byte(
    lines: &[String],
    live: &Analysis,
    jump: usize,
    private: &BTreeSet<usize>,
    access: &impl Fn(&LineEffects) -> Option<Location>,
    next: usize,
    out: &mut Vec<String>,
) -> Option<usize> {
    use Opcode::*;
    let e = &live.effects;
    let [head, exit] = *live.successors[jump].as_slice() else {
        return None;
    };
    if exit != jump + 1
        || head == 0
        || head < next
        || head >= jump
        || jump - head > 256
        || live.incoming_counts()[head] != 2
        || live.live_in[head].intersects(StateSet::A | StateSet::N | StateSet::Z)
        || e[head - 1].flow != Flow::Next
        || !live.successors[head - 1].contains(&head)
    {
        return None;
    }
    let seed = e[head..jump]
        .iter()
        .find(|op| op.opcode == Some(Lda) && op.memory != MemoryEffect::None)?;
    let slot @ Location::Frame(byte) = access(seed)? else {
        return None;
    };
    if !private.contains(&byte) || !single_entry(live, head, jump) {
        return None;
    }

    // No exit except the fallthrough, no observer of a delayed store.
    // A memory shift preserves the original A, so its old value must be
    // dead there. Removing an LDA requires that its flag result is dead.
    let mut edits = Vec::new();
    let mut shifts = 0;
    for at in head..jump {
        let op = &e[at];
        if !matches!(op.flow, Flow::Next | Flow::Jump | Flow::Branch)
            || live.successors[at].is_empty()
            || live.successors[at].iter().any(|&to| to <= at || to > jump)
        {
            return None;
        }
        if op.memory != MemoryEffect::None && access(op)? == slot {
            let replacement = match op.opcode? {
                Lda if !live.live_out[at].intersects(StateSet::N | StateSet::Z) => None,
                Sta => None,
                shift @ (Asl | Lsr | Rol | Ror) if !live.live_out[at].intersects(StateSet::A) => {
                    shifts += 1;
                    Some(shift)
                }
                _ => return None,
            };
            edits.push((at, replacement));
        } else if op.writes.intersects(StateSet::A)
            && (e[at + 1].opcode != Some(Sta) || access(&e[at + 1])? != slot)
        {
            return None;
        }
    }
    // At least one byte saved, even charging both boundary transfers.
    if shifts == 0 || 2 * edits.len() - shifts <= 4 {
        return None;
    }
    out.extend_from_slice(&lines[next..head]);
    out.push(format!("    lda {}", seed.operand));
    let mut start = head;
    for (at, replacement) in edits {
        out.extend_from_slice(&lines[start..at]);
        if let Some(shift) = replacement {
            out.push(format!("    {} a", shift.mnemonic()));
        }
        start = at + 1;
    }
    out.extend_from_slice(&lines[start..=jump]);
    out.push(format!("    sta {}", seed.operand));
    Some(exit)
}

pub(super) fn optimize(
    lines: &[String],
    live: &Analysis,
    private: &BTreeSet<usize>,
    access: &impl Fn(&LineEffects) -> Option<Location>,
    speed: bool,
    ordinary_loads: bool,
) -> Option<Vec<String>> {
    if !live.all_known() {
        return None;
    }
    let mut next = 0;
    let mut out = Vec::new();
    for (jump, effect) in live.effects.iter().enumerate() {
        if !matches!(effect.opcode, Some(Opcode::Jmp | Opcode::Bne))
            || effect.operand.starts_with('(')
        {
            continue;
        }
        let counts = live.incoming_counts();
        if let Some(PostIndex {
            head,
            step,
            test,
            reg,
        }) = post_index(live, counts, jump, private, access).filter(|p| p.head >= next)
        {
            let update = &live.effects[step];
            let op = if update.opcode == Some(Opcode::Inc) {
                "in"
            } else {
                "de"
            };
            out.extend_from_slice(&lines[next..head]);
            out.push(lines[head + 1].clone());
            out.push(lines[head].clone());
            out.extend_from_slice(&lines[head + 2..step]);
            out.push(format!("    {op}{reg}"));
            out.push(format!("    st{reg} {}", update.operand));
            out.extend_from_slice(&lines[step + 1..test]);
            out.extend_from_slice(&lines[test + 1..=jump]);
            next = jump + 1;
            continue;
        }
        if effect.opcode != Some(Opcode::Jmp) {
            if let Some(exit) = carry_byte(lines, live, jump, private, access, next, &mut out) {
                next = exit;
            }
            continue;
        }
        if counts[jump] == 1 && live.successors[jump].iter().any(|&h| h >= next && h < jump) {
            if let Some(Step { body, retest_zero }) =
                nonzero_step(lines, live, jump, private, access, speed)
            {
                out.extend_from_slice(&lines[next..jump]);
                out.push(format!("    bne {body}"));
                if retest_zero {
                    out.push(lines[jump].clone());
                }
                next = jump + 1;
                continue;
            }
        }
        let Some(guard) = Guard::find(live, counts, jump) else {
            continue;
        };
        if let Some(plan) = Countdown::find(guard, live, counts, jump) {
            if plan.seed >= next {
                out.extend_from_slice(&lines[next..plan.seed]);
                let invariant = plan.invariant_index(live, jump, private, access);
                let shape = if counts[guard.head] == 2 {
                    LoopShape::Rotate(jump)
                } else if ordinary_loads {
                    plan.search(live, counts, jump, invariant, private, access)
                        .map_or(LoopShape::Guarded, LoopShape::Search)
                } else {
                    LoopShape::Guarded
                };
                next = plan.emit(lines, live, invariant, shape, &mut out);
            }
        } else if guard.head >= next + 2 {
            if let Some(FrameIndex { reg, carried }) =
                guard.frame_index(live, jump, private, access)
            {
                let operand = &live.effects[guard.head + 1].operand;
                if carried {
                    let seed = guard.head - 2;
                    out.extend_from_slice(&lines[next..seed]);
                    out.push(format!("    ld{reg} {}", live.effects[seed].operand));
                    out.push(lines[guard.head].clone());
                    out.push(format!("    de{reg}"));
                    guard.emit_branch(lines, live, &mut out);
                    out.push(format!("    st{reg} {operand}"));
                } else {
                    out.extend_from_slice(&lines[next..=guard.head]);
                    out.push(format!("    dec {operand}"));
                    guard.emit_branch(lines, live, &mut out);
                    out.push(format!("    ld{reg} {operand}"));
                }
                next = guard.step + 4;
            }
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
        fold_with_loads(source, result, preserved, true)
    }

    fn fold_with_loads(
        source: &str,
        result: StateSet,
        preserved: StateSet,
        ordinary: bool,
    ) -> Option<String> {
        let summary = CallSummary {
            preserved,
            ..CallSummary::default()
        };
        fold_with_summary(source, result, summary, ordinary)
    }

    fn fold_with_summary(
        source: &str,
        result: StateSet,
        summary: CallSummary,
        ordinary: bool,
    ) -> Option<String> {
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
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
            "upper" => Some(Location::Frame(2)),
            "port" | "table,x" | "table,y" | "table+1,y" | "keys,y" => Some(Location::Other),
            _ => None,
        };
        optimize(
            &lines,
            &live,
            &BTreeSet::from([0, 2]),
            &access,
            true,
            ordinary,
        )
        .map(|v| v.join("\n"))
    }

    #[test]
    fn a_private_byte_survives_a_join_without_a_second_home() {
        use StateSet as S;
        let code = "    ldx #6
top:
    asl upper
    rol slot
    bcs update
    lda alias
    cmp port
    bcc done
update:
    lda slot
    sbc port
    sta alias
    inc upper
done:
    dex
    bne top
    lda upper
    rts";
        let optimize = |s: &str| fold(s, S::A | S::C | S::V | S::N | S::Z, S::EMPTY);
        for op in ["rol", "ror", "asl", "lsr"] {
            let input = code.replace("rol slot", &format!("{op} slot"));
            let result = optimize(&input).unwrap();
            assert!(result.contains(&format!("lda alias\ntop:\n    asl upper\n    {op} a")));
            assert!(result.contains("bne top\n    sta alias\n    lda upper"));
            assert_eq!(result.matches("lda alias").count(), 1);
            assert!(!result.contains("lda slot"));
        }
        for bad in [
            code.replace("bcs update", "bcs outside")
                .replace("lda upper", "outside:\n    lda upper"),
            code.replace("ldx #6", "ldx #6\n    beq update"),
            code.replace("ldx #6", "ldx #6\n    jmp top"),
            code.replace("cmp port", "beq done"),
            code.replace("bcs update", "bcs done")
                .replace("lda upper", "sta result"),
            code.replace("inc upper", "inc alias"),
            code.replace("asl upper", "sta result"),
            code.replace("asl upper", "bmi done"),
            code.replace("cmp port", "cmp (ptr),y"),
            code.replace("inc upper", "jsr leaf"),
            code.replace("inc upper", "lda #3"),
            code.replace("sta alias", "sta result"),
            code.replace("bcs update", "sta result\n    bcs update"),
            code.replace("rol slot", "rol result"),
        ] {
            assert!(optimize(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn byte_backedge_keeps_the_entry_guard_but_falls_through_on_zero() {
        use StateSet as S;
        let fold_step = |s: &str| fold(s, S::C | S::V | S::Z | S::N, S::EMPTY);
        for step in ["inc", "dec"] {
            let code = format!("head:\n    lda slot\n    beq done\nbody:\n    lda data\n    sta result\n    {step} alias\n    jmp head\ndone:\n    rts");
            assert_eq!(
                fold_step(&code).unwrap(),
                code.replace("jmp head", "bne body")
            );
            assert!(fold(&code, S::A, S::EMPTY).is_none());
            for reg in ['x', 'y'] {
                let transfer = format!("t{reg}a");
                let op = if step == "inc" { "in" } else { "de" };
                let reg_code = code
                    .replace("lda slot", &transfer)
                    .replace(&format!("{step} alias"), &format!("{op}{reg}"));
                assert_eq!(
                    fold_step(&reg_code).unwrap(),
                    reg_code.replace("jmp head", "bne body")
                );
                assert!(fold_step(
                    &reg_code.replace(&transfer, if reg == 'x' { "tya" } else { "txa" })
                )
                .is_none());
            }
            for bad in [
                code.replace("lda data", "adc data"),
                code.replace("lda slot", "lda upper"),
                code.replace("lda slot", "lda port"),
                code.replace("lda slot", "lda port\n    ora slot"),
                code.replace("jmp head", "jmp head\n    nop"),
                code.replace("beq done", "bne done"),
                code.replace("sta result", &"sta result\n    ".repeat(60)),
            ] {
                assert!(fold_step(&bad).is_none(), "{bad}");
            }
        }
    }

    #[test]
    fn post_test_keeps_the_counter_in_memory_across_reads() {
        use StateSet as S;
        let loop_body = "    sta slot\ntop:\n    tay\n    lda (p),y\n    sta result\n    inc alias\ntest:\n    lda slot\n    bne top\ndone:\n    rts";
        let expected = "    sta slot\n    tay\ntop:\n    lda (p),y\n    sta result\n    iny\n    sty alias\ntest:\n    bne top\ndone:\n    rts";
        let flags = S::N | S::Z | S::C | S::V;
        assert_eq!(fold(loop_body, flags, S::EMPTY).unwrap(), expected);
        let far = loop_body.replace("bne top", "beq done\n    jmp top");
        assert_eq!(
            fold(&far, flags, S::EMPTY).unwrap(),
            expected.replace("bne top", "beq done\n    jmp top")
        );
        let x = loop_body
            .replace("tay", "tax")
            .replace("lda (p),y", "lda data,x")
            .replace("inc", "dec");
        assert!(fold(&x, flags, S::EMPTY)
            .unwrap()
            .contains("dex\n    stx alias"));
        for live in [S::A, S::Y] {
            assert!(fold(loop_body, live, S::EMPTY).is_none());
        }
        for bad in [
            loop_body.replace("sta result", "sta alias"),
            loop_body.replace("sta result", "sta (p),y"),
            loop_body.replace("sta result", "iny"),
            loop_body.replace("sta result", "jsr opaque"),
            loop_body.replace("lda (p),y", "adc data,y"),
            loop_body.replace("inc alias", "inc upper"),
            loop_body.replace("inc alias", "bcs test\n    inc alias"),
            loop_body
                .replace("sta slot", "beq inside\n    sta slot")
                .replace("sta result", "inside:\n    sta result"),
        ] {
            assert!(fold(&bad, flags, S::EMPTY).is_none(), "{bad}");
        }
    }

    #[test]
    fn step_flags_can_skip_a_private_word_test_but_never_its_zero_path() {
        use StateSet as S;
        let code = "start:\n    lda slot\n    ora upper\n    beq done\nbody:\n    lda #1\n    dec alias\n    jmp start\ndone:\n    rts";
        let result = fold(code, S::ALL, S::EMPTY).unwrap();
        assert_eq!(result, code.replace("jmp start", "bne body\n    jmp start"));
        for bad in [
            code.replace("ora upper", "ora port"),
            code.replace("dec alias", "dec result"),
            code.replace("dec alias", "dec alias\n    clc"),
            code.replace("lda #1", "adc #1"),
            code.replace("lda #1", "bmi done"),
            code.replace("lda #1", &"nop\n".repeat(140)),
        ] {
            assert!(fold(&bad, S::ALL, S::EMPTY).is_none(), "{bad}");
        }
    }

    const FIND: &str = "    ldx #16
top:
    txa
    beq done
body:
    dex
    lda table,x
    ldy slot
    cmp keys,y
    bne top
    lda flags,x
    beq top
    cmp #9
    bcs more
    lda #1
    rts
more:
    jmp top
done:
    lda #0
    rts";

    #[test]
    fn retain_a_key_only_on_the_direct_retry() {
        use StateSet as S;
        let run = |text: &str| fold(text, S::A, S::EMPTY).unwrap();
        let saved = run(FIND);
        assert!(saved.contains(
            "ldy slot\n    ldx #$10\ntop:\n    lda keys,y\nbody:\n    dex\n    bmi done\n    cmp table,x\n    bne body\n    lda flags,x\n    beq top"
        ), "{saved}");
        let key_first = FIND.replace(
            "lda table,x\n    ldy slot\n    cmp keys,y",
            "lda #8\n    cmp table,x",
        );
        let jump = key_first.replace("bne top", "beq hit\nretry:\n    jmp top\nhit:");
        let retry = run(&jump);
        assert!(retry.contains("top:\n    lda #8\nbody:"), "{retry}");
        assert!(
            retry.contains("cmp table,x\n    beq hit\nretry:\n    jmp body"),
            "{retry}"
        );
        let shared = jump.replace("bcs more", "bcs retry");
        assert!(!run(&shared).contains("jmp body"));
        let zero_exit = jump.replace("done:\n    lda #0", "done:");
        let saved = run(&zero_exit);
        assert!(
            saved.contains("jmp body") && saved.contains("done:\n    lda #$00\n    rts"),
            "{saved}"
        );
        let reverse = key_first
            .replace("ldx", "ldy")
            .replace("txa", "tya")
            .replace("dex", "dey")
            .replace(",x", ",y");
        let saved = run(&reverse);
        assert!(
            saved.contains("body:\n    dey\n    bmi done\n    cmp table,y\n    bne body"),
            "{saved}"
        );
    }

    #[test]
    fn reject_unproven_or_observable_search_changes() {
        use StateSet as S;
        let keeps_original =
            |s: &str| !fold(s, S::A, S::EMPTY).is_some_and(|text| text.contains("bne body"));
        let volatile = fold_with_loads(FIND, S::A, S::EMPTY, false).unwrap();
        assert!(volatile.contains("cmp keys,y") && !volatile.contains("bne body"));
        // Both operands may name the same object. The direct retry only
        // reads it, and a slow retry reloads the key after any changes.
        for key in ["table,y", "table+1,y"] {
            let same = FIND.replace("cmp keys,y", &format!("cmp {key}"));
            assert!(fold(&same, S::A, S::EMPTY).unwrap().contains("bne body"));
            let observed = fold_with_loads(&same, S::A, S::EMPTY, false).unwrap();
            assert!(!observed.contains("bne body"));
            assert!(observed.contains(&format!("cmp {key}")));
        }
        for changed in [
            FIND.replace("cmp keys,y", "cmp result"),
            FIND.replace("lda flags,x", "bcc done\n    lda flags,x"),
            FIND.replace("lda flags,x", "sta result\n    lda flags,x"),
            FIND.replace("lda flags,x", "adc #0"),
            FIND.replace("lda flags,x", "bmi done\n    lda flags,x"),
            FIND.replace("cmp keys,y", "cmp table,x"),
            FIND.replace("cmp keys,y", "cmp (ptr),y"),
            FIND.replace("lda table,x", "lda (ptr),y"),
            FIND.replace("lda flags,x", "iny\n    lda flags,x"),
            FIND.replace("ldx #16", "ldx #1"),
            FIND.replace("bne top", "bcs top"),
        ] {
            assert!(keeps_original(&changed), "{changed}");
        }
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
    fn frame_countdown_requires_a_private_counter_and_a_dead_exhaustion_result() {
        use StateSet as S;
        let source = "lda #128\nsta slot\ntop:\nlda alias\nbne body\nexit:\nrts\nbody:\nsec\nsbc #1\nsta slot\ntay\nlda data,y\njmp top";
        let expected = "    ldy #128\ntop:\n    dey\n    bpl body\nexit:\nrts\nbody:\n    sty alias\nlda data,y\njmp top";
        let changed = |source: &str, live| fold(source, live, S::EMPTY);
        assert_eq!(changed(source, S::EMPTY).as_deref(), Some(expected));
        let early = source.replace("sta slot\ntay", "tay\nsta slot");
        assert_eq!(changed(&early, S::EMPTY).as_deref(), Some(expected));
        for late in ["sta result", "sty slot", "sta slot,y"] {
            let other = early.replace("tay\nsta slot", &format!("tay\n{late}"));
            assert!(changed(&other, S::EMPTY).is_none(), "{other}");
        }
        let short = source
            .replace("bne body\nexit:\nrts", "beq exit")
            .replace("tay\nlda data,y", "tax\nlda data,x")
            + "\nexit:\nrts";
        assert!(changed(&short, S::EMPTY)
            .unwrap()
            .contains("    dex\n    bmi exit\nbody:\n    stx alias"));
        // An observable Y on the empty path needs the frame-only variant.
        assert!(changed(source, S::Y)
            .unwrap()
            .contains("    dec alias\n    bpl body\nexit:\nrts\nbody:\n    ldy alias"));
        for result in [S::A, S::N, S::Z, S::C, S::V] {
            assert!(changed(source, result).is_none());
        }
        for invalid in [
            source.replace("#128", "#0"),
            source.replace("#128", "#129"),
            source.replace("lda alias", "lda result"),
            source.replace("slot", "port").replace("alias", "port"),
            source.replace("sbc #1", "sbc #2"),
            source.replace("rts", "jmp out") + "\nout:\nlda slot\nrts",
            format!("sed\n{source}"),
            format!("plp\n{source}"),
            format!("bcc top\n{source}"),
            format!("bcc body\n{source}"),
        ] {
            assert!(changed(&invalid, S::EMPTY).is_none(), "{invalid}");
        }
        for effect in [
            "sta slot",
            "stx alias",
            "sta (addr),y",
            "jsr leaf",
            "bvc top",
            "bcc top",
            "sta result",
        ] {
            let body = source.replace("lda data,y", &format!("{effect}\nlda data,y"));
            assert!(changed(&body, S::EMPTY).is_none(), "{body}");
        }
    }

    #[test]
    fn every_retry_can_restore_the_counter_from_a_load_or_a_call_argument() {
        use StateSet as S;
        let text = "lda #12\nsta slot\ntop:\nlda slot\nbne body\nexit:\nrts\nbody:\nsec\nsbc #1\nsta slot\ntax\nlda table,x\nbeq top\nbpl next\nldy alias\ntya\njsr leaf\njmp top\nnext:\nldx alias\ntxa\njsr leaf\njmp top";
        let summary = CallSummary {
            isolated: true,
            copies_of_a: S::X,
            ..CallSummary::default()
        };
        let count = |source: &str, call| fold_with_summary(source, S::EMPTY, call, true).unwrap();
        assert!(count(text, summary).contains("    dex\n    bpl body"));
        let load = text.replace("jsr leaf", "ldx #0\nldx slot");
        assert!(count(&load, summary).contains("    dex\n    bpl body"));
        for wrong in [
            text.replace("ldy alias", "ldy result"),
            text.replace("tya", "lda #3"),
            text.replace("txa", "lda result"),
            text.replacen("jsr leaf", "jsr leaf\ninx", 1),
        ] {
            assert!(count(&wrong, summary).contains("    dec slot\n"), "{wrong}");
        }
        let other = CallSummary {
            copies_of_a: S::Y,
            ..summary
        };
        assert!(count(text, other).contains("    dec slot\n"));
        let aliases = CallSummary {
            isolated: false,
            ..summary
        };
        assert!(fold_with_summary(text, S::EMPTY, aliases, true).is_none());
    }

    #[test]
    fn frame_index_must_survive_all_continues_but_may_change_on_early_exits() {
        let scan = "lda #14\nsta slot\ntop:\nlda slot\nbne body\nexit:\nrts\nbody:\nsec\nsbc #1\nsta slot\ntay\nlda data,y\nbeq top\nbpl again\njsr leaf\nldy alias\nrts\nagain:\njmp top";
        let change = |source: &str| fold(source, StateSet::EMPTY, StateSet::EMPTY);
        let carried = change(scan).unwrap();
        assert!(carried.contains("    dey\n    bpl body"));
        assert!(carried.contains("    sty slot\nlda data,y"));
        assert!(carried.contains("jsr leaf\nldy alias\nrts"));
        for write in ["iny", "ldy result"] {
            let source = scan.replace("beq top", &format!("bne skip\n{write}\njmp top\nskip:"));
            let spilled = change(&source).unwrap();
            assert!(spilled.contains("    dec slot\n    bpl body"));
        }
        for write in ["jsr leaf", "stx alias", "sta (addr),y"] {
            let source = scan.replace(
                "jsr leaf\nldy alias\nrts",
                &format!("{write}\nbne top\nrts"),
            );
            assert!(change(&source).is_none(), "{write}");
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
    fn rotate_one_backedge_and_recreate_the_first_iteration_flags() {
        use StateSet as S;
        let once = SEARCH.replace("#128", "#1").replace("    bne top\n", "");
        let simple = fold(&once, S::ALL, S::EMPTY).unwrap();
        assert_eq!(
            simple,
            "    ldx #$00\nbody:\n    lda table,x\ntop:\n    dex\n    bpl body\ndone:\n    inx\n    txa\n    rts"
        );
        let flags = once.replace("    lda table,x", "    beq skip\n    lda table,x\nskip:");
        assert!(fold(&flags, S::EMPTY, S::EMPTY)
            .unwrap()
            .contains("    ldx #$00\nbody:\n    beq skip"));
        let stable = once
            .replace("#1", "#2")
            .replace("lda table,x", "ldy slot\n    lda table,x\n    cmp table,y");
        let code = fold(&stable, S::C, S::EMPTY).unwrap();
        assert!(code.starts_with("    ldy slot\n    ldx #$01\nbody:\n    lda table,x"));
        assert_eq!(code.matches("ldy slot").count(), 1);
        // A common continue edge must retain the old header test.
        assert!(fold(SEARCH, S::EMPTY, S::EMPTY)
            .unwrap()
            .contains("bmi done"));
    }

    #[test]
    fn keep_the_short_guard_if_the_new_backedge_would_be_out_of_range() {
        use StateSet as S;
        // LDA abs,Y and JSR each occupy three bytes. The decrement and
        // branch occupy another three. A -128 displacement is legal.
        for (padding, rotate) in [(119, true), (120, false)] {
            let code = LONG.replace(
                "    jsr leaf",
                &format!("{}    jsr leaf", "    clc\n".repeat(padding)),
            );
            let body = fold(&code, S::EMPTY, S::Y).unwrap();
            assert_eq!(body.contains("jmp top"), !rotate);
            assert_eq!(body.starts_with("    ldy #$07"), rotate);
        }
    }

    #[test]
    fn long_loop_needs_preserved_index_and_dead_exit_state() {
        use StateSet as S;
        let out = fold(LONG, S::EMPTY, S::Y).unwrap();
        assert!(out.starts_with("    ldy #$07\nbody:\n    lda table,y"));
        assert!(out.ends_with("top:\n    dey\n    bpl body\nexit:\n    rts"));
        assert!(fold(LONG, S::EMPTY, S::X).is_none());
        for result in [S::A, S::N, S::Y, S::Z] {
            assert!(fold(LONG, result, S::Y).is_none());
        }
        assert!(fold(&LONG.replace("rts", "jmp top"), S::EMPTY, S::Y).is_none());
    }
}
