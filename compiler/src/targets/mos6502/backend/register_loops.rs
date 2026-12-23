//! Rotate a pre-tested byte loop when its first test is known to pass.
//!
//! Move the original load and comparison to the backedge. All branches to
//! the old header still execute that test. Only the fallthrough from the
//! initializer bypasses it. No assumption about the step, other exits or
//! the counter's value after a call is needed for rotation. A separate,
//! stronger proof permits a private, biased counter and a zero-flag test.
use super::register_alloc::{Facts, Location};
use super::register_constants::immediate;
use super::register_liveness::Analysis;
use super::{finish, register_globals, Frame, Function, Program};
use crate::machine::{Flow, MemoryEffect, Opcode, StateSet};
use std::collections::BTreeSet;

struct Rotation<'a> {
    seed: usize,
    store: usize,
    byte: usize,
    head: usize,
    branch: usize,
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
        let mut found = false;
        while live.effects[at].opcode == Some(Opcode::Sta) {
            let Location::Frame(written) = facts.location(&live.effects[at].operand, true)? else {
                return None;
            };
            if written == byte {
                // Only an index stored last may receive a new literal
                // without changing a following store of the original A.
                if at != store {
                    return None;
                }
                found = true;
            }
            at = at.checked_sub(1)?;
        }
        let init = &live.effects[at];
        if at == store || init.opcode != Some(Opcode::Lda) || !init.operand.starts_with('#') {
            return None;
        }
        if found {
            return Some((at, store));
        }
        end = at;
    }
}

fn rotation<'a>(
    lines: &'a [String],
    live: &Analysis,
    private: &BTreeSet<usize>,
    facts: &Facts,
    jump: usize,
) -> Option<Rotation<'a>> {
    use Opcode::*;
    let [head] = *live.successors[jump].as_slice() else {
        return None;
    };
    if head < 2
        || head + 4 >= jump
        || lines[head].trim().strip_suffix(':')? != live.effects[jump].operand
    {
        return None;
    }
    let effects = &live.effects;
    let load = &effects[head + 1];
    let cmp = &effects[head + 2];
    let branch = head + 3;
    let body = branch + 1;
    if load.opcode != Some(Lda) || cmp.opcode != Some(Cmp) || effects[branch].opcode != Some(Bcs) {
        return None;
    }
    let Location::Frame(byte) = facts.location(&load.operand, false)? else {
        return None;
    };
    let (seed, store) = counter_seed(live, facts, head, byte)?;
    if immediate(&effects[seed].operand)? >= immediate(&cmp.operand)? {
        return None;
    }
    // A still contains the byte just stored only for an adjacent seed.
    if !private.contains(&byte)
        || (store + 1 != head && live.live_in[body].intersects(StateSet::A))
        || live.live_in[body].intersects(StateSet::N | StateSet::Z | StateSet::C)
    {
        return None;
    }
    let [next, exit] = *live.successors[branch].as_slice() else {
        return None;
    };
    if next != body || exit <= jump || !lines[jump + 1..=exit].iter().all(|s| s.ends_with(':')) {
        return None;
    }
    let body = lines[body].trim().strip_suffix(':')?;
    Some(Rotation {
        seed,
        store,
        byte,
        head,
        branch,
        body,
    })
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
        for at in (self.branch + 1..jump).rev() {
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
        let body = self.branch + 1;
        let end = self.increment(live, facts, jump)?;
        let slot = Some(Location::Frame(self.byte));
        let changed = StateSet::A | StateSet::N | StateSet::Z | StateSet::C;
        if !frame.isolated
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
        result.extend([lines[end].clone(), format!("    bne {}", self.body)]);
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
        let body = self.branch + 1;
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
    program: &Program,
    f: &Function,
    frame: &Frame,
) -> Option<String> {
    if private.is_empty()
        || !register_globals::ordinary_loads(f)
        || live.effects.iter().any(|e| !e.known)
    {
        return None;
    }
    let mut facts = None;
    let mut start = 0;
    let mut out = Vec::new();
    for (jump, effect) in live.effects.iter().enumerate() {
        if effect.opcode != Some(Opcode::Jmp) || !live.successors[jump].iter().any(|&to| to < jump)
        {
            continue;
        }
        let facts = facts.get_or_insert_with(|| Facts::new(program, f, frame));
        let Some(plan) = rotation(lines, live, private, facts, jump) else {
            continue;
        };
        if plan.seed < start {
            continue;
        }
        out.extend_from_slice(&lines[start..plan.seed]);
        if let Some(scan) = plan.biased(lines, live, facts, f, frame, jump) {
            out.extend(scan);
        } else {
            out.extend_from_slice(&lines[plan.seed..plan.head]);
            out.extend_from_slice(&lines[plan.branch + 1..jump]);
            out.extend_from_slice(&lines[plan.head..plan.branch]);
            out.push(format!("    bcc {}", plan.body));
        }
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
            &Program::default(),
            &f,
            &frame,
        )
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
    fn enter_only_when_the_first_guard_passes_and_its_flags_are_dead() {
        let result = run(SOURCE).unwrap();
        assert!(result
            .contains("body:\ninc __eb_frames+1\nhead:\nlda __eb_frames+1\ncmp #10\n    bcc body"));
        for (old, new) in [
            ("lda #0", "lda #10"),
            ("lda #0", "lda #$ff"),
            ("lda #0", "lda __eb_frames+1"),
            ("cmp #10", "cmp #0"),
            ("sta __eb_frames+1", "sta __eb_frames+2"),
            ("body:", "body:\nadc #7"),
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
