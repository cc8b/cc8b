//! Retain exact register values across the selected instruction CFG.
//!
//! Facts are relations between live registers and physical storage bytes, not
//! static definition IDs: a loop can execute one definition many times. Joins
//! intersect those relations, including when different branches put different
//! values in both A and the same local. Only bounded private storage and byte
//! immediates can supply removable loads. Observable accesses remain in place.
use super::register_alloc::{memory_writes, Facts, Location};
use super::register_forward::{solve, validate_reloads, MAX_WORK_ITEMS};
use super::register_liveness::{Analysis, LineEffects};
#[cfg(test)]
use super::Program;
use super::{Address, Frame, Function, Inst};
use crate::machine::{Flow, Instruction, MemoryEffect, Opcode, Operand, State, StateSet};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[path = "register_guards.rs"]
mod guards;
#[path = "register_pairs.rs"]
pub(super) mod pairs;
pub(super) use guards::guarded_values;

const MAX_LINES: usize = 65_536;
const MAX_TRACKED_BYTES: usize = 4_096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub loads_removed: usize,
    pub stores_removed: usize,
    pub bytes_saved: usize,
    /// Static one-visit savings, before the existing cleanup and outlining.
    pub cycles_saved: usize,
}

pub(super) struct Output {
    pub lines: Vec<String>,
    pub stats: Stats,
}

/// Include locals accessed through volatile casts as well as escaped ones.
/// The native accumulator selector needs the same exclusions as allocation.
pub(in crate::targets) fn exposed_locals(function: &Function) -> std::collections::HashSet<usize> {
    let (mut escaped, origins) = crate::c99::opt::escaping_locals(function);
    // A cast can access an ordinary declaration through a volatile pointer.
    // Qualifying only the declaration would miss that observable access path.
    for inst in &function.instructions {
        if let Inst::FarLoad {
            offset: address, ..
        }
        | Inst::FarStore {
            offset: address, ..
        }
        | Inst::Load {
            address,
            volatile: true,
            ..
        }
        | Inst::Store {
            address,
            volatile: true,
            ..
        } = inst
        {
            if let Some(locals) = origins.get(*address) {
                escaped.extend(locals);
            }
        }
    }
    escaped
}

/// Extend temporary eligibility to scalar-sized, private C locals/parameters.
/// Exclusions are physical unions: a second alias cannot re-authorize an
/// escaped/volatile/aggregate byte, or an ABI result coalesced with a local.
/// Existing dead-store cleanup must continue to use its temporary-only set.
pub(super) fn eligible_bytes(
    private: &BTreeSet<usize>,
    function: &Function,
    frame: &Frame,
) -> BTreeSet<usize> {
    let mut eligible = private.clone();
    let mut excluded = BTreeSet::new();
    let escaped = exposed_locals(function);
    for (local, &offset) in frame.locals.iter().enumerate() {
        let object = &function.locals[local];
        let bytes = frame.base + offset..frame.base + offset + usize::from(object.size);
        if matches!(object.size, 1 | 2 | 4) && !object.volatile && !escaped.contains(&local) {
            eligible.extend(bytes);
        } else {
            excluded.extend(bytes);
        }
    }
    let taken: BTreeSet<_> = function
        .instructions
        .iter()
        .filter_map(|inst| match inst {
            Inst::Address {
                address: Address::Value(value),
                ..
            } => Some(*value),
            _ => None,
        })
        .collect();
    for (value, slot) in frame.values.iter().enumerate() {
        if let Some(offset) = slot {
            if taken.contains(&value) || function.values[value].size > 4 {
                excluded.extend(
                    frame.base + offset
                        ..frame.base + offset + usize::from(function.values[value].size),
                );
            }
        }
    }
    excluded.extend(
        frame.base + frame.result
            ..frame.base + frame.result + function.return_type.map_or(0, |ty| usize::from(ty.size)),
    );
    eligible.retain(|byte| !excluded.contains(byte));
    eligible
}

#[derive(Clone, Copy, Debug)]
enum Source {
    Byte(usize),
    /// Unknown user byte reached through a proved frame pointer.
    Indirect(usize),
    Constant(u8),
    Other,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Values {
    /// Each listed byte currently equals the register; their actual values may differ
    /// between incoming paths. No relation is assumed for unlisted bytes.
    equal: BTreeSet<usize>,
    constant: Option<u8>,
}

impl Values {
    fn meet(&self, other: &Self) -> Self {
        Self {
            equal: self.equal.intersection(&other.equal).copied().collect(),
            constant: self.constant.filter(|value| other.constant == Some(*value)),
        }
    }

    fn load(&mut self, source: Source) {
        if self.contains(source) {
            return;
        }
        self.equal.clear();
        self.constant = None;
        match source {
            Source::Byte(byte) => {
                self.equal.insert(byte);
            }
            Source::Constant(value) => self.constant = Some(value),
            Source::Indirect(_) | Source::Other => (),
        }
    }

