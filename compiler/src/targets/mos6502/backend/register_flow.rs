//! Retain exact accumulator values across the selected instruction CFG.
//!
//! Facts are relations between the current A and physical storage bytes, not
//! static definition IDs: a loop can execute one definition many times. Joins
//! intersect those relations, including when different branches put different
//! values in both A and the same local. Only bounded private storage and byte
//! immediates can supply removable loads. Observable accesses remain in place.
use super::register_alloc::{Facts, Location};
use super::register_liveness::{Analysis, LineEffects};
use super::{Address, Frame, Function, Inst, Program};
use crate::machine::{Flow, Instruction, MemoryEffect, Opcode, Operand, State, StateSet};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[path = "register_pairs.rs"]
pub(super) mod pairs;

const MAX_LINES: usize = 65_536;
const MAX_TRACKED_BYTES: usize = 4_096;
const MAX_WORK_ITEMS: usize = 2_000_000;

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
    Constant(u8),
    Other,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Values {
    /// Each listed byte currently equals A; their actual values may differ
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

    fn contains(&self, source: Source) -> bool {
        match source {
            Source::Byte(byte) => self.equal.contains(&byte),
            Source::Constant(value) => self.constant == Some(value),
            Source::Other => false,
        }
    }
}

fn memory_writes(opcode: Option<Opcode>) -> bool {
    matches!(
        opcode,
        Some(
            Opcode::Sta
                | Opcode::Stx
                | Opcode::Sty
                | Opcode::Inc
                | Opcode::Dec
                | Opcode::Asl
                | Opcode::Lsr
                | Opcode::Rol
                | Opcode::Ror
        )
    )
}

fn source(effect: &LineEffects, eligible: &BTreeSet<usize>, facts: &Facts) -> Source {
    if let Some(value) = effect.operand.strip_prefix('#') {
        let value = value.strip_prefix('$').map_or_else(
            || value.parse::<u8>().ok(),
            |hex| u8::from_str_radix(hex, 16).ok(),
        );
        return value.map_or(Source::Other, Source::Constant);
    }
    match facts.location(&effect.operand, memory_writes(effect.opcode)) {
        Some(Location::Frame(byte)) if eligible.contains(&byte) => Source::Byte(byte),
        _ => Source::Other,
    }
}

fn transfer_values(
    incoming: &Values,
    effect: &LineEffects,
    source: Source,
    bounded_memory: bool,
) -> Values {
    if !effect.known
        || matches!(effect.flow, Flow::Call | Flow::Return)
        || effect.flow == Flow::Jump && effect.operand.starts_with('(')
        || effect.barrier && effect.opcode.is_some() && effect.flow == Flow::Next
    {
        return Values::default();
    }
    let mut out = incoming.clone();
    match effect.opcode {
        Some(Opcode::Lda) => {
            let same = incoming.contains(source);
            if !same {
                out.equal.clear();
            }
            match source {
                Source::Byte(byte) => {
                    out.equal.insert(byte);
                    if !same {
                        out.constant = None;
                    }
                }
                Source::Constant(value) => out.constant = Some(value),
                Source::Other => out.constant = None,
            }
        }
        Some(Opcode::Sta) => {
            if let Source::Byte(byte) = source {
                out.equal.insert(byte);
            } else if !bounded_memory {
                out.equal.clear();
            }
        }
        _ => {
            if !matches!(
                effect.memory,
                MemoryEffect::None | MemoryEffect::Stack { .. }
            ) {
                if !bounded_memory {
                    out.equal.clear();
                } else if memory_writes(effect.opcode) {
                    if let Source::Byte(byte) = source {
                        out.equal.remove(&byte);
                    }
                }
            }
            if effect.writes.contains(State::A) {
                let rhs = match source {
                    Source::Constant(value) => Some(value),
                    Source::Byte(_) if incoming.contains(source) => incoming.constant,
                    _ => None,
                };
                out.constant =
                    incoming
                        .constant
                        .zip(rhs)
                        .and_then(|(left, right)| match effect.opcode {
                            Some(Opcode::And) => Some(left & right),
                            Some(Opcode::Ora) => Some(left | right),
                            Some(Opcode::Eor) => Some(left ^ right),
                            _ => None,
                        });
                out.equal.clear();
            }
        }
    }
    out
}

fn transfer_flags(incoming: bool, effect: &LineEffects, omitted: bool) -> bool {
    if omitted {
        return incoming;
    }
    if !effect.known || matches!(effect.flow, Flow::Call | Flow::Return) {
        return false;
    }
    if effect.writes.intersects(StateSet::N | StateSet::Z) {
        effect.writes.contains(State::A) || matches!(effect.opcode, Some(Opcode::Tax | Opcode::Tay))
    } else if effect.writes.contains(State::A) {
        false
    } else {
        incoming
    }
}

