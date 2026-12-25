//! Move a loop test to its backedge. Keep the entry jump unless the
//! first comparison is proved to pass.
//!
//! Move the original load and comparison to the backedge. All branches to
//! the old header still execute that test. Only the fallthrough from the
//! initializer may bypass it. No assumption about the step, other exits or
//! the counter's value after a call is needed for rotation. A separate,
//! stronger proof permits a private, biased counter and a zero-flag test.
use super::register_alloc::{Facts, Location};
use super::register_constants::immediate;
use super::register_liveness::Analysis;
#[cfg(test)]
use super::Program;
use super::{finish, register_globals, Frame, Function};
use crate::machine::{Flow, MemoryEffect, Opcode, StateSet};
use std::collections::BTreeSet;

struct Rotation<'a> {
    seed: usize,
    store: usize,
    byte: usize,
    head: usize,
    branch: usize,
    body_at: usize,
    body: &'a str,
}

/// Find the literal supplying the counter. Other stores of the same A
/// (for example, a zeroed sum) must keep the original literal. A separate
/// cursor initializer may also intervene before the first comparison.
fn counter_seed(
    live: &Analysis,
    facts: &Facts,
    head: usize,
    byte: usize,
) -> Option<(usize, usize)> {
    let mut end = head;
    loop {
        let store = end.checked_sub(1)?;
        let mut at = store;
        let mut found = None;
        while live.effects[at].opcode == Some(Opcode::Sta) {
            // Earlier stores of the same accumulator do not affect
            // the last one. Keep them in order even when biasing the
            // counter requires loading a different literal afterwards.
            if found.is_some() {
                at = at.checked_sub(1)?;
                continue;
            }
            let Location::Frame(written) = facts.location(&live.effects[at].operand, true)? else {
                return None;
            };
            if written == byte {
                found = Some(at);
            }
            at = at.checked_sub(1)?;
        }
        let init = &live.effects[at];
        if at == store || init.opcode != Some(Opcode::Lda) || !init.operand.starts_with('#') {
            return None;
        }
        if let Some(counter) = found {
            return Some((at, counter));
        }
        end = at;
    }
}

fn body_label<'a>(
    lines: &'a [String],
    live: &Analysis,
    branch: usize,
    jump: usize,
) -> Option<&'a str> {
    let [next, exit] = *live.successors[branch].as_slice() else {
        return None;
    };
    if next != branch + 1
        || exit <= jump
        || !lines[jump + 1..=exit].iter().all(|s| s.ends_with(':'))
    {
        return None;
    }
    lines[next].trim().strip_suffix(':')
}

/// Move a short pre-test with its original entry jump. This keeps every
/// read and write in execution order, including the terminating byte of
/// a sentinel scan. A word comparison can also have a private join.
fn entry_guard<'a>(
    lines: &'a [String],
    live: &Analysis,
    head: usize,
    jump: usize,
) -> Option<(usize, &'a str, &'static str)> {
    use Opcode::*;
    let ops = &live.effects;
    // Do not move the zero test of a counter. The update itself can
    // supply those flags in the later countdown selection.
    let stop = jump.min(head + 8);
    for branch in head + 1..stop {
        if ops[branch].flow != Flow::Next {
            if ops[branch].opcode == Some(Beq)
                && matches!(ops[branch - 1].opcode, Some(Cmp | Cpx | Cpy))
            {
                return Some((branch, body_label(lines, live, branch, jump)?, "bne"));
            }
            break;
        }
    }
    let high = head + 1 + usize::from(ops[head + 1].opcode == Some(Lda));
    let branch = high + 5;
    if branch + 1 >= jump
        || ops[high].opcode != Some(Cmp)
        || ops[high + 1].opcode != Some(Bne)
        || ops[high + 2].opcode != Some(Lda)
        || ops[high + 3].opcode != Some(Cmp)
        || lines[high + 4].trim().strip_suffix(':')? != ops[high + 1].operand
        || ops[branch].opcode != Some(Bcs)
    {
        return None;
    }
    Some((branch, body_label(lines, live, branch, jump)?, "bcc"))
}