    fn contains(&self, source: Source) -> bool {
        match source {
            Source::Byte(byte) => self.equal.contains(&byte),
            Source::Constant(value) => self.constant == Some(value),
            Source::Indirect(_) | Source::Other => false,
        }
    }
}

fn source(effect: &LineEffects, eligible: &BTreeSet<usize>, facts: &Facts) -> Source {
    if let Some(value) = super::register_constants::immediate(&effect.operand) {
        return Source::Constant(value);
    }
    if let Some(pointer) = facts.indirect_frame_pointer(effect) {
        return Source::Indirect(pointer);
    }
    match facts.location(&effect.operand, memory_writes(effect.opcode)) {
        Some(Location::Frame(byte)) if eligible.contains(&byte) => Source::Byte(byte),
        _ => Source::Other,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Registers {
    a: Values,
    x: Values,
    y: Values,
}

impl Registers {
    fn meet(&self, other: &Self) -> Self {
        Self {
            a: self.a.meet(&other.a),
            x: self.x.meet(&other.x),
            y: self.y.meet(&other.y),
        }
    }

    /// A register transfer has exactly the N/Z effects of the replaced load.
    /// Only ordinary frame reads are eligible. Constant selection runs later.
    fn replacement(&self, op: Option<Opcode>, source: Source) -> Option<Opcode> {
        use Opcode::*;
        if !matches!(source, Source::Byte(_)) {
            return None;
        }
        match op? {
            Lda if self.x.contains(source) => Some(Txa),
            Lda if self.y.contains(source) => Some(Tya),
            Ldx if self.a.contains(source) => Some(Tax),
            Ldy if self.a.contains(source) => Some(Tay),
            _ => None,
        }
    }

    fn transfer(&self, effect: &LineEffects, source: Source, bounded_memory: bool) -> Self {
        use Opcode::*;
        if effect.known && effect.isolated_call {
            // A copied argument and a preserved register are separate facts.
            // Neither keeps a private-memory relation without frame isolation.
            let copy = |index, prior: &Values| {
                if effect.copies_of_a.contains(index) {
                    self.a.clone()
                } else if !effect.writes.contains(index) {
                    prior.clone()
                } else {
                    Values::default()
                }
            };
            return Self {
                a: copy(State::A, &self.a),
                x: copy(State::X, &self.x),
                y: copy(State::Y, &self.y),
            };
        }

        let indirect = matches!(source, Source::Indirect(_));
        if !effect.known
            || matches!(effect.flow, Flow::Call | Flow::Return)
            || effect.flow == Flow::Jump && effect.operand.starts_with('(')
            || effect.barrier && !indirect && effect.opcode.is_some() && effect.flow == Flow::Next
        {
            return Self::default();
        }
        let mut out = self.clone();
        if !matches!(
            effect.memory,
            MemoryEffect::None | MemoryEffect::Stack { .. }
        ) {
            // A store through one alias kills every register's relation to
            // that byte. Only its source register gains a fresh relation.
            for value in [&mut out.a, &mut out.x, &mut out.y] {
                if !bounded_memory && !indirect {
                    value.equal.clear();
                } else if memory_writes(effect.opcode) {
                    if let Source::Byte(byte) = source {
                        value.equal.remove(&byte);
                    }
                }
            }
        }
        match effect.opcode {
            Some(Lda) => out.a.load(source),
            Some(Ldx) => out.x.load(source),
            Some(Ldy) => out.y.load(source),
            Some(Sta | Stx | Sty) => {
                if let Source::Byte(byte) = source {
                    let register = match effect.opcode {
                        Some(Sta) => &mut out.a,
                        Some(Stx) => &mut out.x,
                        _ => &mut out.y,
                    };
                    register.equal.insert(byte);
                }
            }
            Some(Tax) => out.x = self.a.clone(),
            Some(Tay) => out.y = self.a.clone(),
            Some(Txa) => out.a = self.x.clone(),
            Some(Tya) => out.a = self.y.clone(),
            // These instructions refresh N/Z without changing the byte.
            Some(Ora | Eor) if matches!(source, Source::Constant(0)) => {}
            Some(And) if matches!(source, Source::Constant(255)) => {}
            _ => {
                if effect.writes.contains(State::X) {
                    out.x = Values::default();
                }
                if effect.writes.contains(State::Y) {
                    out.y = Values::default();
                }
                if effect.writes.contains(State::A) {
                    let rhs = match source {
                        Source::Constant(value) => Some(value),
                        Source::Byte(_) if self.a.contains(source) => self.a.constant,
                        _ => None,
                    };
                    out.a.constant =
                        self.a
                            .constant
                            .zip(rhs)
                            .and_then(|(left, right)| match effect.opcode {
                                Some(And) => Some(left & right),
                                Some(Ora) => Some(left | right),
                                Some(Eor) => Some(left ^ right),
                                _ => None,
                            });
                    out.a.equal.clear();
                }
            }
        }
        out
    }
}

/// Index promotion can produce LDA p / TAX / LDA q while X still holds q.
/// Read X before replacing it, then load p directly into X. Both slots are
/// private, and the new final load sets N/Z from the index instead of A.
/// The Y case has identical constraints.
fn index_order(
    analysis: &Analysis,
    values: &[Option<Registers>],
    sources: &[Source],
    at: usize,
) -> Option<(Opcode, Opcode)> {
    use Opcode::*;
    let [load, copy, reload] = analysis.effects.get(at..at + 3)? else {
        return None;
    };
    if load.opcode != Some(Lda)
        || reload.opcode != Some(Lda)
        || load.barrier
        || copy.barrier
        || reload.barrier
        || !matches!(sources[at], Source::Byte(_))
        || !matches!(sources[at + 2], Source::Byte(_))
        || analysis.live_out[at + 2].intersects(StateSet::N | StateSet::Z)
    {
        return None;
    }
    let before = values[at].as_ref()?;
    // Leave cheaper redundant loads and simple transfers to the usual pass.
    if before.a.contains(sources[at]) || before.replacement(load.opcode, sources[at]).is_some() {
        return None;
    }
    match copy.opcode? {
        Tax if before.x.contains(sources[at + 2]) => Some((Txa, Ldx)),
        Tay if before.y.contains(sources[at + 2]) => Some((Tya, Ldy)),
        _ => None,
    }
}

/// Backward liveness of eligible physical bytes after accepted load removal.
/// Every unresolved read or exposed address observes all cells. An
/// indirect STA reads its two addressing bytes but not its destination.
/// Only plain STA/STX/STY can be deleted; RMW inputs remain required even if
/// the resulting memory value is dead, because their CPU flags can be live.
fn dead_stores(
    analysis: &Analysis,
    facts: &Facts,
    sources: &[Source],
    bounded: &[bool],
    eligible: &BTreeSet<usize>,
    removed_loads: &[bool],
) -> Option<Vec<bool>> {
    let n = analysis.effects.len();
    let ids: BTreeMap<_, _> = eligible
        .iter()
        .enumerate()
        .map(|(id, &byte)| (byte, id))
        .collect();
    let words = ids.len().div_ceil(64);
    let mut used = vec![vec![0u64; words]; n];
    let mut defined = vec![None; n];
    let mut ordinary_store = vec![false; n];
    let predecessors = analysis.predecessors()?;
    for at in 0..n {
        if removed_loads[at] || analysis.effects[at].isolated_call {
            continue;
        }
        if let Source::Indirect(pointer) = sources[at] {
            for byte in [pointer, pointer + 1] {
                if let Some(&id) = ids.get(&byte) {
                    used[at][id / 64] |= 1u64 << (id % 64);
                }
            }
            continue;
        }
        let effect = &analysis.effects[at];
        if effect.known && effect.opcode == Some(Opcode::Sta) {
            // An unproved destination still kills all forward register
            // relations. For backwards liveness it neither reads nor
            // definitely overwrites a private cell. Preserve both bytes
            // of the address itself, even when the target may alias them.
            if matches!(effect.operand.as_str(), "(__eb_src),y" | "(__eb_dst),y") {
                continue;
            }
            if let Some(pointer) = facts.pointer_slot(effect) {
                for byte in [pointer, pointer + 1] {
                    if let Some(&id) = ids.get(&byte) {
                        used[at][id / 64] |= 1u64 << (id % 64);
                    }
                }
                continue;
            }
        }
        let memory = !matches!(
            effect.memory,
            MemoryEffect::None | MemoryEffect::Stack { .. }
        );
        let address = effect.operand.starts_with('#')
            && !matches!(sources[at], Source::Constant(_))
            && !bounded[at];
        if !effect.known
            || effect.flow == Flow::Call
            || effect.flow == Flow::Jump && effect.operand.starts_with('(')
            || address
            || memory && !bounded[at]
        {
            used[at].fill(u64::MAX);
            continue;
        }
        if let Source::Byte(byte) = sources[at] {
            let id = ids[&byte];
            if matches!(effect.opcode, Some(Opcode::Sta | Opcode::Stx | Opcode::Sty)) {
                defined[at] = Some(id);
                ordinary_store[at] = true;
            } else if memory {
                used[at][id / 64] |= 1u64 << (id % 64);
                if memory_writes(effect.opcode) {
                    defined[at] = Some(id);
                }
            }
        }
    }
    let mut incoming = vec![vec![0u64; words]; n];
    let mut outgoing = incoming.clone();
    let mut pending: VecDeque<_> = (0..n).rev().collect();
    let mut scheduled = vec![true; n];
    let mut work = 0;
    let budget = n.saturating_mul(128).min(MAX_WORK_ITEMS);
    while let Some(at) = pending.pop_front() {
        work += 1;
        if work > budget {
            return None;
        }
        scheduled[at] = false;
        let mut live = vec![0u64; words];
        for &next in &analysis.successors[at] {
            for (word, &value) in live.iter_mut().zip(&incoming[next]) {
                *word |= value;
            }
        }
        outgoing[at] = live.clone();
        if let Some(id) = defined[at] {
            live[id / 64] &= !(1u64 << (id % 64));
        }
        for (word, &value) in live.iter_mut().zip(&used[at]) {
            *word |= value;
        }
        if live != incoming[at] {
            incoming[at] = live;
            for &previous in &predecessors[at] {
                if !scheduled[previous] {
                    pending.push_back(previous);
                    scheduled[previous] = true;
                }
            }
        }
    }
    Some(
        (0..n)
            .map(|at| {
                ordinary_store[at]
                    && defined[at]
                        .is_some_and(|id| outgoing[at][id / 64] & (1u64 << (id % 64)) == 0)
            })
            .collect(),
    )
}

fn address_info(
    eligible: &BTreeSet<usize>,
    analysis: &Analysis,
    facts: &Facts,
) -> (Vec<Source>, Vec<bool>) {
    let sources: Vec<_> = analysis
        .effects
        .iter()
        .map(|effect| source(effect, eligible, facts))
        .collect();
    let bounded: Vec<_> = analysis
        .effects
        .iter()
        .map(|effect| {
            // Taking a known object's address cannot expose a private byte.
            // Keep the barrier for unknown expressions and frame addresses.
            if let Some(arg) = effect
                .operand
                .strip_prefix("#<")
                .or_else(|| effect.operand.strip_prefix("#>"))
            {
                let arg = arg
                    .strip_prefix('(')
                    .and_then(|a| a.strip_suffix(')'))
                    .unwrap_or(arg);
                facts.location(arg, false) == Some(Location::Other)
            } else {
                facts.access(effect).is_some()
            }
        })
        .collect();
    (sources, bounded)
}

pub(super) fn optimize(
    lines: &[String],
    eligible: &BTreeSet<usize>,
    analysis: &Analysis,
    facts: &Facts,
) -> Output {
    let unchanged = || Output {
        lines: lines.to_vec(),
        stats: Stats::default(),
    };
    if lines.len() > MAX_LINES
        || eligible.len() > MAX_TRACKED_BYTES
        || analysis.effects.len() != lines.len()
        || analysis.successors.len() != lines.len()
        || analysis.live_out.len() != lines.len()
        || !analysis.complete_control_flow()
    {
        return unchanged();
    }
    let (sources, bounded) = address_info(eligible, analysis, facts);
    let Some(values) = solve(
        analysis,
        Registers::default(),
        Registers::meet,
        |at, incoming| incoming.transfer(&analysis.effects[at], sources[at], bounded[at]),
    ) else {
        return unchanged();
    };
    let mut remove: Vec<_> = analysis
        .effects
        .iter()
        .enumerate()
        .map(|(at, effect)| {
            !effect.barrier
                && values[at]
                    .as_ref()
                    .is_some_and(|state| match effect.opcode {
                        Some(Opcode::Lda) => state.a.contains(sources[at]),
                        // Restoring an index load can invalidate N/Z-equals-A.
                        // Only omit it when neither flag has a consumer.
                        Some(Opcode::Ldx | Opcode::Ldy)
                            if matches!(sources[at], Source::Byte(_))
                                && !analysis.live_out[at].intersects(StateSet::N | StateSet::Z) =>
                        {
                            let index = if effect.opcode == Some(Opcode::Ldx) {
                                &state.x
                            } else {
                                &state.y
                            };
                            index.contains(sources[at])
                        }
                        _ => false,
                    })
        })
        .collect();

    // Index by the final reload. Its memory use disappears, and it no
    // longer establishes N/Z = A for any subsequent redundant loads.
    let mut reordered = vec![None; lines.len()];
    for at in 0..lines.len().saturating_sub(2) {
        if reordered[at].is_none() {
            reordered[at + 2] = index_order(analysis, &values, &sources, at);
        }
    }
    if !validate_reloads(analysis, &mut remove, |at| reordered[at].is_some()) {
        return unchanged();
    }
    // Replaced loads no longer observe the frame. Include them in the same
    // backwards pass as deleted loads so their spills can disappear too.
    let mut transfers = vec![None; lines.len()];
    for (at, effect) in analysis.effects.iter().enumerate() {
        if reordered[at].is_some() {
            remove[at] = true;
        } else if !remove[at] && !effect.barrier {
            transfers[at] = values[at]
                .as_ref()
                .and_then(|r| r.replacement(effect.opcode, sources[at]));
            remove[at] = transfers[at].is_some();
        }
    }
    let stores = dead_stores(analysis, facts, &sources, &bounded, eligible, &remove)
        .unwrap_or_else(|| vec![false; lines.len()]);
    let mut output = Output {
        lines: Vec::with_capacity(lines.len()),
        stats: Stats::default(),
    };
    for at in 0..lines.len() {
        if remove[at] || stores[at] {
            let operand = match sources[at] {
                Source::Byte(_) => Operand::Absolute(0x200),
                Source::Constant(value) => Operand::Immediate(value),
                Source::Indirect(_) | Source::Other => {
                    unreachable!("only exact sources can be redundant")
                }
            };
            let cost = Instruction {
                opcode: analysis.effects[at].opcode.expect("recognized load/store"),
                operand,
            }
            .cost()
            .expect("valid absolute load/store");
            output.stats.loads_removed += usize::from(remove[at]);
            output.stats.stores_removed += usize::from(stores[at]);
            output.stats.bytes_saved += cost.bytes as usize;
            output.stats.cycles_saved += cost.cycles.expect("fixed load/store timing") as usize;
            if let Some((transfer, load)) = reordered[at] {
                // The first load and transfer remain, in reverse order and
                // at their original combined cost. Only the reload is saved.
                let [first, second] = output
                    .lines
                    .last_chunk_mut::<2>()
                    .expect("index_order requires a retained load and transfer");
                *first = format!("    {}", transfer.mnemonic());
                *second = format!(
                    "    {} {}",
                    load.mnemonic(),
                    analysis.effects[at - 2].operand
                );
            } else if let Some(op) = transfers[at] {
                output.lines.push(format!("    {}", op.mnemonic()));
                output.stats.bytes_saved -= 1;
                output.stats.cycles_saved -= 2;
            }
        } else {
            output.lines.push(lines[at].clone());
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::super::{frame, register_liveness::analyze};
    use super::*;
    use crate::c99::ir::{Local, ValueType};
    use std::collections::BTreeMap;

    fn fixture() -> (Program, Frame) {
        let function = Function {
            name: "test".into(),
            params: vec![0],
            return_type: Some(ValueType::BYTE),
            locals: vec![
                Local {
                    name: "parameter".into(),
                    size: 1,
                    alignment: 1,
                    volatile: false,
                },
                Local {
                    name: "local".into(),
                    size: 1,
                    alignment: 1,
                    volatile: false,
                },
            ],
            values: vec![ValueType::BYTE; 3],
            instructions: vec![],
        };
        let program = Program {
            functions: vec![function],
            ..Program::default()
        };
        let mut frame = frame(&program.functions[0], &program).unwrap();
        frame.values = vec![Some(8), Some(9), Some(10)];
        frame.size = 16;
        (program, frame)
    }

    fn run(text: &str) -> Output {
        run_with_isolation(text, false)
    }

    fn run_with_isolation(text: &str, isolated: bool) -> Output {
        let (program, mut frame) = fixture();
        frame.isolated = isolated;
        run_with_frame(text, &program, &frame)
    }

    fn run_with_frame(text: &str, program: &Program, frame: &Frame) -> Output {
        let lines: Vec<_> = text.lines().map(str::to_owned).collect();
        let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), StateSet::A);
        optimize(
            &lines,
            &BTreeSet::from([0, 1, 8, 9, 10]),
            &analysis,
            &Facts::new(program, &program.functions[0], frame),
        )
    }

    fn guarded(text: &str, returns: StateSet) -> Option<String> {
        let (program, frame) = fixture();
        let lines: Vec<_> = text.lines().map(str::to_owned).collect();
        let live = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), returns);
        let trial = guarded_values(
            &lines,
            &BTreeSet::from([8]),
            &live,
            &Facts::new(&program, &program.functions[0], &frame),
        )?;
        Some(trial.join("\n"))
    }

    #[test]
    fn guard_load_needs_two_reloads_and_a_free_index_on_both_paths() {
        let source = "sta __eb_frames+8\nlda test__arg0\nbeq skip\nlda __eb_frames+8\neor #7\nrts\nskip:\nlda __eb_frames+8\nrts";
        let returns = StateSet::A;
        let trial = guarded(source, returns).unwrap();
        assert!(trial.contains("ldx test__arg0"));
        let simplified = run(&trial).lines.join("\n");
        assert!(!simplified.contains("__eb_frames+8"));
        let use_x = source.replace("eor #7", "stx test__local1");
        assert!(guarded(&use_x, returns).unwrap().contains("ldy test__arg0"));
        assert!(guarded(&use_x, returns | StateSet::Y).is_none());
        for other in [
            source.replace("test__arg0", "test__arg0,x"),
            source.replace("test__arg0", "(test__arg0),y"),
            source.replace("skip:\nlda __eb_frames+8", "skip:\nlda #0"),
            source.replace("__eb_frames+8", "__eb_frames+9"),
        ] {
            assert!(guarded(&other, returns).is_none(), "{other}");
        }
    }

    #[test]
    fn sign_guard_requires_dead_mask_and_exclusive_binary_negation() {
        let source = "sta __eb_frames+8\nand #128\nbeq keep\nminus:\nsec\nlda #0\nsbc __eb_frames+8\nrts\nkeep:\nlda __eb_frames+8\nrts";
        let returns = StateSet::A | StateSet::C | StateSet::V;
        let trial = guarded(source, returns).unwrap();
        let result = run(&trial).lines.join("\n");
        assert!(result.contains("bpl keep"));
        assert!(result.contains("eor #$ff"));
        assert!(!result.contains("__eb_frames+8"));
        for prefix in ["bcs minus", "sed", "plp"] {
            let text = format!("{prefix}\n{source}");
            let kept = guarded(&text, returns).unwrap_or(text);
            assert!(kept.contains("sbc __eb_frames+8"), "{kept}");
        }
        for changed in [
            source.replace("minus:\nsec", "minus:\nbmi keep\nsec"),
            source.replace("minus:\nsec", "minus:\nsta test__local1\nsec"),
            source.replace("and #128", "and #127"),
        ] {
            assert!(guarded(&changed, returns).is_none(), "{changed}");
        }
    }

    #[test]
    fn outgoing_arguments_keep_private_indices_only_across_known_slot_bytes() {
        let (mut program, mut frame) = fixture();
        program.functions[0].values[0] = ValueType::WORD;
        frame.values[0] = None;
        frame.outgoing.insert(0, 20);
        for offset in 19..=22 {
            let store = format!("sta __eb_frames+{offset}");
            let source = format!("ldy test__arg0\nlda #9\n{store}\nldy test__arg0\ntya\nrts");
            let result = run_with_frame(&source, &program, &frame);
            let expected = if (20..22).contains(&offset) {
                source.replace("ldy test__arg0\ntya", "tya")
            } else {
                source
            };
            assert_eq!(result.lines.join("\n"), expected);
        }
    }

    #[test]
    fn indirect_frame_access_reads_both_pointer_bytes_but_no_unrelated_snapshot() {
        for op in ["lda", "sta"] {
            let source = format!(
                "sta __eb_frames+8\nstx __eb_frames+9\nsty __eb_frames+10\n{op} (__eb_frames+8),y\nrts"
            );
            let out = run_with_isolation(&source, true);
            assert_eq!(out.stats.stores_removed, 1, "{op}");
            assert_eq!(
                out.lines.join("\n"),
                source.replace("sty __eb_frames+10\n", "")
            );
            let without_isolation = if op == "sta" {
                source.replace("sty __eb_frames+10\n", "")
            } else {
                source.clone()
            };
            assert_eq!(run(&source).lines.join("\n"), without_isolation);
            for operand in [
                "($80),y",
                "(__eb_frames+15),y",
                "(__eb_frames+8,x)",
                "(__eb_src),y",
            ] {
                let unknown = source.replace("(__eb_frames+8),y", operand);
                let expected = if op == "sta" && operand == "(__eb_src),y" {
                    "sta (__eb_src),y\nrts"
                } else {
                    &unknown
                };
                assert_eq!(
                    run_with_isolation(&unknown, true).lines.join("\n"),
                    expected
                );
            }
        }
    }

    #[test]
    fn a_proved_pointer_keeps_a_private_index_but_never_forwards_the_pointee() {
        let source = "stx __eb_frames+10\nlda (__eb_frames+8),y\nsta (__eb_frames+0),y\nlda (__eb_frames+8),y\nldx __eb_frames+10\nstx __eb_frames+9\ntxa\nrts";
        let out = run_with_isolation(source, true);
        assert!(!out.lines.iter().any(|s| s == "ldx __eb_frames+10"));
        assert_eq!(
            out.lines.iter().filter(|s| s.starts_with("lda (")).count(),
            2
        );
        assert!(out.lines.iter().any(|s| s == "sta (__eb_frames+0),y"));
        assert!(run(source).lines.iter().any(|s| s == "ldx __eb_frames+10"));
    }

    #[test]
    fn different_values_in_a_and_same_local_survive_a_diamond_join() {
        let input = "lda test__arg0\nbeq zero\nlda #7\nsta test__local1\njmp join\nzero:\nlda #9\nsta test__local1\njoin:\nlda test__local1\nrts";
        let output = run(input);
        assert_eq!(output.stats.loads_removed, 1);
        assert!(!output.lines.iter().any(|line| line == "lda test__local1"));
    }

    #[test]
    fn transfers_require_agreement_on_every_incoming_path_and_refresh_nz() {
        for (store, transfer, change) in [("stx", "txa", "inx"), ("sty", "tya", "iny")] {
            let body = format!(
                "{store} test__local1\nbeq join\nlda #0\njoin:\nlda __eb_frames+1\nphp\nrts"
            );
            let out = run(&body);
            assert!(out.lines.iter().any(|line| line.trim() == transfer));
            assert_eq!(out.stats.stores_removed, 1);
            for clobber in [
                change,
                "inc test__local1",
                "sta __eb_frames+1",
                "jsr unknown",
                "sta ($40),y",
            ] {
                let changed = run(&body.replace("lda #0", clobber));
                assert!(
                    changed.lines.iter().any(|line| line == "lda __eb_frames+1"),
                    "{clobber}"
                );
                assert_eq!(changed.stats.stores_removed, 0);
            }
        }
    }

    #[test]
    fn consume_a_saved_index_before_loading_its_replacement() {
        for (store, copy, transfer, load) in
            [("stx", "tax", "txa", "ldx"), ("sty", "tay", "tya", "ldy")]
        {
            let body = format!("{store} test__local1\nlda test__arg0\n{copy}\nlda __eb_frames+1");
            let result = run(&format!("{body}\nrts"));
            assert_eq!(
                result.lines,
                [
                    format!("    {transfer}"),
                    format!("    {load} test__arg0"),
                    "rts".to_owned()
                ]
            );
            assert_eq!(result.stats.stores_removed, 1);
            let live = run(&format!("{body}\nphp\nrts"));
            assert!(live.lines.iter().any(|s| s == "lda __eb_frames+1"));
            let refresh = run(&format!("{body}\nlda test__local1\nphp\nrts"));
            assert!(refresh.lines.iter().any(|s| s == "lda test__local1"));
            for altered in [
                body.replace("test__arg0", "$d000"),
                body.replace("test__arg0", "test__local1"),
                body.replace("\nlda test__arg0", "\njsr unknown\nlda test__arg0"),
            ] {
                let out = run(&format!("{altered}\nrts"));
                assert!(
                    !out.lines.iter().any(|s| s.trim().starts_with(load)),
                    "{altered}"
                );
            }
        }
    }

    #[test]
    fn index_reloads_need_dead_flags_or_an_equivalent_transfer() {
        for (load, transfer) in [("ldx", "tax"), ("ldy", "tay")] {
            let body = format!("sta test__local1\ncmp #4\n{load} test__local1\nphp\nrts");
            let out = run(&body);
            assert!(out.lines.iter().any(|line| line.trim() == transfer));
            assert_eq!(out.stats.stores_removed, 1);
            let same = format!("{load} test__local1\nlda #2\n{load} test__local1\nphp\nrts");
            assert_eq!(run(&same).stats.loads_removed, 0);
            assert_eq!(run(&same.replace("php", "nop")).stats.loads_removed, 1);
        }
    }

    #[test]
    fn one_disagreeing_predecessor_or_alias_write_keeps_the_reload() {
        for change in [
            "lda #11",
            "inc test__local1",
            "stx test__local1",
            "sty __eb_frames+1",
            "jsr unknown",
            "sta $1234",
        ] {
            let input = format!(
                "lda #7\nsta test__local1\nbeq join\n{change}\njoin:\nlda test__local1\nrts"
            );
            assert!(
                run(&input)
                    .lines
                    .iter()
                    .any(|line| line == "lda test__local1"),
                "{change}"
            );
        }
    }

    #[test]
    fn loops_intersect_backedges_without_reusing_static_definition_ids() {
        let keep = "lda #7\nsta test__local1\nloop:\nlda test__local1\neor #3\nsta test__local1\ndex\nbne loop\nrts";
        assert_eq!(run(keep).stats.loads_removed, 1);
        let changed = keep.replace("sta test__local1\ndex", "sta test__local1\nlda #4\ndex");
        assert!(run(&changed)
            .lines
            .iter()
            .any(|line| line == "lda test__local1"));
    }

    #[test]
    fn a_live_flag_reload_is_kept_after_compare() {
        let input = "lda test__arg0\nsta test__local1\ncmp #7\njoin:\nlda test__local1\nbeq zero\nrts\nzero:\nrts";
        assert_eq!(run(input).stats.loads_removed, 0);
        assert_eq!(run(&input.replace("cmp #7", "nop")).stats.loads_removed, 1);
    }

    #[test]
    fn removing_an_earlier_reload_cannot_erase_a_later_needed_flag_definition() {
        let input = "lda test__arg0\nsta test__local1\ncmp #7\nlda test__local1\njoin:\nlda test__local1\nphp\nrts";
        let output = run(input);
        assert_eq!(output.stats.loads_removed, 1);
        assert_eq!(
            output
                .lines
                .iter()
                .filter(|line| *line == "lda test__local1")
                .count(),
            1
        );
        assert!(output
            .lines
            .windows(2)
            .any(|pair| pair == ["lda test__local1", "php"]));
    }

    #[test]
    fn immediate_relations_cross_joins_but_arithmetic_does_not_guess_carry() {
        let input = "lda #7\nbeq join\nnop\njoin:\nlda #7\nrts";
        assert_eq!(run(input).stats.loads_removed, 1);
        assert_eq!(run(&input.replace("nop", "adc #0")).stats.loads_removed, 0);
        assert_eq!(
            run(&input.replace("nop", "and #255")).stats.loads_removed,
            1
        );
    }

    #[test]
    fn private_aliases_share_relations_but_user_reads_remain_observable() {
        assert_eq!(
            run("lda test__arg0\nsta test__value0\njoin:\nlda __eb_frames+8\nrts")
                .stats
                .loads_removed,
            1
        );
        assert_eq!(
            run("lda $1234\njoin:\nlda $1234\nrts").stats.loads_removed,
            0
        );
        assert_eq!(
            run("lda test__arg0\nsta test__value0\nlda ($40),y\njoin:\nlda __eb_frames+8\nrts")
                .stats
                .loads_removed,
            0
        );
    }

    #[test]
    fn trap_preserves_observable_stores_without_blocking_the_success_path() {
        let source = "lda #7\nsta test__local1\nbcc ok\nstop:\nbrk\nnop\njmp stop\nok:\nlda test__local1\nrts";
        let output = run(source);
        assert_eq!(output.stats.loads_removed, 1);
        assert_eq!(output.stats.stores_removed, 0);
        assert_eq!(
            output.lines.join("\n"),
            source.replace("lda test__local1\n", "")
        );
        for invalid in ["unknown", "jmp missing", "brk #42"] {
            let malformed = source.replace("brk", invalid);
            assert_eq!(run(&malformed).lines.join("\n"), malformed);
        }
    }

    #[test]
    fn unreachable_code_cannot_supply_join_facts_and_unknown_edges_fail_closed() {
        assert_eq!(
            run("jmp join\nlda #7\nsta test__local1\njoin:\nlda test__local1\nrts")
                .stats
                .loads_removed,
            0
        );
        assert_eq!(
            run("lda #7\nsta test__local1\njmp missing\njoin:\nlda test__local1\nrts")
                .stats
                .loads_removed,
            0
        );
    }

    #[test]
    fn eligibility_excludes_abi_results_volatile_escapes_and_overlapping_aggregates() {
        let (mut program, mut frame) = fixture();
        let function = &mut program.functions[0];
        frame.result = frame.locals[1];
        function.locals[0].volatile = true;
        assert_eq!(
            eligible_bytes(&BTreeSet::from([0, 1, 8, 9, 10]), function, &frame),
            BTreeSet::from([8, 9, 10])
        );
        function.locals[0].volatile = false;
        function.instructions = vec![
            Inst::Address {
                dst: 0,
                address: Address::Local(0),
            },
            Inst::Return(Some(0)),
            Inst::Address {
                dst: 1,
                address: Address::Value(2),
            },
        ];
        function.values[2].size = 8;
        frame.values[2] = Some(8);
        assert!(eligible_bytes(&BTreeSet::from([0, 1, 8, 9, 10]), function, &frame).is_empty());
    }

    #[test]
    fn a_volatile_pointer_cast_excludes_an_ordinary_local_declaration() {
        let (mut program, frame) = fixture();
        let function = &mut program.functions[0];
        function.instructions = vec![
            Inst::Address {
                dst: 0,
                address: Address::Local(0),
            },
            Inst::Load {
                dst: 1,
                address: 0,
                volatile: true,
            },
            Inst::Store {
                address: 0,
                src: 2,
                volatile: true,
            },
        ];
        let eligible = eligible_bytes(&BTreeSet::from([0, 1, 8, 9, 10]), function, &frame);
        assert!(!eligible.contains(&0));
        assert!(eligible.contains(&1));
        assert!(eligible.contains(&8));
    }

    #[test]
    fn dead_local_branch_stores_disappear_after_a_join_reload_is_removed() {
        let output = run("lda test__arg0\nbeq low\nlda #7\nsta test__local1\njmp join\nlow:\nlda #9\nsta test__local1\njoin:\nlda test__local1\nsta test__result\nrts");
        assert_eq!(output.stats.loads_removed, 1);
        assert_eq!(output.stats.stores_removed, 2);
        assert_eq!(output.stats.bytes_saved, 9);
        assert!(output.lines.iter().any(|line| line == "sta test__result"));
    }

    #[test]
    fn carrying_a_value_through_a_call_needs_register_and_memory_proofs() {
        use super::super::register_liveness::{analyze_with_calls, CallSummary};
        let (program, frame) = fixture();
        let run = |store: &str, input, isolated, preserved, copies_of_a| {
            let lines = [store, "jsr leaf", "ldx test__local1", "txa", "rts"].map(str::to_owned);
            let call = CallSummary {
                isolated,
                preserved,
                copies_of_a,
                ..CallSummary::default()
            };
            let analysis = analyze_with_calls(
                &lines,
                &BTreeMap::new(),
                &BTreeMap::from([("leaf".into(), input)]),
                &BTreeMap::from([("leaf".into(), call)]),
                StateSet::A,
            );
            let out = optimize(
                &lines,
                &BTreeSet::from([1]),
                &analysis,
                &Facts::new(&program, &program.functions[0], &frame),
            );
            assert!(out.lines.iter().any(|l| l == "jsr leaf"));
            out.lines.iter().any(|l| l.contains("test__local1"))
        };
        use StateSet as S;
        for isolated in [false, true] {
            assert_eq!(
                run("stx test__local1", S::A, isolated, S::X, S::EMPTY),
                !isolated
            );
            assert_eq!(
                run("sta test__local1", S::A, isolated, S::EMPTY, S::X),
                !isolated
            );
        }
        assert!(run("sta test__local1", S::EMPTY, true, S::EMPTY, S::X));
        assert!(run("sta test__local1", S::A, true, S::X, S::EMPTY));
        assert!(run("stx test__local1", S::A, true, S::EMPTY, S::X));
    }

    #[test]
    fn a_private_spill_needs_no_home_across_an_isolated_call() {
        let (program, frame) = fixture();
        let lines: Vec<_> = ["sta test__local1", "jsr leaf", "rts"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let mut analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), StateSet::A);
        for isolated in [false, true] {
            analysis.effects[1].isolated_call = isolated;
            let out = optimize(
                &lines,
                &BTreeSet::from([1]),
                &analysis,
                &Facts::new(&program, &program.functions[0], &frame),
            );
            assert_eq!(out.stats.stores_removed, usize::from(isolated));
            assert!(out.lines.iter().any(|line| line == "jsr leaf"));
        }
    }

