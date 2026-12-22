//! Rotate a pre-tested byte loop when its first test is known to pass.
//!
//! Move the original load and comparison to the backedge. All branches to
//! the old header still execute that test. Only the fallthrough from the
//! initializer bypasses it. No assumption about the step, other exits or
//! the counter's value after a call is needed.
use super::register_alloc::{Facts, Location};
use super::register_constants::immediate;
use super::register_liveness::Analysis;
use super::{finish, register_globals, Frame, Function, Program};
use crate::machine::{Opcode, StateSet};
use std::collections::BTreeSet;

struct Rotation<'a> {
    head: usize,
    branch: usize,
    body: &'a str,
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
    let init = &effects[head - 2];
    let store = &effects[head - 1];
    let load = &effects[head + 1];
    let cmp = &effects[head + 2];
    let branch = head + 3;
    let body = branch + 1;
    if init.opcode != Some(Lda)
        || store.opcode != Some(Sta)
        || load.opcode != Some(Lda)
        || load.operand != store.operand
        || cmp.opcode != Some(Cmp)
        || effects[branch].opcode != Some(Bcs)
        || immediate(&init.operand)? >= immediate(&cmp.operand)?
    {
        return None;
    }
    let Location::Frame(byte) = facts.location(&load.operand, false)? else {
        return None;
    };
    // A still contains the byte just stored. Only CMP's flags can differ
    // at the first iteration. Initial and repeated reads must be ordinary.
    if !private.contains(&byte)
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
    Some(Rotation { head, branch, body })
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
        let Some(plan) = rotation(
            lines,
            live,
            private,
            facts.get_or_insert_with(|| Facts::new(program, f, frame)),
            jump,
        ) else {
            continue;
        };
        if plan.head - 2 < start {
            continue;
        }
        out.extend_from_slice(&lines[start..plan.head]);
        out.extend_from_slice(&lines[plan.branch + 1..jump]);
        out.extend_from_slice(&lines[plan.head..plan.branch]);
        out.push(format!("    bcc {}", plan.body));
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
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let live = register_liveness::analyze(
            &lines,
            &Default::default(),
            &Default::default(),
            StateSet::A,
        );
        let f = Function {
            name: "scan".into(),
            params: vec![],
            return_type: None,
            locals: vec![],
            values: vec![],
            instructions: vec![],
        };
        let frame = Frame {
            size: 3,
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
