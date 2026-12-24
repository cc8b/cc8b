//! CPU-state liveness for the whole-program backend's selected instructions.
//!
//! This is a bridge from the existing emitter to the shared typed machine
//! effects, not another opcode-effect table. Symbolic operands are retained
//! for clients, while address syntax supplies the implicit index-register
//! reads. Unknown syntax, missing edges and unknown callees fail closed.
use crate::machine::{Flow, Instruction, MemoryEffect, Opcode, Operand, StateSet};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CallSummary {
    /// Only A, X and Y can survive. Flags, memory and SP keep the JSR model.
    pub preserved: StateSet,
    /// Separate proof that no access can touch an ancestor's activation.
    pub isolated: bool,
    /// On every normal return, N and Z describe the byte in A. These are
    /// newly computed flags, independent of the caller's incoming flags.
    pub accumulator_flags: bool,
    /// Indices known to contain the incoming A byte at every return.
    pub copies_of_a: StateSet,
}

#[derive(Clone, Debug)]
pub(super) struct LineEffects {
    pub opcode: Option<Opcode>,
    pub operand: String,
    pub reads: StateSet,
    pub writes: StateSet,
    pub memory: MemoryEffect,
    pub flow: Flow,
    /// False means that a client must not infer anything from the syntax.
    pub known: bool,
    /// Calls, control boundaries, unknowns and exposed/indirect storage.
    /// This is deliberately stronger than a register clobber: an allocator
    /// which defers a private store must also respect memory observations.
    pub barrier: bool,
    /// The emitter proved the complete access is inside an allocated
    /// global object. This excludes aliases with compiler frame storage.
    /// It does not prove ordinary access or disjointness of user pointers.
    pub global_access: bool,
    pub isolated_call: bool,
    pub call_sets_nz: bool,
    pub copies_of_a: StateSet,
}

impl LineEffects {
    /// Where a byte known to be in `before` still lives after this instruction.
    /// A register written with that byte is a new copy, not a preserved register.
    pub(super) fn copies(&self, before: StateSet) -> StateSet {
        use Opcode::*;
        if !self.known {
            return StateSet::EMPTY;
        }
        let retained = before.without(self.writes);
        let (from, to) = match self.opcode {
            Some(Tax) => (StateSet::A, StateSet::X),
            Some(Tay) => (StateSet::A, StateSet::Y),
            Some(Txa) => (StateSet::X, StateSet::A),
            Some(Tya) => (StateSet::Y, StateSet::A),
            Some(Jsr) => (StateSet::A, self.copies_of_a),
            _ => return retained,
        };
        if before.intersects(from) {
            retained | to
        } else {
            retained
        }
    }

    /// These operands have the same addressing syntax on A, X and Y.
    /// Indexed and indirect operands require a separate mode proof.
    pub(super) fn plain_operand(&self) -> bool {
        !self.barrier && !self.operand.contains(',') && !self.operand.starts_with('(')
    }

    /// Registers whose result is described by both N and Z. A transfer
    /// describes the source as well as the destination. On an NMOS part,
    /// decimal ADC and SBC need not describe the final accumulator.
    pub(super) fn result_flags(&self, binary: bool) -> StateSet {
        use Opcode::*;
        if self.known && self.flow == Flow::Call && self.call_sets_nz {
            return StateSet::A;
        }
        if !self.known
            || self.flow != Flow::Next
            || !self.writes.intersects(StateSet::N)
            || !self.writes.intersects(StateSet::Z)
        {
            return StateSet::EMPTY;
        }
        match self.opcode {
            Some(Adc | Sbc) if !binary => StateSet::EMPTY,
            Some(Tax | Txa) => StateSet::A | StateSet::X,
            Some(Tay | Tya) => StateSet::A | StateSet::Y,
            _ if self.writes.intersects(StateSet::A) => StateSet::A,
            _ if self.writes.intersects(StateSet::X) => StateSet::X,
            _ if self.writes.intersects(StateSet::Y) => StateSet::Y,
            _ => StateSet::EMPTY,
        }
    }

    /// Registers described by N/Z on the outgoing edge. A call never
    /// preserves incoming flags, even if it preserves the register itself.
    pub(super) fn flags_after(&self, incoming: StateSet, binary: bool) -> StateSet {
        if !self.known
            || self.flow == Flow::Call
            || self.writes.intersects(StateSet::N | StateSet::Z)
        {
            self.result_flags(binary)
        } else {
            incoming.without(self.writes)
        }
    }

    /// Linear passes lack a meet over incoming edges. Forget their facts
    /// at a label, where a branch may enter with different flags.
    pub(super) fn fallthrough_flags(&self, incoming: StateSet, binary: bool) -> StateSet {
        if self.opcode.is_none() && self.barrier || matches!(self.flow, Flow::Jump | Flow::Return) {
            StateSet::EMPTY
        } else {
            self.flags_after(incoming, binary)
        }
    }

    /// Only use the symmetric X form of an in-object global access. This
    /// excludes indirect pointers and instructions with Y-only operands.
    /// If the assembler selects zero page,X the whole object fits there.
    pub(super) fn indexed_by_x(&self) -> Option<String> {
        use Opcode::*;
        let opcode = self.opcode?;
        let base = self.operand.strip_suffix(",y")?;
        if !self.global_access || !base.starts_with("__eb_obj_") {
            return None;
        }
        let marker = match opcode {
            Sta => "cc8b:global-store",
            Lda | Adc | Sbc | And | Ora | Eor | Cmp => "cc8b:global-load",
            _ => return None,
        };
        Some(format!("    {} {base},x ; {marker}", opcode.mnemonic()))
    }