/// Forward must analysis. Unvisited predecessors are unreachable until their
/// output exists; later loop/backedge discoveries trigger an intersection.
/// The external function entry always contributes the supplied empty facts.
fn solve<T: Clone + PartialEq>(
    analysis: &Analysis,
    entry: T,
    meet: impl Fn(&T, &T) -> T,
    transfer: impl Fn(usize, &T) -> T,
) -> Option<Vec<Option<T>>> {
    let n = analysis.effects.len();
    let mut predecessors = vec![Vec::new(); n];
    for (from, successors) in analysis.successors.iter().enumerate() {
        for &next in successors {
            predecessors.get_mut(next)?.push(from);
        }
    }
    let mut incoming: Vec<Option<T>> = vec![None; n];
    let mut outgoing: Vec<Option<T>> = vec![None; n];
    if n == 0 {
        return Some(incoming);
    }
    let mut pending = VecDeque::from([0]);
    let mut scheduled = vec![false; n];
    scheduled[0] = true;
    let budget = n.saturating_mul(128).min(MAX_WORK_ITEMS);
    let mut work = 0;
    while let Some(at) = pending.pop_front() {
        work += 1;
        if work > budget {
            return None;
        }
        scheduled[at] = false;
        let mut state = (at == 0).then(|| entry.clone());
        for &previous in &predecessors[at] {
            if let Some(value) = &outgoing[previous] {
                state = Some(state.map_or_else(|| value.clone(), |prior| meet(&prior, value)));
            }
        }
        let Some(state) = state else { continue };
        let next = transfer(at, &state);
        incoming[at] = Some(state);
        if outgoing[at].as_ref() != Some(&next) {
            outgoing[at] = Some(next);
            for &successor in &analysis.successors[at] {
                if !scheduled[successor] {
                    pending.push_back(successor);
                    scheduled[successor] = true;
                }
            }
        }
    }
    Some(incoming)
}

/// Backward liveness of eligible physical bytes after accepted load removal.
/// Every unresolved memory access or exposed address observes all cells.
/// Only plain STA/STX/STY can be deleted; RMW inputs remain required even if
/// the resulting memory value is dead, because their CPU flags can be live.
fn dead_stores(
    analysis: &Analysis,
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
    let mut predecessors = vec![Vec::new(); n];
    for at in 0..n {
        for &next in &analysis.successors[at] {
            predecessors.get_mut(next)?.push(at);
        }
        if removed_loads[at] {
            continue;
        }
        let effect = &analysis.effects[at];
        let memory = !matches!(
            effect.memory,
            MemoryEffect::None | MemoryEffect::Stack { .. }
        );
        let address =
            effect.operand.starts_with('#') && !matches!(sources[at], Source::Constant(_));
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

pub(super) fn optimize(
    lines: &[String],
    eligible: &BTreeSet<usize>,
    analysis: &Analysis,
    program: &Program,
    function: &Function,
    frame: &Frame,
) -> Output {
    retain(
        lines,
        eligible,
        analysis,
        &Facts::new(program, function, frame),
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
            effect.global_write
                || facts
                    .location(&effect.operand, memory_writes(effect.opcode))
                    .is_some()
        })
        .collect();
    (sources, bounded)
}

fn retain(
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
        || analysis.effects.iter().any(|effect| !effect.known)
    {
        return unchanged();
    }
    let (sources, bounded) = address_info(eligible, analysis, facts);
    let Some(values) = solve(analysis, Values::default(), Values::meet, |at, incoming| {
        transfer_values(incoming, &analysis.effects[at], sources[at], bounded[at])
    }) else {
        return unchanged();
    };
    let mut remove: Vec<_> = analysis
        .effects
        .iter()
        .enumerate()
        .map(|(at, effect)| {
            effect.opcode == Some(Opcode::Lda)
                && !effect.barrier
                && values[at]
                    .as_ref()
                    .is_some_and(|state| state.contains(sources[at]))
        })
        .collect();

    // Deleting one load also deletes its N/Z definition. Compute flags with
    // *all* value-redundant loads omitted, then restore every live definition
    // which is still needed. Restoring a redundant LDA can only strengthen
    // N/Z-equals-A facts; it cannot invalidate another accepted removal.
    let Some(flags) = solve(
        analysis,
        false,
        |a, b| *a && *b,
        |at, incoming| transfer_flags(*incoming, &analysis.effects[at], remove[at]),
    ) else {
        return unchanged();
    };
    for at in 0..lines.len() {
        if remove[at]
            && analysis.live_out[at].intersects(StateSet::N | StateSet::Z)
            && flags[at] != Some(true)
        {
            remove[at] = false;
        }
    }
    let stores = dead_stores(analysis, &sources, &bounded, eligible, &remove)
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
                Source::Other => unreachable!("only exact sources can be redundant"),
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
        let (program, frame) = fixture();
        let lines: Vec<_> = text.lines().map(str::to_owned).collect();
        let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), StateSet::A);
        optimize(
            &lines,
            &BTreeSet::from([0, 1, 8, 9, 10]),
            &analysis,
            &program,
            &program.functions[0],
            &frame,
        )
    }

    #[test]
    fn different_values_in_a_and_same_local_survive_a_diamond_join() {
        let input = "lda test__arg0\nbeq zero\nlda #7\nsta test__local1\njmp join\nzero:\nlda #9\nsta test__local1\njoin:\nlda test__local1\nrts";
        let output = run(input);
        assert_eq!(output.stats.loads_removed, 1);
        assert!(!output.lines.iter().any(|line| line == "lda test__local1"));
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
            let input = format!("lda test__arg0\nsta test__local1\nbeq end\n{observer}\nend:\nrts");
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
            &program,
            &program.functions[0],
            &frame,
        );
        assert_eq!(output.stats.stores_removed, 0);
    }
}