/// A rotated loop may set up the same immediate index on every trip.
/// If the backedge already supplies it, set it up only on entry. The
/// test and any zero-trip exit must not observe the index or the flags.
fn entry_index(live: &Analysis, head: usize, branch: usize, jump: usize) -> Option<usize> {
    let ops = &live.effects;
    let at = (branch + 1..jump).find(|&i| {
        matches!(ops[i].opcode, Some(Opcode::Ldx | Opcode::Ldy))
            && immediate(&ops[i].operand).is_some()
    })?;
    let reg = if ops[at].opcode == Some(Opcode::Ldx) {
        StateSet::X
    } else {
        StateSet::Y
    };
    let nz = StateSet::N | StateSet::Z;
    if live.live_in[head].intersects(reg | nz) || live.live_out[at].intersects(nz) {
        return None;
    }
    // A jump to any point before the load would bypass its new home.
    let pred = live.predecessors()?;
    if (head + 1..=at).any(|i| {
        pred[i].iter().any(|&p| p < head || p >= i) || i != at && ops[i].writes.intersects(reg)
    }) {
        return None;
    }
    // Stop at a join, call or intervening definition. The candidate
    // itself can be the final definition of the index.
    let last = ops[at..jump]
        .iter()
        .rev()
        .find(|op| op.writes.intersects(reg) || op.flow != Flow::Next || op.opcode.is_none())?;
    (last.opcode == ops[at].opcode && last.operand == ops[at].operand).then_some(at)
}

fn rotation<'a>(
    lines: &'a [String],
    live: &Analysis,
    private: &BTreeSet<usize>,
    facts: &Facts,
    head: usize,
    jump: usize,
) -> Option<Rotation<'a>> {
    use Opcode::*;
    if head < 2 || head + 4 >= jump {
        return None;
    }
    let effects = &live.effects;
    let load = &effects[head + 1];
    let cmp = &effects[head + 2];
    let branch = head + 3;
    if load.opcode != Some(Lda) || cmp.opcode != Some(Cmp) {
        return None;
    }
    // The assembler can only decide the distance after allocating the
    // frame. A long guard branches over a jump to the same loop exit.
    let body_at = match effects[branch].opcode? {
        Bcs => {
            body_label(lines, live, branch, jump)?;
            branch + 1
        }
        Bcc if branch + 3 < jump => {
            let skip = branch + 1;
            let body = branch + 3;
            let [exit] = *live.successors[skip + 1].as_slice() else {
                return None;
            };
            if live.successors[branch] != [skip, body]
                || !lines[skip].ends_with(':')
                || effects[skip + 1].opcode != Some(Jmp)
                || lines[exit].trim().strip_suffix(':') != Some(effects[skip + 1].operand.as_str())
                || exit <= jump
                || !lines[jump + 1..=exit].iter().all(|s| s.ends_with(':'))
            {
                return None;
            }
            body
        }
        _ => return None,
    };
    let Location::Frame(byte) = facts.location(&load.operand, false)? else {
        return None;
    };
    let (seed, store) = counter_seed(live, facts, head, byte)?;
    if immediate(&effects[seed].operand)? >= immediate(&cmp.operand)? {
        return None;
    }
    // Other stores of the same literal leave A intact. A later cursor
    // initializer can replace it before the body uses the counter.
    if !private.contains(&byte)
        || (live.live_in[body_at].intersects(StateSet::A)
            && effects[store + 1..head]
                .iter()
                .any(|op| op.writes.intersects(StateSet::A)))
        || live.live_in[body_at].intersects(StateSet::N | StateSet::Z)
    {
        return None;
    }
    let body = lines[body_at].trim().strip_suffix(':')?;
    Some(Rotation {
        seed,
        store,
        byte,
        head,
        branch,
        body_at,
        body,
    })
}

/// Retain the long form until final placement can shorten it. The old
/// jump label is still an entry to exactly the same exit.
fn backedge(
    out: &mut Vec<String>,
    lines: &[String],
    branch: usize,
    body_at: usize,
    repeat: &str,
    body: &str,
) {
    if body_at == branch + 1 {
        out.push(format!("    {repeat} {body}"));
    } else {
        let skip = &lines[branch + 1];
        let exit = skip.trim().trim_end_matches(':');
        let stop = if repeat == "bcc" { "bcs" } else { "beq" };
        out.push(format!("    {stop} {exit}"));
        out.push(format!("    jmp {body}"));
        out.push(skip.clone());
    }
}