    fn empty(barrier: bool) -> Self {
        Self {
            opcode: None,
            operand: String::new(),
            reads: StateSet::EMPTY,
            writes: StateSet::EMPTY,
            memory: MemoryEffect::None,
            flow: Flow::Next,
            known: true,
            barrier,
            global_access: false,
            isolated_call: false,
            call_sets_nz: false,
            copies_of_a: StateSet::EMPTY,
        }
    }

    fn unknown() -> Self {
        Self {
            reads: StateSet::ALL,
            writes: StateSet::ALL,
            memory: MemoryEffect::Unknown,
            known: false,
            ..Self::empty(true)
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Analysis {
    /// Every vector uses the original source-line indices, including labels.
    pub effects: Vec<LineEffects>,
    pub successors: Vec<Vec<usize>>,
    pub live_in: Vec<StateSet>,
    pub live_out: Vec<StateSet>,
    // The graph is immutable after selection. Rewriting any line builds a
    // fresh Analysis, so these facts cannot outlive the graph they describe.
    all_known: bool,
    binary: bool,
    complete: bool,
    incoming: OnceCell<Vec<usize>>,
    predecessors: OnceCell<Option<Vec<Vec<usize>>>>,
}

impl Analysis {
    /// Whether the flags immediately before each line describe A. Both
    /// allocators use this to decide when TAX/TAY may replace a store.
    /// Stores preserve flags, but do not establish them. Stop at every join.
    pub(super) fn accumulator_flags(&self) -> Vec<bool> {
        let binary = self.binary_arithmetic();
        let mut known = StateSet::EMPTY;
        self.effects
            .iter()
            .map(|effect| {
                let before = known.intersects(StateSet::A);
                known = effect.fallthrough_flags(known, binary);
                before
            })
            .collect()
    }

    /// Retarget every use of a copied or promoted Y index through its
    /// last consumer. X and Y must remain unchanged along a single path.
    /// Callers separately check entry edges and any pending reservations.
    pub(super) fn index_uses_in_x(
        &self,
        start: usize,
        available: impl Fn(usize) -> bool,
    ) -> Option<Vec<(usize, Option<String>)>> {
        let mut uses = Vec::new();
        let mut at = start;
        while self.live_out[at].intersects(StateSet::Y) {
            let next = at + 1;
            let user = self.effects.get(next)?;
            if self.successors[at] != [next]
                || !user.known
                || user.flow != Flow::Next
                || user.opcode.is_none()
                || user.writes.intersects(StateSet::X | StateSet::Y)
                || !available(next)
            {
                return None;
            }
            let replacement = if user.reads.intersects(StateSet::Y) {
                Some(user.indexed_by_x()?)
            } else {
                None
            };
            uses.push((next, replacement));
            at = next;
        }
        Some(uses)
    }

    /// Only the compiler's BRK trap has opaque effects and a known exit.
    /// It observes all registers and storage, but cannot enter another
    /// block. Analyses that already treat opaque operations as barriers
    /// can still reason about paths that bypass the trap.
    pub(super) fn complete_control_flow(&self) -> bool {
        self.complete
    }

    pub(super) fn all_known(&self) -> bool {
        self.all_known
    }

    /// Reverse the internal control-flow edges without adding a synthetic
    /// entry. A failed lookup invalidates the whole predecessor relation.
    pub(super) fn predecessors(&self) -> Option<&[Vec<usize>]> {
        self.predecessors
            .get_or_init(|| {
                let mut predecessors = vec![Vec::new(); self.effects.len()];
                for (from, successors) in self.successors.iter().enumerate() {
                    for &to in successors {
                        predecessors.get_mut(to)?.push(from);
                    }
                }
                Some(predecessors)
            })
            .as_deref()
    }

    /// Include the external function entry as a predecessor. A label with
    /// one incoming branch at the start of a function is still a join.
    pub(super) fn incoming_counts(&self) -> &[usize] {
        self.incoming.get_or_init(|| {
            let mut counts = vec![0; self.effects.len()];
            if let Some(entry) = counts.first_mut() {
                *entry = 1;
            }
            for &to in self.successors.iter().flatten() {
                counts[to] += 1;
            }
            counts
        })
    }

    /// Native calls enter and return in binary mode. Do not infer that ADC
    /// and SBC have binary results if an instruction can change that mode.
    pub(super) fn binary_arithmetic(&self) -> bool {
        self.all_known && self.binary
    }
}

fn code(line: &str) -> &str {
    line.split_once(';').map_or(line, |(code, _)| code).trim()
}

fn symbol(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || b"_@.".contains(&c))
        && bytes.all(|c| c.is_ascii_alphanumeric() || b"_@.$".contains(&c))
}

fn label(line: &str) -> Option<&str> {
    let name = code(line).strip_suffix(':')?;
    symbol(name).then_some(name)
}

/// Only the emitter's expression alphabet is accepted. Expressions are not
/// evaluated: their numeric value cannot affect CPU-register use/def facts.
fn expression(text: &str) -> bool {
    let mut depth = 0usize;
    if text.is_empty() {
        return false;
    }
    for byte in text.bytes() {
        match byte {
            b'(' => depth += 1,
            b')' if depth != 0 => depth -= 1,
            b')' => return false,
            c if c.is_ascii_alphanumeric() || b"_@.$+-<>*/&|^~".contains(&c) => {}
            _ => return false,
        }
    }
    depth == 0
}

fn implied(op: Opcode) -> bool {
    use Opcode::*;
    matches!(
        op,
        Clc | Sec
            | Cld
            | Sed
            | Clv
            | Cli
            | Sei
            | Tax
            | Txa
            | Tay
            | Tya
            | Inx
            | Dex
            | Iny
            | Dey
            | Rts
            | Nop
            | Pha
            | Pla
            | Php
            | Plp
    )
}

fn branch(op: Opcode) -> bool {
    use Opcode::*;
    matches!(op, Bcc | Bcs | Beq | Bne | Bmi | Bpl | Bvc | Bvs)
}

/// Accept only the two long forms emitted by the 65816 backend. Direct-page indirect long has
/// a one-byte operand even though the referenced pointer is three bytes.
pub(crate) fn long_access_bytes(arg: &str) -> Option<usize> {
    if arg == "[__eb_a]" {
        return Some(2);
    }
    let digits = arg.strip_prefix("f:$")?;
    (digits.len() == 6 && digits.bytes().all(|c| c.is_ascii_hexdigit())).then_some(4)
}

/// Convert just the addressing shape needed by machine::Instruction::effects.
/// X-indexed symbolic forms are not yet represented in the shared Operand
/// enum; their base effect is identical and the X read is added explicitly.
fn operand(op: Opcode, text: &str) -> Option<(Operand, StateSet, bool)> {
    use Opcode::*;
    if implied(op) {
        return text
            .is_empty()
            .then_some((Operand::Implied, StateSet::EMPTY, false));
    }
    if branch(op) || op == Jsr {
        return symbol(text).then(|| (Operand::Label(text.into()), StateSet::EMPTY, false));
    }
    if op == Jmp {
        if let Some(inner) = text.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            return expression(inner).then(|| (Operand::Label(text.into()), StateSet::EMPTY, true));
        }
        return symbol(text).then(|| (Operand::Label(text.into()), StateSet::EMPTY, false));
    }
    if matches!(op, Asl | Lsr | Rol | Ror) && (text.is_empty() || text == "a") {
        return Some((Operand::Accumulator, StateSet::EMPTY, false));
    }
    if let Some(value) = text.strip_prefix('#') {
        if !matches!(
            op,
            Lda | Ldx | Ldy | Adc | Sbc | And | Ora | Eor | Cmp | Cpx | Cpy
        ) || !expression(value)
        {
            return None;
        }
        // Taking a compiler-storage address can expose a deferred store.
        let escape = value.contains("__eb_frames") || value.contains("__value");
        return Some((Operand::Immediate(0), StateSet::EMPTY, escape));
    }
    // The 65816 byte-width long modes have the same CPU register
    // effects as absolute LDA/STA. Keep a memory barrier for the device
    // and the three-byte scratch pointer used by indirect long.
    if matches!(op, Lda | Sta) && long_access_bytes(text).is_some() {
        return Some((
            Operand::AbsoluteLabel(text.into(), 0),
            StateSet::EMPTY,
            true,
        ));
    }
    if let Some(inner) = text.strip_prefix('(').and_then(|s| s.strip_suffix("),y")) {
        return expression(inner).then_some((Operand::IndirectY(0), StateSet::EMPTY, true));
    }
    if let Some(inner) = text.strip_prefix('(').and_then(|s| s.strip_suffix(",x)")) {
        return expression(inner)
            .then(|| (Operand::AbsoluteLabel(inner.into(), 0), StateSet::X, true));
    }
    if let Some(base) = text.strip_suffix(",x") {
        return expression(base)
            .then(|| (Operand::AbsoluteLabel(base.into(), 0), StateSet::X, false));
    }
    if let Some(base) = text.strip_suffix(",y") {
        return expression(base).then(|| {
            (
                Operand::AbsoluteLabelY(base.into(), 0),
                StateSet::EMPTY,
                false,
            )
        });
    }
    // Parenthesized unindexed memory is meaningful only for JMP on NMOS 6502.
    if text.starts_with('(') {
        return None;
    }
    expression(text).then(|| {
        (
            Operand::AbsoluteLabel(text.into(), 0),
            StateSet::EMPTY,
            false,
        )
    })
}

fn global_pointer(text: &str) -> bool {
    text.strip_prefix("(__eb_obj_")
        .and_then(|arg| arg.strip_suffix("),y"))
        .is_some_and(symbol)
}

/// Only compiler-produced pointer cells and indexed global operands can
/// carry these markers. Numeric addresses never imply a memory map.
fn global_access_operand(text: &str) -> bool {
    if matches!(text, "(__eb_src),y" | "(__eb_dst),y") || global_pointer(text) {
        return true;
    }
    let Some(base) = text.strip_suffix(",x").or_else(|| text.strip_suffix(",y")) else {
        return false;
    };
    let end = base.find(['+', '-']).unwrap_or(base.len());
    let (name, mut suffix) = base.split_at(end);
    if !name.starts_with("__eb_obj_") || name.len() == "__eb_obj_".len() || !symbol(name) {
        return false;
    }
    while !suffix.is_empty() {
        suffix = &suffix[1..];
        let end = suffix.find(['+', '-']).unwrap_or(suffix.len());
        if suffix[..end].is_empty()
            || !suffix[..end].bytes().all(|byte| byte.is_ascii_digit())
            || suffix[..end].parse::<u16>().is_err()
        {
            return false;
        }
        suffix = &suffix[end..];
    }
    true
}

fn line_effects(line: &str, call_inputs: &BTreeMap<String, StateSet>) -> LineEffects {
    let text = code(line);
    if text.is_empty() || label(line).is_some() {
        return LineEffects::empty(!text.is_empty());
    }
    let split = text.find(char::is_whitespace).unwrap_or(text.len());
    let (mnemonic, argument) = text.split_at(split);
    let Some(opcode) = Opcode::from_mnemonic(mnemonic) else {
        let mut unknown = LineEffects::unknown();
        // A contract trap never falls through to its diagnostic data bytes.
        if mnemonic == "brk" && argument.trim().is_empty() {
            unknown.flow = Flow::Return;
        }
        return unknown;
    };
    let argument: String = argument
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let Some((operand, index_reads, memory_barrier)) = operand(opcode, &argument) else {
        return LineEffects::unknown();
    };
    let effects = Instruction { opcode, operand }.effects();
    let marker = line.split_once(';').map(|(_, comment)| comment.trim());
    let global_access = match (opcode, marker) {
        (Opcode::Sta, Some("cc8b:global-store")) => global_access_operand(&argument),
        (Opcode::Lda, Some("cc8b:global-load"))
            if argument == "(__eb_src),y" || global_pointer(&argument) =>
        {
            true
        }
        (Opcode::Ldx | Opcode::Ldy, Some("cc8b:global-load")) => {
            argument.ends_with(if opcode == Opcode::Ldx { ",y" } else { ",x" })
                && argument.starts_with("__eb_obj_")
                && global_access_operand(&argument)
        }
        (
            Opcode::Lda
            | Opcode::Cmp
            | Opcode::Adc
            | Opcode::Sbc
            | Opcode::And
            | Opcode::Ora
            | Opcode::Eor,
            Some("cc8b:global-load"),
        ) => argument.starts_with("__eb_obj_") && global_access_operand(&argument),
        _ => false,
    };
    let reads = if opcode == Opcode::Jsr {
        // SP is read by JSR itself even if the callee has no register inputs.
        call_inputs
            .get(&argument)
            .copied()
            .map_or(StateSet::ALL, |inputs| inputs | StateSet::SP)
    } else {
        effects.reads | index_reads
    };
    LineEffects {
        opcode: Some(opcode),
        operand: argument,
        reads,
        writes: effects.writes,
        memory: effects.memory,
        flow: effects.flow,
        known: true,
        barrier: memory_barrier && !global_access || effects.flow != Flow::Next,
        global_access,
        isolated_call: false,
        call_sets_nz: false,
        copies_of_a: StateSet::EMPTY,
    }
}

/// Analyze one emitted function. `call_inputs` contains exact emitted JSR
/// operands and every CPU-state input required by that ABI (helper carry/flags
/// included). Missing callees conservatively observe and clobber all state.
/// This initial analysis has no evidence of callee register preservation.
///
/// `return_live` is the function's ABI output, e.g. A or A|X. It is seeded at
/// each RTS and at an unfinished fragment's fallthrough end. Switch dispatch
/// edges are keyed by their immediately preceding label; intervening blank
/// lines and comments do not hide it. Missing/ambiguous edges observe ALL.
pub(super) fn analyze(
    lines: &[String],
    indirect_edges: &BTreeMap<String, Vec<String>>,
    call_inputs: &BTreeMap<String, StateSet>,
    return_live: StateSet,
) -> Analysis {
    analyze_with_calls(
        lines,
        indirect_edges,
        call_inputs,
        &BTreeMap::new(),
        return_live,
    )
}

pub(super) fn analyze_with_calls(
    lines: &[String],
    indirect_edges: &BTreeMap<String, Vec<String>>,
    call_inputs: &BTreeMap<String, StateSet>,
    summaries: &BTreeMap<String, CallSummary>,
    return_live: StateSet,
) -> Analysis {
    analyze_fragment(
        lines,
        indirect_edges,
        call_inputs,
        summaries,
        return_live,
        return_live,
    )
}

/// A fragment can end in the middle of a function. Its fallthrough edge
/// can require different state from an actual RTS elsewhere in the graph.
pub(super) fn analyze_fragment(
    lines: &[String],
    indirect_edges: &BTreeMap<String, Vec<String>>,
    call_inputs: &BTreeMap<String, StateSet>,
    summaries: &BTreeMap<String, CallSummary>,
    return_live: StateSet,
    fallthrough_live: StateSet,
) -> Analysis {
    let n = lines.len();
    let mut effects: Vec<_> = lines
        .iter()
        .map(|line| line_effects(line, call_inputs))
        .collect();
    let mut labels = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(name) = label(line) {
            if labels.insert(name, index).is_some() {
                ambiguous.insert(name);
            }
        }
    }
    let target = |name: &str| {
        (!ambiguous.contains(name))
            .then(|| labels.get(name).copied())
            .flatten()
    };
    let mut successors = vec![Vec::new(); n];
    let mut external = vec![StateSet::EMPTY; n];
    let mut all_known = true;
    let mut binary = true;
    let mut complete = true;
    for index in 0..n {
        let effect = &mut effects[index];
        if effect.flow == Flow::Call && call_inputs.contains_key(&effect.operand) {
            if let Some(summary) = summaries.get(&effect.operand) {
                let clobbered =
                    (StateSet::A | StateSet::X | StateSet::Y).without(summary.preserved);
                effect.writes = effect
                    .writes
                    .without(StateSet::A | StateSet::X | StateSet::Y)
                    | clobbered;
                effect.isolated_call = summary.isolated;
                effect.call_sets_nz = summary.accumulator_flags;
                if effect.reads.intersects(StateSet::A) {
                    effect.copies_of_a = summary.copies_of_a;
                }
            }
        }
        let effect = &effects[index];
        let mut targets = Vec::new();
        let mut unresolved = false;
        match effect.flow {
            Flow::Return => {
                external[index] = if effect.known {
                    return_live
                } else {
                    StateSet::ALL
                };
            }
            Flow::Jump if effect.operand.starts_with('(') => {
                let site = (0..index).rev().find(|&i| !code(&lines[i]).is_empty());
                let listed = site
                    .and_then(|i| label(&lines[i]))
                    .and_then(|name| indirect_edges.get(name));
                if let Some(listed) = listed.filter(|targets| !targets.is_empty()) {
                    for name in listed {
                        if let Some(next) = target(name) {
                            targets.push(next);
                        } else {
                            unresolved = true;
                        }
                    }
                } else {
                    unresolved = true;
                }
            }
            Flow::Jump | Flow::Branch => {
                if let Some(next) = target(&effect.operand) {
                    targets.push(next);
                } else {
                    unresolved = true;
                }
                if effect.flow == Flow::Branch {
                    if index + 1 < n {
                        targets.push(index + 1);
                    } else {
                        external[index] |= fallthrough_live;
                    }
                }
            }
            Flow::Next | Flow::Call => {
                if index + 1 < n {
                    targets.push(index + 1);
                } else {
                    external[index] = fallthrough_live;
                }
            }
        }
        if unresolved {
            external[index] = StateSet::ALL;
            effects[index].known = false;
            effects[index].barrier = true;
        }
        if !effects[index].known {
            all_known = false;
            complete &= effects[index].flow == Flow::Return && targets.is_empty();
            // An unrecognized line may transfer control outside this graph.
            // Preserve fallthrough when present, but never call another
            // register dead merely because that unknown edge is unlisted.
            external[index] = StateSet::ALL;
        }
        binary &= !matches!(effects[index].opcode, Some(Opcode::Sed | Opcode::Plp));
        targets.sort_unstable();
        targets.dedup();
        successors[index] = targets;
    }
    let mut live_in = vec![StateSet::EMPTY; n];
    let mut live_out = live_in.clone();
    loop {
        let mut changed = false;
        for index in (0..n).rev() {
            let mut out = external[index];
            for &next in &successors[index] {
                out |= live_in[next];
            }
            let incoming = effects[index].reads | out.without(effects[index].writes);
            if incoming != live_in[index] || out != live_out[index] {
                live_in[index] = incoming;
                live_out[index] = out;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    Analysis {
        effects,
        successors,
        live_in,
        live_out,
        all_known,
        binary,
        complete,
        incoming: OnceCell::new(),
        predecessors: OnceCell::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::State;

    fn run(source: &str, returns: StateSet) -> Analysis {
        analyze(
            &source.lines().map(str::to_owned).collect::<Vec<_>>(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            returns,
        )
    }

    #[test]
    fn listing_facts_are_shared_and_scoped_to_the_current_graph() {
        let live = run("again:\n    dec n\n    bne again\n    rts", StateSet::EMPTY);
        assert!(live.all_known() && live.binary_arithmetic());
        assert!(live.incoming.get().is_none() && live.predecessors.get().is_none());
        assert_eq!(live.incoming_counts(), &[2, 1, 1, 1]);
        assert!(live.predecessors.get().is_none());
        let pred = live.predecessors().unwrap();
        assert_eq!(pred[0], [2]); // no synthetic entry in the reverse edges
        assert!(std::ptr::eq(pred, live.predecessors().unwrap()));
        assert!(std::ptr::eq(live.incoming_counts(), live.incoming_counts()));
        for op in ["sed", "plp"] {
            let changed = run(op, StateSet::EMPTY);
            assert!(changed.all_known() && !changed.binary_arithmetic());
        }
        let missing = run("bne missing", StateSet::EMPTY);
        assert!(!missing.all_known() && !missing.binary_arithmetic());
        assert!(!missing.complete_control_flow());
    }

    #[test]
    fn only_exact_compiler_global_access_markers_preserve_private_memory() {
        for (op, index, input, result) in [
            ("ldx", "y", State::Y, State::X),
            ("ldy", "x", State::X, State::Y),
        ] {
            let text = format!("{op} __eb_obj_data+2,{index} ; cc8b:global-load");
            let read = &run(&text, StateSet::EMPTY).effects[0];
            assert!(read.known && read.global_access && !read.barrier);
            assert!(read.reads.contains(input) && !read.reads.contains(State::A));
            assert!(read.writes.contains(result) && !read.writes.contains(State::A));
        }
        for op in ["lda", "adc", "sbc", "and", "eor", "ora", "cmp"] {
            let text = format!("{op} __eb_obj_data+21+0,y ; cc8b:global-load");
            let read = run(&text, StateSet::EMPTY);
            assert!(read.effects[0].global_access && !read.effects[0].barrier);
            assert!(read.effects[0].reads.contains(State::Y));
            assert_eq!(read.effects[0].reads.contains(State::A), op != "lda");
        }
        let read = run("lda (__eb_obj_ptr),y ; cc8b:global-load", StateSet::EMPTY);
        assert!(read.effects[0].global_access && !read.effects[0].barrier);
        assert!(read.effects[0].reads.contains(State::Y));
        assert!(read.effects[0].writes.contains(State::A));
        for target in [
            "(__eb_src),y",
            "(__eb_dst),y",
            "(__eb_obj_ptr),y",
            "__eb_obj_data+2,y",
            "__eb_obj_data-1+2,x",
        ] {
            let source = format!("sta {target} ; cc8b:global-store");
            let effects = &run(&source, StateSet::EMPTY).effects[0];
            assert!(
                effects.known && effects.global_access && !effects.barrier,
                "{source}"
            );
            assert_eq!(effects.memory, MemoryEffect::Unknown);
            assert!(effects.reads.contains(State::A));
            assert!(effects.reads.contains(if target.ends_with(",x") {
                State::X
            } else {
                State::Y
            }));
            assert_eq!(effects.writes, StateSet::EMPTY);
        }
        for source in [
            "sta (__eb_dst),y",
            "sta (__eb_obj_ptr),y",
            "lda (__eb_obj_ptr),y",
            "lda (__eb_obj_ptr),x ; cc8b:global-load",
            "sta (__eb_obj_),y ; cc8b:global-store",
            "sta (__eb_obj_ptr+1),y ; cc8b:global-store",
            "sta (__eb_obj_ptr),y ; cc8b:global-load",
            "lda (__eb_obj_ptr),y ; cc8b:global-store",
            "lda (__eb_src),y",
            "lda (__eb_src),y ; cc8b:global-load extra",
            "lda (__eb_frames+2),y ; cc8b:global-load",
            "lda (address),y ; cc8b:global-load",
            "lda __eb_obj_data+21+0,y",
            "lda __eb_obj_data+21+0,y ; cc8b:global-load extra",
            "lda (__eb_dst),y ; cc8b:global-load",
            "lda $8000,y ; cc8b:global-load",
            "ldx __eb_obj_data,x ; cc8b:global-load",
            "ldy __eb_obj_data,y ; cc8b:global-load",
            "ldx (__eb_src),y ; cc8b:global-load",
            "sta __eb_obj_data,y ; cc8b:global-load",
            "lda __eb_frames+1,y ; cc8b:global-load",
            "cmp __eb_frames+1,y ; cc8b:global-load",
            "adc (__eb_src),y ; cc8b:global-load",
            "lda __eb_obj_data+,y ; cc8b:global-load",
            "sta (__eb_dst),y ; prefix cc8b:global-store",
            "sta (__eb_dst),y ; cc8b:global-store extra",
            "sta (__eb_dst),y ; cc8b:global-store;",
            "sta ($40),y ; cc8b:global-store",
            "sta (user_pointer),y ; cc8b:global-store",
            "sta $8000,y ; cc8b:global-store",
            "sta $8000 ; cc8b:global-store",
            "sta __eb_frames+8,y ; cc8b:global-store",
            "sta __eb_obj_data ; cc8b:global-store",
            "sta __eb_obj_data+,y ; cc8b:global-store",
            "sta __eb_obj_data+999999999999999999999,y ; cc8b:global-store",
            "lda (__eb_dst),y ; cc8b:global-store",
            "inc __eb_obj_data,x ; cc8b:global-store",
            "jsr unknown ; cc8b:global-store",
            "label: ; cc8b:global-store",
        ] {
            assert!(
                !run(source, StateSet::EMPTY).effects[0].global_access,
                "{source}"
            );
        }
    }

    #[test]
    fn comments_labels_and_blank_lines_preserve_source_indices() {
        let result = run(
            "; comment\nentry: ; label\n\n lda #1 ; data\n rts",
            StateSet::A,
        );
        assert_eq!(result.effects.len(), 5);
        for index in 0..3 {
            assert!(result.effects[index].known);
            assert_eq!(result.effects[index].reads, StateSet::EMPTY);
            assert_eq!(result.effects[index].writes, StateSet::EMPTY);
        }
        assert!(!result.effects[0].barrier);
        assert!(result.effects[1].barrier);
        assert!(!result.effects[2].barrier);
        assert_eq!(result.successors[2], vec![3]);
    }

    #[test]
    fn word_return_keeps_a_and_x_live_at_rts() {
        let result = run("lda #4\nldx #9\nrts", StateSet::A | StateSet::X);
        assert_eq!(result.live_out[2], StateSet::A | StateSet::X);
        assert_eq!(result.live_in[2], StateSet::A | StateSet::X | StateSet::SP);
        assert!(result.live_out[0].contains(State::A));
        assert!(!result.live_in[0].contains(State::A));
        assert!(!result.live_in[0].contains(State::X));
    }

    #[test]
    fn fallthrough_state_is_independent_of_the_return_abi() {
        for last in ["sta first", "beq done", "jsr leaf"] {
            let lines = ["done:", "rts", "other:", last].map(str::to_owned);
            let result = analyze_fragment(
                &lines,
                &BTreeMap::new(),
                &BTreeMap::new(),
                &BTreeMap::new(),
                StateSet::D,
                StateSet::ALL,
            );
            assert_eq!(result.live_out[1], StateSet::D);
            assert_eq!(result.live_out[3], StateSet::ALL, "{last}");
        }
    }

    #[test]
    fn separate_flags_follow_their_actual_consumers() {
        let result = run(
            "cmp #4\nsta __eb_frames+8\nbcc carry\nbeq zero\ncarry:\nrts\nzero:\nrts",
            StateSet::EMPTY,
        );
        assert!(result.live_out[1].contains(State::C));
        assert!(result.live_out[1].contains(State::Z));
        assert!(!result.live_out[1].contains(State::N));
        assert!(!result.live_out[1].contains(State::V));
        assert_eq!(result.effects[1].writes, StateSet::EMPTY);
    }

    #[test]
    fn tied_accumulator_and_carry_survive_unrelated_register_work() {
        let result = run("adc #1\ntax\nldy #2\nadc #0\nrts", StateSet::A);
        assert!(result.effects[0].reads.contains(State::A));
        assert!(result.effects[0].reads.contains(State::C));
        assert!(result.effects[0].reads.contains(State::D));
        assert!(result.live_out[1].contains(State::A));
        assert!(result.live_out[1].contains(State::C));
        assert!(!result.effects[1].writes.contains(State::C));
        assert!(result.effects[1].writes.contains(State::N));
        assert!(result.effects[1].writes.contains(State::Z));
    }

    #[test]
    fn diamond_unions_register_demands_from_both_paths() {
        let result = run(
            "beq left\ntxa\njmp done\nleft:\ntya\ndone:\nrts",
            StateSet::A,
        );
        assert_eq!(result.successors[0], vec![1, 3]);
        assert!(result.live_in[0].contains(State::X));
        assert!(result.live_in[0].contains(State::Y));
        assert!(result.live_in[0].contains(State::Z));
        assert!(!result.live_in[0].contains(State::A));
    }

    #[test]
    fn loop_fixed_point_keeps_values_live_on_backedges() {
        let result = run("loop:\nsta result\ndex\nbne loop\nrts", StateSet::EMPTY);
        assert_eq!(result.successors[3], vec![0, 4]);
        assert!(result.live_out[3].contains(State::A));
        assert!(result.live_out[3].contains(State::X));
        assert!(result.live_in[0].contains(State::A));
        assert!(result.live_in[0].contains(State::X));
    }

    #[test]
    fn abi_call_inputs_are_live_and_all_outputs_are_clobbered() {
        let lines = ["jsr __eb_fn_byte", "txa", "rts"].map(str::to_owned);
        let inputs = BTreeMap::from([("__eb_fn_byte".into(), StateSet::A)]);
        let result = analyze(&lines, &BTreeMap::new(), &inputs, StateSet::A);
        assert_eq!(result.effects[0].reads, StateSet::A | StateSet::SP);
        assert_eq!(result.effects[0].writes, StateSet::ALL);
        assert!(result.live_out[0].contains(State::X));
        assert!(!result.live_in[0].contains(State::X));
        assert!(result.effects[0].barrier);
        assert_eq!(result.successors[0], vec![1]);
    }

    #[test]
    fn helper_flag_inputs_and_unknown_calls_are_conservative() {
        let lines = ["jsr __eb_helper", "jsr unknown", "rts"].map(str::to_owned);
        let inputs = BTreeMap::from([("__eb_helper".into(), StateSet::C | StateSet::Y)]);
        let result = analyze(&lines, &BTreeMap::new(), &inputs, StateSet::EMPTY);
        assert_eq!(
            result.effects[0].reads,
            StateSet::C | StateSet::Y | StateSet::SP
        );
        assert_eq!(result.effects[1].reads, StateSet::ALL);
        assert_eq!(result.live_in[1], StateSet::ALL);
    }

    #[test]
    fn indexed_addressing_reads_the_selected_index_register() {
        for (source, register) in [
            ("lda table,x", State::X),
            ("sta table,y", State::Y),
            ("lda (pointer),y", State::Y),
            ("sta (pointer,x)", State::X),
            ("ldx table, y", State::Y),
            ("ldy table, x", State::X),
        ] {
            let result = run(source, StateSet::EMPTY);
            assert!(result.effects[0].known, "{source}");
            assert!(result.effects[0].reads.contains(register), "{source}");
            assert_eq!(result.effects[0].memory, MemoryEffect::Unknown);
        }
    }

    #[test]
    fn accumulator_shifts_and_memory_shifts_have_distinct_effects() {
        let result = run("rol a\nror\nrol temp\nrts", StateSet::EMPTY);
        for index in 0..2 {
            assert!(result.effects[index].reads.contains(State::A));
            assert!(result.effects[index].writes.contains(State::A));
        }
        assert!(!result.effects[2].reads.contains(State::A));
        assert!(!result.effects[2].writes.contains(State::A));
        assert!(result.effects[2].reads.contains(State::C));
    }

    #[test]
    fn indirect_switch_successors_include_every_case() {
        let source =
            "dispatch:\n; retained comment\n\njmp (__eb_dst)\nleft:\ntxa\nrts\nright:\ntya\nrts";
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let edges = BTreeMap::from([(
            "dispatch".into(),
            vec!["left".into(), "right".into(), "left".into()],
        )]);
        let result = analyze(&lines, &edges, &BTreeMap::new(), StateSet::A);
        assert_eq!(result.successors[3], vec![4, 7]);
        assert!(result.effects[3].known);
        assert!(result.live_in[3].contains(State::X));
        assert!(result.live_in[3].contains(State::Y));
    }

    #[test]
    fn unknown_or_partial_switch_targets_observe_all_state() {
        let lines = ["dispatch:", "jmp (__eb_dst)", "left:", "rts"].map(str::to_owned);
        for edges in [
            BTreeMap::new(),
            BTreeMap::from([("dispatch".into(), vec!["left".into(), "missing".into()])]),
        ] {
            let result = analyze(&lines, &edges, &BTreeMap::new(), StateSet::EMPTY);
            assert!(!result.effects[1].known);
            assert_eq!(result.live_out[1], StateSet::ALL);
            assert_eq!(result.live_in[1], StateSet::ALL);
        }
    }

    #[test]
    fn missing_and_duplicate_direct_labels_fail_closed() {
        for source in [
            "jmp missing",
            "beq missing",
            "jmp target\ntarget:\nnop\ntarget:\nrts",
        ] {
            let result = run(source, StateSet::EMPTY);
            assert!(!result.effects[0].known, "{source}");
            assert_eq!(result.live_out[0], StateSet::ALL, "{source}");
            assert_eq!(result.live_in[0], StateSet::ALL, "{source}");
        }
    }

    #[test]
    fn unknown_instructions_directives_and_malformed_operands_fail_closed() {
        for source in [
            "phx",
            ".byte $11",
            "lda (pointer",
            "sta #4",
            "tax garbage",
            "lda a,b,c",
            "entry: lda #1",
        ] {
            let result = run(source, StateSet::EMPTY);
            assert!(!result.effects[0].known, "{source}");
            assert!(result.effects[0].barrier, "{source}");
            assert_eq!(result.effects[0].reads, StateSet::ALL, "{source}");
            assert_eq!(result.effects[0].writes, StateSet::ALL, "{source}");
            assert_eq!(result.live_out[0], StateSet::ALL, "{source}");
        }
    }

    #[test]
    fn address_escapes_and_indirect_accesses_are_memory_barriers() {
        for source in [
            "lda #<(__eb_frames+4)",
            "lda #>example__value4",
            "lda (__eb_src),y",
            "sta (__eb_dst),y",
        ] {
            let result = run(source, StateSet::EMPTY);
            assert!(result.effects[0].known, "{source}");
            assert!(result.effects[0].barrier, "{source}");
        }
        assert!(!run("lda #<table", StateSet::EMPTY).effects[0].barrier);
    }

    #[test]
    fn trap_has_no_fallthrough_and_conservatively_observes_state() {
        let result = run("brk\n.byte 1\nlda #0", StateSet::EMPTY);
        assert!(result.successors[0].is_empty());
        assert_eq!(result.effects[0].flow, Flow::Return);
        assert_eq!(result.live_in[0], StateSet::ALL);
        assert!(!result.complete_control_flow()); // unparsed data directive
        let trap = run("stop:\nbrk\nnop\njmp stop", StateSet::EMPTY);
        assert!(trap.complete_control_flow());
        assert!(!trap.effects[1].known);
        assert_eq!(trap.live_out[1], StateSet::ALL);
        for unknown in ["brk #1", "xyz", "bne missing", "jmp (ptr)"] {
            assert!(!run(unknown, StateSet::EMPTY).complete_control_flow());
        }
    }

    #[test]
    fn empty_input_and_fragment_end_have_defined_results() {
        let result = analyze(&[], &BTreeMap::new(), &BTreeMap::new(), StateSet::A);
        assert!(result.live_in.is_empty());
        let result = run("nop", StateSet::X);
        assert_eq!(result.live_in[0], StateSet::X);
        assert_eq!(result.live_out[0], StateSet::X);
    }

    #[test]
    fn effects_match_shared_machine_model_for_every_supported_opcode() {
        use Opcode::*;
        let instructions = [
            (Lda, "#1"),
            (Ldx, "#1"),
            (Ldy, "#1"),
            (Sta, "cell"),
            (Stx, "cell"),
            (Sty, "cell"),
            (Adc, "#1"),
            (Sbc, "#1"),
            (And, "#1"),
            (Ora, "#1"),
            (Eor, "#1"),
            (Cmp, "#1"),
            (Cpx, "#1"),
            (Cpy, "#1"),
            (Bit, "cell"),
            (Asl, "a"),
            (Lsr, "a"),
            (Rol, "a"),
            (Ror, "a"),
            (Inc, "cell"),
            (Dec, "cell"),
            (Clc, ""),
            (Sec, ""),
            (Cld, ""),
            (Sed, ""),
            (Clv, ""),
            (Cli, ""),
            (Sei, ""),
            (Tax, ""),
            (Txa, ""),
            (Tay, ""),
            (Tya, ""),
            (Inx, ""),
            (Dex, ""),
            (Iny, ""),
            (Dey, ""),
            (Bcc, "target"),
            (Bcs, "target"),
            (Beq, "target"),
            (Bne, "target"),
            (Bmi, "target"),
            (Bpl, "target"),
            (Bvc, "target"),
            (Bvs, "target"),
            (Jmp, "target"),
            (Jsr, "target"),
            (Rts, ""),
            (Nop, ""),
            (Pha, ""),
            (Pla, ""),
            (Php, ""),
            (Plp, ""),
        ];
        for (opcode, argument) in instructions {
            let line = format!("{} {argument}", opcode.mnemonic());
            let actual = line_effects(&line, &BTreeMap::new());
            let (operand, _, _) = operand(opcode, argument).unwrap();
            let expected = Instruction { opcode, operand }.effects();
            assert!(actual.known, "{line}");
            assert_eq!(actual.reads, expected.reads, "{line}");
            assert_eq!(actual.writes, expected.writes, "{line}");
            assert_eq!(actual.flow, expected.flow, "{line}");
        }
    }
}
