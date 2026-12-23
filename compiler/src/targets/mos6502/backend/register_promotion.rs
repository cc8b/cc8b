//! Spill-free physical-byte promotion across the selected instruction CFG.
//!
//! A promoted byte has one X/Y home wherever its value is live, including loop
//! backedges and joins with different reaching stores. The original RAM layout
//! remains reserved. Only nonescaping scalar bytes accepted by register_flow
//! participate; unknown memory observations keep their canonical RAM homes.
use super::register_alloc::{Facts, Location};
use super::register_liveness::{Analysis, LineEffects};
use super::{Frame, Function, Program};
use crate::machine::{Flow, MemoryEffect, Opcode, State, StateSet};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_LINES: usize = 16_384;
const MAX_CANDIDATES: usize = 128;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub bytes_promoted: usize,
    pub instructions_replaced: usize,
    pub bytes_saved: usize,
    /// Static savings, including entry loads; loops multiply their own costs.
    pub cycles_saved: usize,
}

pub(super) struct Output {
    pub lines: Vec<String>,
    pub stats: Stats,
}

/// Frame bytes observable independently of direct references. A proven
/// indirect target is outside the frame, but its address is read from it.
enum Observation {
    None,
    Pointer(usize),
    Unknown,
}

impl Observation {
    fn includes(&self, byte: usize) -> bool {
        match *self {
            Self::None => false,
            Self::Pointer(lo) => (lo..=lo + 1).contains(&byte),
            Self::Unknown => true,
        }
    }
}

fn observer(effect: &LineEffects, facts: &Facts) -> Observation {
    if effect.known && effect.isolated_call {
        return Observation::None;
    }
    if let Some(lo) = facts.indirect_frame_pointer(effect) {
        return Observation::Pointer(lo);
    }
    if !effect.known
        || effect.flow == Flow::Call
        || effect.flow == Flow::Jump && effect.operand.starts_with('(')
        || !matches!(
            effect.memory,
            MemoryEffect::None | MemoryEffect::Stack { .. }
        ) && facts.access(effect).is_none()
    {
        Observation::Unknown
    } else {
        Observation::None
    }
}

/// Keep the simple, conservative straight-line flag proof at defining stores.
/// A join can still be promoted when its store has dead N/Z. The separate CFG
/// value pass has already removed its redundant loads before this stage runs.
/// Function lowering obeys the binary-mode ABI; BCD uses a software helper.
/// Native decimal lowering must add a D-sensitive proof here: NMOS ADC/SBC
/// decimal N/Z need not describe the adjusted accumulator value.
fn a_flags(analysis: &Analysis) -> Vec<bool> {
    let mut known = false;
    analysis
        .effects
        .iter()
        .map(|effect| {
            let before = known;
            if !effect.known
                || effect.flow != Flow::Next
                || effect.opcode.is_none() && effect.barrier
            {
                known = false;
            } else if effect.writes.intersects(StateSet::N | StateSet::Z) {
                known = effect.writes.contains(State::A)
                    || matches!(effect.opcode, Some(Opcode::Tax | Opcode::Tay));
            } else if effect.writes.contains(State::A) {
                known = false;
            }
            before
        })
        .collect()
}

#[derive(Clone)]
struct Candidate {
    references: Vec<usize>,
    index: Option<State>,
    live_in: Vec<bool>,
    live_out: Vec<bool>,
    operand: String,
    bytes_saved: usize,
    cycles_saved: usize,
}