impl Rotation<'_> {
    /// Isolation separates the target of an indirect access from the
    /// counter, but fetching its address still reads two bytes. Reject
    /// unknown pointer expressions, including pre-indexed addresses.
    fn reads_pointer_byte(&self, operand: &str, facts: &Facts) -> bool {
        let Some(ptr) = operand.strip_prefix('(') else {
            return false;
        };
        let base = ptr.strip_suffix("),y").or_else(|| ptr.strip_suffix(')'));
        match base.and_then(|s| facts.location(s, false)) {
            Some(Location::Frame(lo)) => self.byte == lo || self.byte == lo + 1,
            Some(Location::Other) => false,
            None => true,
        }
    }

    /// Recover an INC scheduled before independent cursor arithmetic.
    /// Moving it to the latch can change N/Z, so the old flags must be
    /// dead. Every path after INC must reach the jump and every memory
    /// access crossed must name a different physical frame byte.
    fn increment(&self, live: &Analysis, facts: &Facts, jump: usize) -> Option<usize> {
        for at in (self.body_at..jump).rev() {
            let e = &live.effects[at];
            if !matches!(e.flow, Flow::Next | Flow::Branch)
                || live.successors[at].iter().any(|&to| to <= at || to > jump)
            {
                return None;
            }
            if e.memory == MemoryEffect::None {
                continue;
            }
            let Location::Frame(byte) = facts.access(e)? else {
                return None;
            };
            if byte == self.byte {
                return (e.opcode == Some(Opcode::Inc)
                    && !live.live_out[at].intersects(StateSet::N | StateSet::Z))
                .then_some(at);
            }
        }
        None
    }

    /// No entry can bypass the new seed, and every path that repeats
    /// the loop must execute the one increment. Follow early exits until
    /// the byte is killed or the function returns.
    fn closed(&self, live: &Analysis, facts: &Facts, increment: usize, jump: usize) -> bool {
        let mut exits = Vec::new();
        for (at, next) in live.successors.iter().enumerate() {
            for &to in next {
                if (self.seed + 1..=jump).contains(&to) {
                    if at == jump && to == self.head {
                        continue;
                    }
                    if !(self.seed..jump).contains(&at)
                        || to <= at
                        || to > increment && at < increment
                    {
                        return false;
                    }
                } else if (self.seed..=jump).contains(&at) {
                    exits.push(to);
                }
            }
        }
        let mut seen = BTreeSet::new();
        while let Some(at) = exits.pop() {
            if !seen.insert(at) {
                continue;
            }
            let e = &live.effects[at];
            if self.reads_pointer_byte(&e.operand, facts) {
                return false;
            }
            if facts.access(e) == Some(Location::Frame(self.byte)) {
                if !matches!(e.opcode, Some(Opcode::Sta | Opcode::Stx | Opcode::Sty)) {
                    return false;
                }
            } else {
                exits.extend(&live.successors[at]);
            }
        }
        true
    }

    /// With a positive byte trip count, i - limit first reaches zero on
    /// the final INC. The body and exit must not consume A or the flags
    /// from the original comparison. Keep the ordinary rotation otherwise.
    fn biased(
        &self,
        lines: &[String],
        live: &Analysis,
        facts: &Facts,
        f: &Function,
        frame: &Frame,
        jump: usize,
    ) -> Option<Vec<String>> {
        use Opcode::*;
        let effects = &live.effects;
        let body = self.body_at;
        let end = self.increment(live, facts, jump)?;
        let slot = Some(Location::Frame(self.byte));
        let changed = StateSet::A | StateSet::N | StateSet::Z | StateSet::C;
        if !frame.isolated
            // A following store still needs the original literal.
            || effects[self.store + 1].opcode == Some(Sta)
            || live.live_in[body].intersects(changed)
            || live.live_in[jump + 1].intersects(changed)
            || !frame.locals.iter().enumerate().any(|(id, &offset)| {
                frame.base + offset == self.byte
                    && f.locals[id].size == 1
                    && !f.params.contains(&id)
            })
            || !self.closed(live, facts, end, jump)
        {
            return None;
        }
        let limit = immediate(&effects[self.head + 2].operand)?;
        let initial = immediate(&effects[self.seed].operand)?.wrapping_sub(limit);
        let mut result = Vec::new();
        if self.store != self.seed + 1 {
            result.extend_from_slice(&lines[self.seed..self.store]);
        }
        result.push(format!("    lda #{initial}"));
        result.extend_from_slice(&lines[self.store..self.head]);
        let mut recovered = false;
        let mut at = body;
        while at < end {
            let op = &effects[at];
            if self.reads_pointer_byte(&op.operand, facts) {
                return None;
            }
            if facts.access(op) != slot {
                result.push(lines[at].clone());
                at += 1;
                continue;
            }
            // (i - limit) + (k + limit) gives the same low byte and
            // N/Z, including wrap. Carry and overflow can differ.
            if op.opcode == Some(Lda) && effects[at + 1].opcode == Some(Adc) {
                let add = immediate(&effects[at + 1].operand)?.wrapping_add(limit);
                if live.live_out[at + 1].intersects(StateSet::C | StateSet::V) {
                    return None;
                }
                result.extend([lines[at].clone(), format!("    adc #{add}")]);
                at += 2;
                continue;
            }
            // Limit code growth to one return path per loop.
            if recovered {
                return None;
            }
            self.recover_index(live, facts, at, limit, &mut result)?;
            recovered = true;
            at += 1;
        }
        result.extend_from_slice(&lines[end + 1..jump]);
        result.push(lines[end].clone());
        backedge(
            &mut result,
            lines,
            self.branch,
            self.body_at,
            "bne",
            self.body,
        );
        Some(result)
    }

    /// Reconstruct the original X or Y argument only on an early return.
    /// The addition needs A, so place it before any other direct argument
    /// loads. Do not cross a branch, an indexed load or a use of the slot.
    fn recover_index(
        &self,
        live: &Analysis,
        facts: &Facts,
        at: usize,
        limit: u8,
        result: &mut Vec<String>,
    ) -> Option<()> {
        use Opcode::*;
        let body = self.body_at;
        let slot = Some(Location::Frame(self.byte));
        let effects = &live.effects;
        let op = &effects[at];
        if effects[at + 1].opcode != Some(Jsr)
            || effects[at + 2].opcode != Some(Rts)
            || live.live_out[at].intersects(StateSet::C | StateSet::V | StateSet::N | StateSet::Z)
        {
            return None;
        }
        let transfer = match op.opcode? {
            Ldx => "    tax",
            Ldy => "    tay",
            _ => return None,
        };
        let mut start = at;
        while live.live_in[start].intersects(StateSet::A) {
            start = start.checked_sub(1)?;
            let prev = &effects[start];
            if start < body
                || !matches!(prev.opcode, Some(Lda | Ldx | Ldy))
                || prev.opcode == op.opcode
                || !(prev.operand.starts_with('#')
                    || facts.location(&prev.operand, false).is_some())
                || facts.access(prev) == slot
            {
                return None;
            }
        }
        let pos = result.len().checked_sub(at - start)?;
        result.splice(
            pos..pos,
            [
                format!("    lda {}", op.operand),
                "    clc".into(),
                format!("    adc #{limit}"),
                transfer.into(),
            ],
        );
        Some(())
    }
}