    #[test]
    fn only_allocated_objects_and_full_index_spans_exclude_frame_observers() {
        let (mut program, frame) = fixture();
        program.objects.push(super::super::Object {
            name: "data".into(),
            data: vec![0; 256],
            read_only: false,
            placement: Default::default(),
            relocations: vec![],
            alignment: 1,
        });
        for (access, safe) in [
            ("lda __eb_obj_data,x", true),
            ("sta __eb_obj_data,y", true),
            ("lda __eb_obj_data+1,x", false),
            ("lda #<(__eb_obj_data+255)", true),
            ("ldx #>__eb_obj_unknown", false),
            ("lda #<(__eb_frames+1)", false),
        ] {
            let lines: Vec<_> = ["sta test__local1", access, "rts"]
                .into_iter()
                .map(str::to_owned)
                .collect();
            let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), StateSet::A);
            let out = optimize(
                &lines,
                &BTreeSet::from([1]),
                &analysis,
                &Facts::new(&program, &program.functions[0], &frame),
            );
            assert_eq!(out.stats.stores_removed, usize::from(safe), "{access}");
            assert!(out.lines.iter().any(|line| line == access));
        }
    }

    #[test]
    fn only_proven_global_writes_preserve_local_relations_and_dead_stores() {
        let before = "lda test__arg0\nsta test__local1\n";
        let after = "\njoin:\nlda test__local1\nsta test__result\nrts";
        for store in ["sta (__eb_dst),y", "sta (__eb_src),y"] {
            let output = run(&format!("{before}{store} ; cc8b:global-store{after}"));
            assert_eq!(output.stats.loads_removed, 1);
            assert_eq!(output.stats.stores_removed, 1);
            assert!(output.lines.iter().any(|line| line.starts_with(store)));
            for suffix in ["", " ; cc8b:global-store extra"] {
                let output = run(&format!("{before}{store}{suffix}{after}"));
                assert_eq!(output.stats.loads_removed, 0);
                assert_eq!(output.stats.stores_removed, 0);
            }
        }
    }

    #[test]
    fn indirect_store_needs_its_pointer_but_cannot_observe_unrelated_dead_values() {
        let setup = "sta __eb_frames+8\nstx __eb_frames+9\nsty __eb_frames+10\n";
        for (op, saved) in [
            ("sta (__eb_frames+8),y", 1),
            ("sta (__eb_frames+9),y", 1),
            ("sta (__eb_dst),y", 3),
            ("lda (__eb_dst),y", 0),
            ("sta (unknown),y", 0),
            ("sta (__eb_frames+8),y\nlda __eb_frames+10", 0),
            ("sta (__eb_src),y\nlda (__eb_dst),y", 0),
        ] {
            let out = run(&format!("{setup}{op}\nrts"));
            assert_eq!(out.stats.stores_removed, saved, "{op}: {:?}", out.lines);
        }
    }

    #[test]
    fn overwritten_stx_sty_and_sta_are_dead_but_rmw_reads_and_flags_remain() {
        let output =
            run("lda test__arg0\nsta test__local1\nstx test__local1\nsty test__local1\nrts");
        assert_eq!(output.stats.stores_removed, 3);
        let output = run("lda test__arg0\nsta test__local1\ninc test__local1\nphp\nrts");
        assert_eq!(output.stats.stores_removed, 0);
        assert!(output.lines.iter().any(|line| line == "inc test__local1"));
    }

    #[test]
    fn any_reading_path_loop_or_observation_barrier_retains_local_stores() {
        for observer in [
            "ldx test__local1",
            "ldy test__local1",
            "adc test__local1",
            "cmp test__local1",
            "lda ($40),y",
            "sta $1234",
            "jsr unknown",
            "lda #<test__local1",
        ] {
            // Force a real read even when an index load could otherwise
            // use A directly. No register still holds the stored value.
            let input =
                format!("lda test__arg0\nsta test__local1\nbeq end\nlda #9\n{observer}\nend:\nrts");
            assert_eq!(run(&input).stats.stores_removed, 0, "{observer}");
        }
        let looped = "lda test__arg0\nsta test__local1\nloop:\ninc test__local1\ndex\nbne loop\nlda test__local1\nrts";
        assert_eq!(run(looped).stats.stores_removed, 0);
    }

    #[test]
    fn result_exclusion_is_physical_even_if_a_value_alias_uses_the_same_byte() {
        let (program, mut frame) = fixture();
        frame.result = 8;
        let eligible = eligible_bytes(&BTreeSet::from([8, 9, 10]), &program.functions[0], &frame);
        assert!(!eligible.contains(&8));
        let lines: Vec<_> = ["lda #7", "sta test__value0", "rts"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), StateSet::EMPTY);
        let output = optimize(
            &lines,
            &eligible,
            &analysis,
            &Facts::new(&program, &program.functions[0], &frame),
        );
        assert_eq!(output.stats.stores_removed, 0);
    }
}