fn candidate(
    byte: usize,
    references: &[usize],
    analysis: &Analysis,
    locations: &[Option<Location>],
    observers: &[Observation],
    flags: &[bool],
    predecessors: &[Vec<usize>],
) -> Option<Candidate> {
    // Leave straight-line ranges to the existing accumulator selector and
    // local allocator. Entry loads for such ranges can obstruct a cheaper
    // commuted expression. This pass handles the edges they cannot cross.
    let first = *references.first()?;
    let last = *references.last()?;
    if !analysis.effects[first..=last].iter().any(|effect| {
        matches!(effect.flow, Flow::Branch | Flow::Jump)
            || effect.opcode.is_none() && effect.barrier
    }) {
        return None;
    }
    let mut index = None;
    let mut reloads = 0;
    for &at in references {
        let flags_live = analysis.live_out[at].intersects(StateSet::N | StateSet::Z);
        match analysis.effects[at].opcode {
            Some(Opcode::Lda | Opcode::Inc | Opcode::Dec) => {}
            Some(Opcode::Sta) if flags[at] || !flags_live => {}
            Some(op @ (Opcode::Ldx | Opcode::Ldy)) if !flags_live => {
                // Prefer the original index register. Removing the reload
                // loses its N/Z result regardless of the chosen register.
                let register = if op == Opcode::Ldx {
                    State::X
                } else {
                    State::Y
                };
                if *index.get_or_insert(register) != register {
                    return None;
                }
                reloads += 1;
            }
            _ => return None,
        }
    }
    let n = analysis.effects.len();
    let mut used = vec![false; n];
    let mut defined = vec![false; n];
    for at in 0..n {
        let same = locations[at] == Some(Location::Frame(byte));
        let opcode = analysis.effects[at].opcode;
        used[at] = same && opcode != Some(Opcode::Sta);
        defined[at] = same && matches!(opcode, Some(Opcode::Sta | Opcode::Inc | Opcode::Dec));
    }
    let mut live_in = vec![false; n];
    let mut live_out = live_in.clone();
    let mut pending: VecDeque<_> = (0..n).rev().collect();
    let mut queued = vec![true; n];
    while let Some(at) = pending.pop_front() {
        queued[at] = false;
        let out = analysis.successors[at].iter().any(|&next| live_in[next]);
        let input = used[at] || out && !defined[at];
        live_out[at] = out;
        if input != live_in[at] {
            live_in[at] = input;
            for &prior in &predecessors[at] {
                if !queued[prior] {
                    queued[prior] = true;
                    pending.push_back(prior);
                }
            }
        }
    }
    // An observer may change a live cell as well as clobber its physical home.
    // A dead range alone is insufficient: an earlier promoted store can still
    // be observed through an unknown address after the last ordinary C use.
    // Track whether any removed write reaches each observer. There are no
    // writebacks in this pass, so that may-dirty fact persists to function exit.
    let mut dirty = vec![false; n];
    let mut pending: VecDeque<_> = (0..n).collect();
    let mut queued = vec![true; n];
    while let Some(at) = pending.pop_front() {
        queued[at] = false;
        if dirty[at] || defined[at] {
            for &next in &analysis.successors[at] {
                if !dirty[next] {
                    dirty[next] = true;
                    if !queued[next] {
                        queued[next] = true;
                        pending.push_back(next);
                    }
                }
            }
        }
    }
    // This admits an observer before a fresh definition (or after a read-only
    // range) without weakening the canonical-memory contract at that observer.
    if observers
        .iter()
        .enumerate()
        .any(|(at, access)| access.includes(byte) && (live_in[at] || live_out[at] || dirty[at]))
    {
        return None;
    }
    let entry = usize::from(live_in[0]);
    if entry != 0 && analysis.live_in[0].intersects(StateSet::N | StateSet::Z) {
        return None;
    }
    let bytes = references.len() * 2 + reloads;
    let cycles = 2 * reloads
        + references
            .iter()
            .map(|&at| {
                if matches!(analysis.effects[at].opcode, Some(Opcode::Inc | Opcode::Dec)) {
                    4
                } else {
                    2
                }
            })
            .sum::<usize>();
    if bytes <= entry * 3 || cycles < entry * 4 {
        return None;
    }
    Some(Candidate {
        references: references.to_vec(),
        index,
        live_in,
        live_out,
        operand: format!("__eb_frames+{byte}"),
        bytes_saved: bytes - entry * 3,
        cycles_saved: cycles - entry * 4,
    })
}

/// A competing index can occupy Y across a loop. If X is free, keep this
/// counter there and retarget all consumers of its LDY instructions. Extend
/// the reservation through the last consumer, even on the counter's last use.
/// Each interval must be straight-line with no alternate entry or new
/// definition. Only proven global absolute,Y operands have a matching X form.
fn redirect_indices(
    plan: &Candidate,
    live: &Analysis,
    predecessors: &[Vec<usize>],
    reserved: &[StateSet],
) -> Option<Vec<(usize, Option<String>)>> {
    let mut held = Vec::new();
    for &load in &plan.references {
        if live.effects[load].opcode != Some(Opcode::Ldy) {
            continue;
        }
        let mut at = load;
        while live.live_out[at].contains(State::Y) {
            let next = at + 1;
            let use_site = live.effects.get(next)?;
            if live.successors[at] != [next]
                || predecessors[next] != [at]
                || use_site.flow != Flow::Next
                || use_site.opcode.is_none()
                || use_site.writes.intersects(StateSet::X | StateSet::Y)
                || plan.references.binary_search(&next).is_ok()
                || reserved[next].contains(State::X)
            {
                return None;
            }
            let replacement = if use_site.reads.contains(State::Y) {
                Some(use_site.indexed_by_x()?)
            } else {
                None
            };
            held.push((next, replacement));
            at = next;
        }
    }
    Some(held)
}