pub(super) fn optimize(
    lines: &[String],
    live: &Analysis,
    private: &BTreeSet<usize>,
    facts: &Facts,
    f: &Function,
    frame: &Frame,
) -> Option<String> {
    if !live.all_known() {
        return None;
    }
    let allow_first_test_removal = !private.is_empty() && register_globals::ordinary_loads(f);
    let mut start = 0;
    let mut out = Vec::new();
    for (jump, effect) in live.effects.iter().enumerate() {
        if effect.opcode != Some(Opcode::Jmp) {
            continue;
        }
        let [head] = *live.successors[jump].as_slice() else {
            continue;
        };
        if head == 0
            || head < start
            || head >= jump
            || lines[head].trim().strip_suffix(':') != Some(effect.operand.as_str())
        {
            continue;
        }
        let mut guard_start = head + 1;
        let mut preload = None;
        let body_at;
        let (branch, body, repeat) = if let Some(guard) = entry_guard(lines, live, head, jump) {
            out.extend_from_slice(&lines[start..head]);
            // The fallthrough from the rotated body already has the
            // stored byte in A. Only the initial jump needs this reload.
            let load = &live.effects[head + 1];
            let store = &live.effects[jump - 1];
            let closed =
                live.effects[head - 1].flow == Flow::Next && live.incoming_counts()[head] == 2;
            if closed
                && load.opcode == Some(Opcode::Lda)
                && store.opcode == Some(Opcode::Sta)
                && store.operand == load.operand
                && facts.private_byte(&load.operand, private)
                && !live.live_out[head + 1].intersects(StateSet::N | StateSet::Z)
            {
                out.push(lines[head + 1].clone());
                guard_start = head + 2;
            }
            if closed {
                preload = entry_index(live, head, guard.0, jump);
                if let Some(i) = preload {
                    out.push(lines[i].clone());
                }
            }
            out.push(lines[jump].clone());
            body_at = guard.0 + 1;
            guard
        } else if allow_first_test_removal {
            let Some(plan) = rotation(lines, live, private, facts, head, jump) else {
                continue;
            };
            if plan.seed < start {
                continue;
            }
            if let Some(scan) = plan.biased(lines, live, facts, f, frame, jump) {
                out.extend_from_slice(&lines[start..plan.seed]);
                out.extend(scan);
                start = jump + 1;
                continue;
            }
            out.extend_from_slice(&lines[start..head]);
            // The original unsigned first test passed, so C was clear.
            // Every subsequent entry from the latch still has that carry.
            if live.live_in[plan.body_at].intersects(StateSet::C) {
                out.push("    clc".into());
            } else if live.effects[plan.body_at + 1].opcode == Some(Opcode::Clc)
                && live.incoming_counts()[plan.body_at] == 1
            {
                preload = Some(plan.body_at + 1);
                out.push(lines[plan.body_at + 1].clone());
            }
            body_at = plan.body_at;
            (plan.branch, plan.body, "bcc")
        } else {
            continue;
        };
        if let Some(i) = preload {
            out.extend_from_slice(&lines[body_at..i]);
            out.extend_from_slice(&lines[i + 1..jump]);
        } else {
            out.extend_from_slice(&lines[body_at..jump]);
        }
        out.push(lines[head].clone());
        out.extend_from_slice(&lines[guard_start..branch]);
        backedge(&mut out, lines, branch, body_at, repeat, body);
        start = jump + 1;
    }
    if start == 0 {
        return None;
    }
    out.extend_from_slice(&lines[start..]);
    let mut text = out.join("\n");
    text.push('\n');
    finish::branches_fit(&text).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::super::register_liveness;
    use super::*;

    const SOURCE: &str = "lda #0
sta __eb_frames+1
head:
lda __eb_frames+1
cmp #10
bcs done
body:
inc __eb_frames+1
jmp head
done:
rts";

    fn run(source: &str) -> Option<String> {
        trial(source, false, StateSet::A)
    }

    fn trial(source: &str, isolated: bool, returns: StateSet) -> Option<String> {
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let live =
            register_liveness::analyze(&lines, &Default::default(), &Default::default(), returns);
        let f = Function {
            name: "scan".into(),
            params: vec![],
            return_type: None,
            locals: vec![super::super::Local {
                name: "index".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            }],
            values: vec![],
            instructions: vec![],
        };
        let frame = Frame {
            size: 4,
            isolated,
            locals: vec![1],
            ..Frame::default()
        };
        optimize(
            &lines,
            &live,
            &BTreeSet::from([1]),
            &Facts::new(&Program::default(), &f, &frame),
            &f,
            &frame,
        )
    }

    #[test]
    fn preload_an_index_only_if_the_backedge_restores_it() {
        let source = "clc\nhead:\nlda __eb_frames+1\ncmp #0\nbeq end\nbody:\nldy #3\nlda (src),y\nsta __eb_frames+1\njmp head\nend:\nrts";
        let moved = "clc\nlda __eb_frames+1\nldy #3\njmp head\nbody:\nlda (src),y\nsta __eb_frames+1\nhead:\ncmp #0\n    bne body\nend:\nrts\n";
        assert_eq!(run(source).unwrap(), moved);
        let x = |s: &str| s.replace("ldy", "ldx").replace("(src),y", "src,x");
        assert_eq!(run(&x(source)).unwrap(), x(moved));
        let restored = source.replace(
            "sta __eb_frames+1",
            "ldy slot\nand table,y\nldy #3\nsta __eb_frames+1",
        );
        assert!(run(&restored).unwrap().contains("ldy #3\njmp head"));
        for bad in [
            source.replace("lda (src),y", "php\nplp\nlda (src),y"),
            source.replace("cmp #0", "dey\ncmp #0"),
            source.replace("jmp head", "ldy #4\njmp head"),
            source.replace("jmp head", "iny\njmp head"),
            source.replace("clc", "bmi body\nclc"),
            source.replace("clc", "bne head\nclc"),
            source.replace("jmp head", "after:\njmp head"),
        ] {
            assert!(run(&bad).unwrap().contains("body:\nldy #3"), "{bad}");
        }
        assert!(trial(source, false, StateSet::Y)
            .unwrap()
            .contains("body:\nldy #3"));
    }

    #[test]
    fn guard_can_take_the_last_store_in_a_only_on_a_closed_backedge() {
        let text = "clc\nhead:\nlda __eb_frames+1\ncmp #5\nbeq done\nbody:\nadc #1\nsta __eb_frames+1\njmp head\ndone:\nrts";
        let moved = run(text).unwrap();
        assert!(moved.starts_with("clc\nlda __eb_frames+1\njmp head\nbody:"));
        assert!(moved.contains("sta __eb_frames+1\nhead:\ncmp #5"));
        for bad in [
            text.replace("__eb_frames+1", "port"),
            text.replace("sta __eb_frames+1", "sta __eb_frames+2"),
            text.replace("sta __eb_frames+1", "stx __eb_frames+1"),
            text.replace("cmp #5", "php\nplp\ncmp #5"),
            text.replace("clc", "bmi head\nclc"),
            text.replace("clc", "jmp head"),
            text.replace("jmp head", "lda #9\njmp head"),
        ] {
            let rotated = run(&bad).unwrap();
            assert!(rotated.contains("head:\nlda "), "{bad}\n{rotated}");
        }
    }

    #[test]
    fn sentinel_guard_keeps_its_entry_and_the_last_read() {
        let text = "ldy #0\nscan:\nlda (ptr),y\nsta sample\ncmp #42\nbeq done\ncopy:\nsta data,y\niny\njmp scan\ndone:\nrts";
        assert_eq!(run(text).unwrap(), "ldy #0\njmp scan\ncopy:\nsta data,y\niny\nscan:\nlda (ptr),y\nsta sample\ncmp #42\n    bne copy\ndone:\nrts\n");
        for bad in [
            text.replace("sta sample", "bmi done"),
            text.replace("jmp scan", "jmp scan\nsta sample"),
            text.replace("sta data,y", &"nop\n".repeat(124)),
            text.replace("cmp #42", "and #42"),
        ] {
            assert!(run(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn word_guard_runs_before_entry_and_after_every_iteration() {
        let source = "lda $3124\nhead:\ncmp $3151\nbne joined\nlda $3123\ncmp $3150\njoined:\nbcs done\nbody:\nsta $8123\nlda $3124\njmp head\ndone:\nrts";
        assert!(run(source.split_once('\n').unwrap().1).is_none());
        for load in ["", "lda $3124\n"] {
            let text = source.replace("head:\n", &format!("head:\n{load}"));
            let result = run(&text).unwrap();
            assert!(result.contains(&format!(
                "jmp head\nbody:\nsta $8123\nlda $3124\nhead:\n{load}cmp $3151"
            )));
            assert!(result.contains("joined:\n    bcc body\ndone:"));
        }
        for (old, new) in [
            ("bne joined", "bne body"),
            ("bcs done", "bcc done"),
            ("jmp head", "jmp head\nsta $8124"),
            ("body:", ""),
            ("jmp head", "jmp (head)"),
        ] {
            assert!(run(&source.replace(old, new)).is_none(), "{new}");
        }
        assert!(run(&source.replace("sta $8123", &"nop\n".repeat(128))).is_none());
    }

    #[test]
    fn bias_needs_a_single_update_and_dead_exit_state() {
        let biased = |text: &str, isolated, returns| {
            trial(text, isolated, returns).is_some_and(|s| s.contains("bne body"))
        };
        let source = SOURCE.replace("lda #0", "lda #4");
        let no_flags = StateSet::D;
        assert!(biased(&source, true, no_flags));
        assert!(!biased(&source, false, no_flags));
        let output = trial(&source, true, no_flags).unwrap();
        assert!(output.contains("lda #250"));
        assert!(!output.contains("cmp #10"));
        for live in [StateSet::A, StateSet::N, StateSet::Z, StateSet::C] {
            assert!(!biased(&source, true, live));
        }
        for (old, new) in [
            ("inc __eb_frames+1", "inc __eb_frames+2"),
            ("body:", "body:\ninc __eb_frames+1"),
            ("body:", "body:\nsta __eb_frames+1"),
            ("body:", "body:\nldx scan__local0"),
            ("body:", "body:\nsta __eb_frames+2"),
            ("done:", "done:\nldx scan__local0"),
            ("done:", "done:\nbeq body"),
        ] {
            let text = source.replace(old, new);
            assert!(!biased(&text, true, no_flags), "{new}");
        }
        let skip = source
            .replace("body:", "body:\njmp skip")
            .replace("jmp head", "skip:\njmp head");
        assert!(!biased(&skip, true, no_flags));
    }

    #[test]
    fn move_increment_past_a_closed_pointer_step_but_keep_the_other_seed() {
        let source = SOURCE
            .replace("sta __eb_frames+1", "sta __eb_frames+0\nsta __eb_frames+1")
            .replace(
                "jmp head",
                "clc\nlda __eb_frames+2\nadc #5\nsta __eb_frames+2\nbcc added\ninc __eb_frames+3\nadded:\njmp head",
            );
        let body = trial(&source, true, StateSet::D).unwrap();
        assert!(body.contains("lda #0\nsta __eb_frames+0\n    lda #246\nsta __eb_frames+1"));
        assert!(body.contains("added:\ninc __eb_frames+1\n    bne body"));
        for (old, new) in [
            ("body:", "body:\njmp added"),
            ("clc", "beq added\nclc"),
            ("bcc added", "bcc done"),
            ("lda __eb_frames+2", "lda scan__local0"),
            ("sta __eb_frames+2", "sta (__eb_dst),y"),
            ("sta __eb_frames+1", "sta __eb_frames+1\nsta __eb_frames+2"),
        ] {
            let text = source.replace(old, new);
            assert!(
                !trial(&text, true, StateSet::D).is_some_and(|s| s.contains("bne body")),
                "{new}"
            );
        }
    }

    #[test]
    fn bias_cannot_change_either_byte_of_an_indirect_address() {
        for label in ["body:", "done:"] {
            for (operand, allowed) in [
                ("(__eb_frames+0),y", false),
                ("(__eb_frames+1),y", false),
                ("(scan__local0),y", false),
                ("(__eb_frames+0,x)", false),
                ("(__eb_frames+2),y", true),
            ] {
                let text = SOURCE.replace(label, &format!("{label}\nlda {operand}"));
                assert_eq!(
                    trial(&text, true, StateSet::D).is_some_and(|s| s.contains("bne body")),
                    allowed,
                    "{label} {operand}"
                );
            }
        }
    }

    #[test]
    fn folded_byte_offsets_cannot_change_live_carry_or_overflow() {
        let body = "body:\nclc\nlda __eb_frames+1\nadc #249";
        let source = SOURCE.replace("body:", body);
        let result = trial(&source, true, StateSet::D).unwrap();
        assert!(result.contains("adc #3"));
        assert!(result.contains("bne body"));
        for test in ["bcc done", "bvs done", "adc #1"] {
            let text = source.replace(body, &format!("{body}\n{test}"));
            assert!(!trial(&text, true, StateSet::D).is_some_and(|s| s.contains("bne body")));
        }
    }

    #[test]
    fn long_entry_preserves_the_exit_and_first_carry() {
        let far = SOURCE.replace("bcs done", "bcc body\nskip:\njmp done");
        for s in [SOURCE, far.as_str()] {
            for step in ["adc #7", "clc\nadc #7"] {
                let text = s.replace("body:", &format!("body:\n{step}"));
                let moved = run(&text).unwrap();
                assert!(moved.contains("clc\nbody:\nadc #7"), "{moved}");
                assert_eq!(moved.matches("clc").count(), 1);
            }
            let other = s
                .replace("lda #0", "bcs body\nlda #0")
                .replace("body:", "body:\nclc\nadc #1");
            assert!(run(&other).unwrap().contains("body:\nclc"));
        }
        let long = far.replace("body:", &format!("body:\n{}", "nop\n".repeat(170)));
        let plain = run(&long).unwrap();
        assert!(plain.contains("cmp #10\n    bcs skip\n    jmp body\nskip:\ndone:"));
        let biased = trial(&long, true, StateSet::D).unwrap();
        assert!(biased.contains("inc __eb_frames+1\n    beq skip\n    jmp body\nskip:\ndone:"));
        for (before, after) in [
            ("lda #0", "lda #10"),
            ("bcc body", "bcs body"),
            ("bcc body", "bcc done"),
            ("jmp done", "jmp body"),
            ("jmp done", "sta sensor\njmp done"),
            ("jmp head", "jmp head\nsta sensor"),
            ("body:", "body:\nbmi done"),
            ("body:", "body:\nbeq done"),
        ] {
            assert!(run(&far.replacen(before, after, 1)).is_none(), "{after}");
        }
    }

    #[test]
    fn enter_only_when_the_first_guard_passes_and_nz_are_dead() {
        let result = run(SOURCE).unwrap();
        assert!(result
            .contains("body:\ninc __eb_frames+1\nhead:\nlda __eb_frames+1\ncmp #10\n    bcc body"));
        for (old, new) in [
            ("lda #0", "lda #10"),
            ("lda #0", "lda #$ff"),
            ("lda #0", "lda __eb_frames+1"),
            ("cmp #10", "cmp #0"),
            ("sta __eb_frames+1", "sta __eb_frames+2"),
            ("body:", "body:\nbeq done"),
            ("body:", "body:\nbmi done"),
            ("jmp head", "jmp body"),
            ("jmp head", "jmp head\ninc __eb_frames+1"),
            ("bcs done", "bcc done"),
            ("bcs done", "bcs unknown"),
        ] {
            assert!(run(&SOURCE.replacen(old, new, 1)).is_none(), "{new}");
        }
        assert!(run(&SOURCE.replace("__eb_frames+1", "__eb_frames+2")).is_none());
        assert!(run(&SOURCE.replace("__eb_frames+1", "$9f23")).is_none());
    }

    #[test]
    fn rotate_through_other_stores_of_the_same_literal_without_biasing_them() {
        let shared = SOURCE.replace("head:", "sta __eb_frames+2\nhead:");
        let first = shared.replace("body:", "body:\nand #1");
        for s in [&shared, &first] {
            let body = trial(s, true, StateSet::EMPTY).unwrap();
            assert!(body.starts_with("lda #0\nsta __eb_frames+1\nsta __eb_frames+2\nbody:"));
            assert!(body.contains("cmp #10\n    bcc body"));
        }
        for later in [
            "lda #10\nsta __eb_frames+1",
            "lda #8\nsta __eb_frames+2",
            "sta (ptr),y",
        ] {
            assert!(run(&first.replace("head:", &format!("{later}\nhead:"))).is_none());
        }
    }

    #[test]
    fn last_counter_store_can_share_a_seed_with_external_stores() {
        let prefix = "lda #0\nsta $9f23\nsta $3800\n";
        let src = SOURCE.replace("lda #0\n", prefix);
        let plain = run(&src).unwrap();
        assert!(plain.starts_with(&format!("{prefix}sta __eb_frames+1\nbody:")));
        let biased = trial(&src, true, StateSet::EMPTY).unwrap();
        assert!(biased.starts_with(&format!("{prefix}    lda #246\nsta __eb_frames+1")));
        let alias = SOURCE.replace("head:", "sta (ptr),y\nhead:");
        assert!(run(&alias).is_none());
    }

    #[test]
    fn reject_long_backedges_and_moved_outgoing_branches() {
        // The backwards displacement includes INC abs, LDA abs, CMP imm
        // and the new BCC. Absolute sizing also covers zero-page placement.
        for n in [118, 119] {
            let text = SOURCE.replace("body:", &format!("body:\n{}", "nop\n".repeat(n)));
            assert_eq!(run(&text).is_some(), n == 118);
        }
        let escape = |n| {
            SOURCE.replace("body:", "body:\nlda #0\nbeq later").replace(
                "done:\nrts",
                &format!("done:\n{}later:\nrts", "nop\n".repeat(n)),
            )
        };
        assert!(run(&escape(117)).is_some());
        assert!(run(&escape(118)).is_none());
    }
}