/// Consider indexed uses before local forwarding can turn the first reload
/// into TAX/TAY. Other bytes still benefit from the usual later pass.
pub(super) fn index_bytes(
    analysis: &Analysis,
    eligible: &BTreeSet<usize>,
    program: &Program,
    function: &Function,
    frame: &Frame,
) -> BTreeSet<usize> {
    let mut facts = None;
    analysis
        .effects
        .iter()
        .filter_map(|effect| {
            if !matches!(effect.opcode, Some(Opcode::Ldx | Opcode::Ldy))
                || effect.operand.starts_with('#')
            {
                return None;
            }
            let facts = facts.get_or_insert_with(|| Facts::new(program, function, frame));
            match facts.access(effect) {
                Some(Location::Frame(byte)) if eligible.contains(&byte) => Some(byte),
                _ => None,
            }
        })
        .collect()
}

pub(super) fn optimize(
    lines: &[String],
    eligible: &BTreeSet<usize>,
    analysis: &Analysis,
    program: &Program,
    function: &Function,
    frame: &Frame,
) -> Output {
    let mut output = Output {
        lines: lines.to_vec(),
        stats: Stats::default(),
    };
    let n = lines.len();
    if n == 0
        || n > MAX_LINES
        || analysis.effects.len() != n
        || analysis.successors.len() != n
        || analysis.live_in.len() != n
        || analysis.live_out.len() != n
        || analysis.successors.iter().flatten().any(|&next| next >= n)
        || lines[0].trim() != format!("__eb_fn_{}:", function.name)
        || analysis.effects.iter().any(|effect| !effect.known)
    {
        return output;
    }
    let facts = Facts::new(program, function, frame);
    let locations: Vec<_> = analysis.effects.iter().map(|e| facts.access(e)).collect();
    let observers: Vec<_> = analysis
        .effects
        .iter()
        .map(|e| observer(e, &facts))
        .collect();
    let flags = a_flags(analysis);
    let mut references: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (at, location) in locations.iter().enumerate() {
        if let Some(Location::Frame(byte)) = location {
            if eligible.contains(byte) {
                references.entry(*byte).or_default().push(at);
            }
        }
    }
    let mut predecessors = vec![Vec::new(); n];
    for (at, successors) in analysis.successors.iter().enumerate() {
        for &next in successors {
            predecessors[next].push(at);
        }
    }
    let mut candidates: Vec<_> = references
        .iter()
        .take(MAX_CANDIDATES)
        .filter_map(|(&byte, refs)| {
            candidate(
                byte,
                refs,
                analysis,
                &locations,
                &observers,
                &flags,
                &predecessors,
            )
        })
        .collect();
    candidates.sort_by_key(|plan| (std::cmp::Reverse(plan.bytes_saved), plan.operand.clone()));
    let mut reserved = vec![StateSet::EMPTY; n];
    let mut entry_loads = Vec::new();
    for plan in candidates {
        let reference_set: BTreeSet<_> = plan.references.iter().copied().collect();
        let active =
            |at: usize| plan.live_in[at] || plan.live_out[at] || reference_set.contains(&at);
        let available = |register| {
            if plan.live_in[0] && analysis.live_in[0].contains(register) {
                return false;
            }
            (0..n).all(|at| {
                if !active(at) {
                    return true;
                }
                if reserved[at].contains(register) {
                    return false;
                }
                let effect = &analysis.effects[at];
                if reference_set.contains(&at) {
                    // An inserted register definition must not overwrite
                    // an unrelated live index. A removed reload already
                    // has exactly the right value from the last definition.
                    return match effect.opcode {
                        Some(Opcode::Sta | Opcode::Inc | Opcode::Dec) => {
                            !analysis.live_out[at].contains(register)
                        }
                        _ => true,
                    };
                }
                // Existing reads are unchanged. Only an original overwrite
                // can invalidate the promoted value before its next use.
                !effect.writes.contains(register)
            })
        };
        let preferred = [State::X, State::Y].into_iter().find(|&register| {
            plan.index.is_none_or(|required| required == register) && available(register)
        });
        let register = if let Some(register) = preferred {
            register
        } else if plan.index == Some(State::Y) && available(State::X) {
            let Some(held) = redirect_indices(&plan, analysis, &predecessors, &reserved) else {
                continue;
            };
            for (at, replacement) in held {
                reserved[at] |= StateSet::X;
                if let Some(line) = replacement {
                    output.lines[at] = line;
                }
            }
            State::X
        } else {
            continue;
        };
        for (at, occupied) in reserved.iter_mut().enumerate() {
            if active(at) {
                *occupied |= if register == State::X {
                    StateSet::X
                } else {
                    StateSet::Y
                };
            }
        }
        let (load, from, to, inc, dec) = if register == State::X {
            ("ldx", "txa", "tax", "inx", "dex")
        } else {
            ("ldy", "tya", "tay", "iny", "dey")
        };
        if plan.live_in[0] {
            entry_loads.push(format!("    {load} {}", plan.operand));
        }
        for &at in &plan.references {
            let opcode = match analysis.effects[at].opcode {
                Some(Opcode::Lda) => from,
                Some(Opcode::Ldx | Opcode::Ldy) => {
                    output.lines[at].clear();
                    continue;
                }
                Some(Opcode::Sta) => to,
                Some(Opcode::Inc) => inc,
                Some(Opcode::Dec) => dec,
                _ => unreachable!("candidate operations checked"),
            };
            output.lines[at] = format!("    {opcode}");
        }
        output.stats.bytes_promoted += 1;
        output.stats.instructions_replaced += plan.references.len();
        output.stats.bytes_saved += plan.bytes_saved;
        output.stats.cycles_saved += plan.cycles_saved;
    }
    // Calls enter at the function label, so entry loads belong after that label.
    output.lines.splice(1..1, entry_loads);
    output.lines.retain(|line| !line.is_empty());
    output
}

#[cfg(test)]
mod tests {
    use super::super::{frame, register_liveness::analyze};
    use super::*;
    use crate::c99::ir::{Local, Object, ValueType};

    fn run(body: &str, returns: StateSet) -> Output {
        trial(body, returns, false)
    }

    fn trial(body: &str, returns: StateSet, isolated: bool) -> Output {
        let function = Function {
            name: "test".into(),
            params: vec![0],
            return_type: Some(ValueType::BYTE),
            locals: (0..3)
                .map(|id| Local {
                    name: format!("v{id}"),
                    size: 1,
                    alignment: 1,
                    volatile: false,
                })
                .collect(),
            values: vec![],
            instructions: vec![],
        };
        let program = Program {
            functions: vec![function],
            objects: vec![Object {
                placement: Default::default(),
                name: "data".into(),
                data: vec![0; 256],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            }],
            ..Program::default()
        };
        let function = &program.functions[0];
        let mut frame = frame(function, &program).unwrap();
        frame.isolated = isolated;
        let lines: Vec<_> = format!("__eb_fn_test:\n{body}")
            .lines()
            .map(str::to_owned)
            .collect();
        let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), returns);
        optimize(
            &lines,
            &BTreeSet::from([0, 1, 2]),
            &analysis,
            &program,
            function,
            &frame,
        )
    }

    #[test]
    fn promote_a_loop_counter_only_when_the_pointer_uses_other_physical_bytes() {
        for op in ["lda", "sta"] {
            for (ptr, promoted) in [(0, 0), (1, 0), (2, 1)] {
                let text = format!(
                    "lda #7\nsta test__local1\nloop:\n{op} (__eb_frames+{ptr}),y\ndec test__local1\nbne loop\nlda test__local1\nrts"
                );
                let result = trial(&text, StateSet::A, true);
                assert_eq!(result.stats.bytes_promoted, promoted, "{text}");
                assert_eq!(run(&text, StateSet::A).stats.bytes_promoted, 0);
            }
        }
    }

    #[test]
    fn one_physical_home_survives_loop_and_alias_spellings() {
        let output = run("lda test__arg0\nsta test__local1\nloop:\nlda __eb_frames+1\nbeq end\ndec test__local1\njmp loop\nend:\nlda test__local1\nsta test__result\nrts", StateSet::A);
        assert_eq!(output.stats.bytes_promoted, 1);
        assert!(output.lines.iter().any(|line| line.trim() == "dex"));
        assert!(output.lines.iter().any(|line| line.trim() == "tax"));
        assert!(output
            .lines
            .iter()
            .any(|line| line.trim() == "sta test__result"));
    }

    #[test]
    fn incoming_value_load_is_after_entry_and_respects_live_x() {
        let body = "stx test__result\nloop:\nlda test__arg0\nbeq end\ndec test__arg0\njmp loop\nend:\nlda test__arg0\nrts";
        let output = run(body, StateSet::A);
        assert_eq!(output.stats.bytes_promoted, 1);
        assert_eq!(output.lines[1].trim(), "ldy __eb_frames+0");
        assert!(output.lines.iter().any(|line| line.trim() == "dey"));
        assert_eq!(run(body, StateSet::A | StateSet::Y).stats.bytes_promoted, 0);
    }

    #[test]
    fn flags_unknown_memory_calls_and_memory_only_uses_keep_ram() {
        for observer in [
            "lda $1234",
            "sta (__eb_dst),y",
            "jsr unknown",
            "adc test__local1",
        ] {
            let body = format!("lda #7\nsta test__local1\nloop:\n{observer}\ndec test__local1\nbne loop\nlda test__local1\nrts");
            assert_eq!(
                run(&body, StateSet::A).stats.bytes_promoted,
                0,
                "{observer}"
            );
        }
        let flags = "lda #7\ncmp #9\nsta test__local1\nphp\nplp\njoin:\nlda test__local1\ndec test__local1\nrts";
        assert_eq!(run(flags, StateSet::A).stats.bytes_promoted, 0);
    }

    #[test]
    fn indexed_global_access_needs_full_bounds_and_its_index_register() {
        let body = "lda #7\nsta test__local1\nloop:\nlda __eb_obj_data,x\nsta test__result\ndec test__local1\nbne loop\nlda test__local1\nrts";
        let output = run(body, StateSet::A);
        assert_eq!(output.stats.bytes_promoted, 1);
        assert!(output.lines.iter().any(|line| line.trim() == "dey"));
        assert_eq!(
            run(
                &body.replace("__eb_obj_data,x", "__eb_obj_data+1,x"),
                StateSet::A
            )
            .stats
            .bytes_promoted,
            0
        );
    }

    #[test]
    fn prefer_the_index_used_by_every_reload() {
        let body = "lda #7\nsta test__local1\nloop:\nldy test__local1\n\
                    lda __eb_obj_data+1,y ; cc8b:global-load\nsta test__result\n\
                    dec test__local1\nbne loop\nlda test__local1\nrts";
        for (index, transfer, step) in [("y", "tay", "dey"), ("x", "tax", "dex")] {
            let body = body
                .replace("ldy ", &format!("ld{index} "))
                .replace(",y", &format!(",{index}"));
            let output = run(&body, StateSet::A);
            assert_eq!(output.stats.bytes_promoted, 1);
            assert!(output.lines.iter().any(|line| line.trim() == transfer));
            assert!(output.lines.iter().any(|line| line.trim() == step));
            assert!(!output
                .lines
                .iter()
                .any(|line| line.contains("test__local1")));
        }
        // Entry Y is still needed by STY. X can take the whole indexed
        // range without changing that use or the read of the array.
        let competing = body.replace("loop:", "sty test__result\nloop:");
        let moved = run(&competing, StateSet::A);
        assert_eq!(moved.stats.bytes_promoted, 1);
        let text = moved.lines.join("\n");
        assert!(text.contains("sty test__result"));
        assert!(text.contains("lda __eb_obj_data+1,x ; cc8b:global-load"));
        assert!(text.contains("dex"));
        for bad in [
            body.replace(" ; cc8b:global-load", ""),
            competing.replace(" ; cc8b:global-load", ""),
            competing.replace("loop:", "stx test__result\nloop:"),
            competing.replace("lda __eb_obj", "ldx #1\nlda __eb_obj"),
            competing.replace("lda __eb_obj", "tya\nlda __eb_obj"),
            competing.replace("lda __eb_obj", "other:\nlda __eb_obj"),
            competing.replace(
                "lda __eb_obj_data+1,y ; cc8b:global-load",
                "sta (__eb_dst),y ; cc8b:global-store",
            ),
            body.replace("loop:", "loop:\niny"),
            body.replace("loop:", "loop:\nldx test__local1"),
            body.replace("lda __eb_obj", "beq loop\nlda __eb_obj"),
            body.replace("dec test", "jsr unknown\ndec test"),
            body.replace("bne loop", "bne loop\nsty test__result"),
        ] {
            assert_eq!(run(&bad, StateSet::A).stats.bytes_promoted, 0, "{bad}");
        }
    }

    #[test]
    fn redirect_every_consumer_through_the_last_indexed_write() {
        let body = "lda #7\nsta test__local1\nloop:\nldy #2\nlda __eb_obj_data,y\n\
                    ldy test__local1\nsec\nsbc __eb_obj_data,y ; cc8b:global-load\n\
                    sta __eb_obj_data+2,y ; cc8b:global-store\n\
                    dec test__local1\nbne loop\nrts";
        let output = run(body, StateSet::A);
        assert_eq!(output.stats.bytes_promoted, 1);
        let text = output.lines.join("\n");
        assert!(text.contains("lda __eb_obj_data,y"));
        assert!(text.contains("sbc __eb_obj_data,x ; cc8b:global-load"));
        assert!(text.contains("sta __eb_obj_data+2,x ; cc8b:global-store"));
        let clobbered = body.replace("sta __eb_obj", "tax\nsta __eb_obj");
        assert_eq!(run(&clobbered, StateSet::A).stats.bytes_promoted, 0);
    }

    #[test]
    fn simultaneous_homes_interfere_across_branches() {
        let body = "lda #7\nsta test__local1\nlda #9\nsta test__local2\nloop:\ndec test__local1\ndec test__local2\nbne loop\nlda test__local1\nsta test__result\nlda test__local2\nrts";
        let output = run(body, StateSet::A);
        assert_eq!(output.stats.bytes_promoted, 2);
        assert!(output.lines.iter().any(|line| line.trim() == "dex"));
        assert!(output.lines.iter().any(|line| line.trim() == "dey"));
    }

    #[test]
    fn observer_before_fresh_definition_does_not_block_later_loop() {
        for observer in ["jsr unknown", "sta (__eb_dst),y", "lda $1234"] {
            let body = format!("{observer}\nlda #7\nsta test__local1\nloop:\ndec test__local1\nbne loop\nlda test__local1\nrts");
            let output = run(&body, StateSet::A);
            assert_eq!(output.stats.bytes_promoted, 1, "{observer}");
            assert!(output.lines.iter().any(|line| line.trim() == "dex"));
        }
    }

    #[test]
    fn observer_after_last_use_still_sees_every_reaching_write() {
        for observer in ["jsr unknown", "lda $1234", "sta (__eb_dst),y"] {
            let body = format!("lda #7\nsta test__local1\nloop:\ndec test__local1\nbne loop\nlda test__local1\nsta test__result\n{observer}\nrts");
            assert_eq!(
                run(&body, StateSet::A).stats.bytes_promoted,
                0,
                "{observer}"
            );
        }
    }

    #[test]
    fn loop_backedge_carries_dirty_memory_to_textually_earlier_observer() {
        let body = "loop:\njsr unknown\nlda #7\nsta test__local1\ndec test__local1\nbne loop\nlda test__local1\nrts";
        assert_eq!(run(body, StateSet::A).stats.bytes_promoted, 0);
    }

    #[test]
    fn dirty_diamond_arm_cannot_hide_at_observer_join() {
        let body = "beq skip\nlda #7\nsta test__local1\nloop:\ndec test__local1\nbne loop\nlda test__local1\nsta test__result\nskip:\njsr unknown\nrts";
        assert_eq!(run(body, StateSet::A).stats.bytes_promoted, 0);
    }

    #[test]
    fn observer_cannot_mutate_a_value_needed_before_its_next_definition() {
        let body = "jsr unknown\nloop:\nlda test__arg0\nbeq end\ndec test__arg0\njmp loop\nend:\nlda test__arg0\nrts";
        assert_eq!(run(body, StateSet::A).stats.bytes_promoted, 0);
    }
}
