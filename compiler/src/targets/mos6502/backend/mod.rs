//! Static, nonrecursive native 6502 ABI. Callers enter in binary mode.
use super::link::ZeroPage;
use crate::c99::call_graph::{CallGraph, CallSites};
use crate::c99::copy::ProofCache;
use crate::c99::ir::*;
use crate::c99::verify::destination;
use crate::targets::w65816::far;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;
mod abi;
mod addressing;
mod aggregate_copy;
mod arithmetic;
mod auto_page;
mod byte_update;
mod call_preservation;
mod conditional_shift;
mod cursor;
mod fill;
mod finish;
mod frame_slots;
mod global_writes;
mod helpers;
mod index_reuse;
mod inline;
mod outline;
mod peephole;
mod pointer_flow;
#[cfg(test)]
mod pointer_tests;
mod predicates;
mod register_alloc;
mod register_constants;
mod register_countdown;
mod register_dead;
mod register_distance;
mod register_flow;
mod register_forward;
mod register_globals;
mod register_indices;
mod register_liveness;
mod register_loops;
mod register_pages;
mod register_promotion;
mod register_select;
mod reroll;
mod result_placement;
mod rotate;
mod selection;
mod shift_branch;
mod single_call;
mod snapshot_store;
mod storage;
mod stride;
mod suffix;
mod switch;
mod symbols;
mod video;
mod wrap;

pub use crate::targets::w65816::{emit_65816_with_profile, image_stats_65816};
pub use selection::image_stats;
use symbols::{global_symbol, local_symbol, scratch_byte, Scratch};

// The 65816 selector runs on the same byte-width stream. Only expose
// the shared ABI, expression parser, size model and live-out facts.
pub(in crate::targets) use outline::expression as parse_operand;
pub(in crate::targets) use register_flow::exposed_locals;
pub(in crate::targets) use register_liveness::long_access_bytes;
pub(in crate::targets) use selection::{instruction_bytes, measure};

/// The allocator can keep a value across a call that preserves its register.
/// Later instruction selection must use the same summaries as the winning
/// image or it can incorrectly discard the definition before the call.
#[derive(Clone, Default)]
pub(in crate::targets) struct CallEffects {
    inputs: BTreeMap<String, crate::machine::StateSet>,
    summaries: BTreeMap<String, register_liveness::CallSummary>,
    signatures: BTreeMap<String, abi::Signature>,
}

impl CallEffects {
    /// The 65816 selection pass runs after callers may have consumed a
    /// callee's N/Z postcondition. Keep that contract live at its returns.
    pub(in crate::targets) fn return_live(
        &self,
        program: &Program,
        function: &Function,
    ) -> crate::machine::StateSet {
        use crate::machine::StateSet;
        let mut live = abi::return_live(program, function);
        if self
            .summaries
            .get(&format!("__eb_fn_{}", function.name))
            .is_some_and(|summary| summary.accumulator_flags)
        {
            live |= StateSet::N | StateSet::Z;
        }
        live
    }

    pub(in crate::targets) fn live_after(
        &self,
        lines: &[String],
        returns: crate::machine::StateSet,
        fallthrough: crate::machine::StateSet,
    ) -> Vec<crate::machine::StateSet> {
        register_liveness::analyze_fragment(
            lines,
            &BTreeMap::new(),
            &self.inputs,
            &self.summaries,
            returns,
            fallthrough,
        )
        .live_out
    }
}

pub(in crate::targets) struct Layout {
    pub text: String,
    pub calls: CallEffects,
    direct: BTreeSet<String>,
    body_bytes: Vec<Option<usize>>,
    /// Converged, per-instruction global-store proofs on this exact IR.
    stores: Vec<Vec<bool>>,
    bytes: Option<(usize, usize)>,
    hot_calls: usize,
    spare_page: usize,
    pub frame_spill: Option<FrameSpill>,
}

/// The complete call-frame overlay must fit after scratch, globals and
/// alignment. The flat linker cannot put just part of it in zero page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSpill {
    pub required: usize,
    pub available: usize,
}

pub struct FlatOutput {
    pub assembly: String,
    pub frame_spill: Option<FrameSpill>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Known {
    Constant(u32),
    Address(String, i32),
    Storage(String),
    Offset(ValueId, u16),
    /// A word difference consumed only by adding back the same relocation.
    /// The final address retains the original pointer as its operand.
    CancelledDifference(ValueId),
    /// A relocatable symbol plus an unrestricted word index, used once.
    Relocated(String, i32, ValueId),
    /// A bounded allocated-object address with a captured byte-valued index.
    Indexed(String, i32, ValueId),
    /// A stable pointer slot plus Y with a proved non-wrapping offset.
    IndirectIndex {
        base: ValueId,
        index: ValueId,
    },
    /// A zero-extension whose sole consumer can read the original byte.
    WidenedByte(ValueId),
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::targets) enum MosCpu {
    #[default]
    Nmos6502,
    W65C816,
}

#[derive(Clone, Default)]
struct Frame {
    cpu: MosCpu,
    /// Allow bounded code growth only in the NMOS speed configuration.
    speed: bool,
    bounded_accesses: BTreeSet<ValueId>,
    /// All user accesses in this function and its callees stay within declared objects.
    isolated: bool,
    /// A single-use value can be captured directly in the next callee's frame.
    outgoing: BTreeMap<ValueId, usize>,
    /// Disjoint load/store pairs selected before coloring. Keep the same
    /// proof through emission so the omitted snapshot can never be read.
    copies: BTreeMap<usize, crate::c99::aggregate_copy::Plan>,
    /// Exact argument and result symbols used for direct calls after final layout.
    callee_slots: BTreeMap<String, (usize, usize)>,
    locals: Vec<usize>,
    values: Vec<Option<usize>>,
    known: Vec<Option<Known>>,
    scaled: BTreeMap<usize, addressing::ScaledAccess>,
    /// Converged IR facts are independent of layout and frame refinement.
    operand_maxima: Vec<[Option<u32>; 2]>,
    /// Non-escaping, ordinary physical bytes in the flat zero-page overlay.
    /// Empty for custom adapters and overlays that must stay in main RAM.
    indirect_bytes: BTreeSet<usize>,
    /// Unmodified global word snapshots whose actual allocation fits in zero page.
    indirect_globals: BTreeSet<ValueId>,
    result: usize,
    /// End of the named locals and return slot, before temporary storage.
    fixed_size: usize,
    /// Required alignment of the frame in the activation arena.
    alignment: usize,
    size: usize,
    base: usize,
}
fn align(value: usize, alignment: usize) -> usize {
    (value + alignment - 1) & !(alignment - 1)
}
fn use_counts(f: &Function) -> Vec<usize> {
    let mut uses = vec![0; f.values.len()];
    for value in f.instructions.iter().flat_map(operands) {
        uses[value] += 1;
    }
    uses
}

// Code generation also needs storage for address-taken values, even
// where taking the address does not read the stored bytes.
fn operands(inst: &Inst) -> Vec<ValueId> {
    match inst {
        Inst::Address {
            address: Address::Value(v),
            ..
        } => vec![*v],
        _ => crate::c99::verify::uses(inst),
    }
}
fn effective_operands(inst: &Inst, known: &[Option<Known>]) -> Vec<ValueId> {
    let mut values = operands(inst);
    // A deferred (base),Y address needs two snapshots. Either can be a
    // temporary and the index may in turn forward a zero-extended byte.
    // Iterate over appended bases too, just like other deferred operands.
    let mut i = 0;
    while i < values.len() {
        let mut value = values[i];
        loop {
            value = match &known[value] {
                Some(Known::Offset(base, _) | Known::CancelledDifference(base)) => *base,
                Some(Known::IndirectIndex { base, index }) => {
                    values.push(*base);
                    *index
                }
                Some(Known::Indexed(_, _, index) | Known::Relocated(_, _, index)) => *index,
                Some(Known::WidenedByte(source)) => *source,
                _ => break,
            };
        }
        values[i] = value;
        i += 1;
    }
    values
}
fn expression(name: &str, addend: i32) -> String {
    if addend == 0 {
        name.into()
    } else {
        format!("({name}{addend:+})")
    }
}
#[cfg(test)]
fn known_values(f: &Function, program: &Program) -> Vec<Option<Known>> {
    let bounds = crate::c99::range::index_operand_maxima(f, program, &mut Default::default())
        .unwrap_or_default();
    address_plan(f, program, &Default::default(), &bounds).known
}

struct AddressPlan {
    known: Vec<Option<Known>>,
    scaled: BTreeMap<usize, addressing::ScaledAccess>,
}

fn address_plan(
    f: &Function,
    program: &Program,
    accesses: &global_writes::AccessPlan,
    operand_maxima: &[[Option<u32>; 2]],
) -> AddressPlan {
    let global_stores = storage::GlobalStores::new(f, &accesses.stores);
    let inputs = addressing::AddressInputs::new(f, program, operand_maxima);
    let (count, address_taken, uses) = (&inputs.count, &inputs.address_taken, &inputs.uses);
    let mut known = vec![None; count.len()];
    loop {
        let mut changed = false;
        for (position, inst) in f.instructions.iter().enumerate() {
            let Some(dst) = destination(inst) else {
                continue;
            };
            if dst >= count.len() || count[dst] != 1 || known[dst].is_some() || address_taken[dst] {
                continue;
            }
            let value = match inst {
                Inst::Const { value, .. } => Some(Known::Constant(*value)),
                Inst::Address { address, .. } => match address {
                    Address::Global(s) => Some(Known::Address(global_symbol(program, s), 0)),
                    Address::Local(id) => Some(Known::Address(local_symbol(f, *id), 0)),
                    Address::Value(id) => Some(Known::Address(format!("{}__value{id}", f.name), 0)),
                },
                Inst::Copy { src, .. } => match known.get(*src).cloned().flatten() {
                    Some(Known::Storage(_)) => None,
                    other => other,
                },
                Inst::Cast {
                    src,
                    boolean: false,
                    ..
                } if f.values[dst].size == f.values[*src].size => match &known[*src] {
                    Some(Known::Storage(_)) => None,
                    other => other.clone(),
                },
                // A small aggregate immediately returned by value has no
                // intervening effect to snapshot. Keep larger values in
                // memory for the copy helper, which takes a slot address.
                Inst::Load {
                    address,
                    volatile: false,
                    ..
                } if (5..=8).contains(&f.values[dst].size)
                    && uses[dst] == [position + 1]
                    && matches!(f.instructions.get(position + 1),
                        Some(Inst::Return(Some(v))) if *v == dst) =>
                {
                    match &known[*address] {
                        Some(Known::Address(name, 0))
                            if f.locals.iter().enumerate().any(|(id, l)| {
                                !l.volatile
                                    && l.size == f.values[dst].size
                                    && local_symbol(f, id) == *name
                            }) =>
                        {
                            Some(Known::Storage(name.clone()))
                        }
                        _ => None,
                    }
                }
                Inst::Load {
                    address,
                    volatile: false,
                    ..
                } if f.values[dst].size <= 4 => storage::load(
                    program,
                    &known,
                    &uses[dst],
                    position,
                    dst,
                    *address,
                    &global_stores,
                ),
                Inst::Binary { op, lhs, rhs, .. } => match (&known[*lhs], &known[*rhs], op) {
                    (Some(Known::Address(s, o)), Some(Known::Constant(n)), Binary::Add) => {
                        Some(Known::Address(s.clone(), o.wrapping_add(*n as i32)))
                    }
                    (Some(Known::Address(s, o)), Some(Known::Constant(n)), Binary::Sub) => {
                        Some(Known::Address(s.clone(), o.wrapping_sub(*n as i32)))
                    }
                    (Some(Known::Constant(n)), Some(Known::Address(s, o)), Binary::Add) => {
                        Some(Known::Address(s.clone(), o.wrapping_add(*n as i32)))
                    }
                    _ => {
                        let facts = inputs.facts(&known);
                        let indexed = facts
                            .indexed(position, dst, *op, *lhs, *rhs, &accesses.stores)
                            .or_else(|| {
                                facts.indirect(position, dst, accesses.indexed.get(&position)?)
                            });
                        if let Some(indexed) = indexed {
                            known[dst] = Some(indexed);
                            changed = true;
                            continue;
                        }
                        let pair = match op {
                            Binary::Add => match (&known[*lhs], &known[*rhs]) {
                                (_, Some(Known::Constant(n))) => Some((*lhs, *n as u16)),
                                (Some(Known::Constant(n)), _) => Some((*rhs, *n as u16)),
                                _ => None,
                            },
                            Binary::Sub => match known[*rhs] {
                                Some(Known::Constant(n)) => Some((*lhs, (n as u16).wrapping_neg())),
                                _ => None,
                            },
                            _ => None,
                        };
                        pair.and_then(|(base, offset)| {
                            if f.values[dst].size != 2
                                || f.values[base].size != 2
                                || count[base] != 1
                                || address_taken[base]
                            {
                                return None;
                            }
                            let address_only =
                                uses[dst].iter().all(|&index| match &f.instructions[index] {
                                    Inst::Load { address, .. } => *address == dst,
                                    Inst::Store { address, src, .. } => {
                                        *address == dst && *src != dst
                                    }
                                    _ => false,
                                });
                            if !address_only || uses[dst].is_empty() {
                                return None;
                            }
                            // One textual definition may execute repeatedly in
                            // a loop. Keep this deferred pointer computation in
                            // the original straight-line region so its base is
                            // still the snapshot used by the C expression.
                            let last = *uses[dst].iter().max().unwrap();
                            if uses[dst].iter().any(|&index| index <= position)
                                || f.instructions[position + 1..last].iter().any(|inst| {
                                    matches!(
                                        inst,
                                        Inst::Label(_)
                                            | Inst::Jump(_)
                                            | Inst::Branch { .. }
                                            | Inst::Contract { .. }
                                            | Inst::Guard { .. }
                                            | Inst::Trap { .. }
                                            | Inst::Return(_)
                                    )
                                })
                            {
                                return None;
                            }
                            if let Some(Known::Storage(name)) = &known[base] {
                                let last = uses[dst].iter().copied().max().unwrap_or(position);
                                if f.instructions[position + 1..last].iter().enumerate().any(
                                    |(relative, inst)| {
                                        let at = position + 1 + relative;
                                        if matches!(inst, Inst::Store { .. }) {
                                            return !global_stores.preserves_storage(
                                                name,
                                                f.values[base].size,
                                                at,
                                            );
                                        }
                                        matches!(
                                            inst,
                                            Inst::Vram { .. }
                                                | Inst::FarLoad { .. }
                                                | Inst::FarStore { .. }
                                                | Inst::Fill { .. }
                                                | Inst::Call { .. }
                                                | Inst::Label(_)
                                                | Inst::Jump(_)
                                                | Inst::Branch { .. }
                                                | Inst::Contract { .. }
                                                | Inst::Guard { .. }
                                                | Inst::Trap { .. }
                                                | Inst::Load { volatile: true, .. }
                                        )
                                    },
                                ) {
                                    return None;
                                }
                            }
                            Some(Known::Offset(base, offset))
                        })
                    }
                },
                _ => None,
            };
            if value.is_some() {
                known[dst] = value;
                changed = true;
            }
        }
        if !changed {
            // Prefer a bounded, displaced byte index to a relocated word
            // pointer. A relocation can otherwise consume the constant sum
            // before we know the variable part fits in X or Y.
            let offsets = inputs.facts(&known).displaced_indices();
            for (id, fact) in offsets {
                known[id] = Some(fact);
            }
            addressing::relocate_words(f, &mut known, count, address_taken, uses);
            let facts = inputs.facts(&known);
            let scaled = facts.scaled_accesses();
            for (id, fact) in facts.byte_extensions() {
                known[id] = Some(fact);
            }
            return AddressPlan { known, scaled };
        }
    }
}
fn bit_set(bits: &mut [u64], v: usize) {
    bits[v / 64] |= 1u64 << (v % 64);
}
fn bit_clear(bits: &mut [u64], v: usize) {
    bits[v / 64] &= !(1u64 << (v % 64));
}
fn bit_values(bits: &[u64]) -> impl Iterator<Item = usize> + '_ {
    bits.iter()
        .enumerate()
        .flat_map(|(w, &v)| (0..64).filter_map(move |b| ((v >> b) & 1 != 0).then_some(w * 64 + b)))
}

/// A private local returned by every exit can itself be the ABI result object.
/// Restrict this to complete objects whose final loads are already proven to
/// read current storage. Parameters, volatile objects and escaped addresses
/// retain separate storage; saved snapshots and mixed return paths do too.
fn returned_local(f: &Function, known: &[Option<Known>]) -> Option<LocalId> {
    let result = f.return_type?;
    if result.size > 8 {
        return None;
    }
    let mut candidate = None;
    for inst in &f.instructions {
        if let Inst::Return(value) = inst {
            let Some(Known::Storage(name)) = known.get((*value)?).and_then(Option::as_ref) else {
                return None;
            };
            let local = (0..f.locals.len()).find(|&id| *name == local_symbol(f, id))?;
            if candidate.is_some_and(|previous| previous != local) {
                return None;
            }
            candidate = Some(local);
        }
    }
    let local = candidate?;
    if f.params.contains(&local)
        || f.locals[local].volatile
        || f.locals[local].size != result.size
        || register_flow::exposed_locals(f).contains(&local)
    {
        return None;
    }
    Some(local)
}

#[cfg(test)]
fn frame(f: &Function, program: &Program) -> Result<Frame, String> {
    let bounds = crate::c99::range::index_operand_maxima(f, program, &mut Default::default())
        .unwrap_or_default();
    frame_with_accesses(f, program, &Default::default(), bounds)
}
fn frame_with_accesses(
    f: &Function,
    program: &Program,
    accesses: &global_writes::AccessPlan,
    operand_maxima: Vec<[Option<u32>; 2]>,
) -> Result<Frame, String> {
    let AddressPlan { known, scaled } = address_plan(f, program, accesses, &operand_maxima);
    let mut frame = Frame {
        known,
        scaled,
        operand_maxima,
        ..Frame::default()
    };
    allocate_storage(f, &mut frame, |_| false)?;
    Ok(frame)
}

fn allocate_storage(
    f: &Function,
    frame: &mut Frame,
    captured: impl Fn(ValueId) -> bool,
) -> Result<(), String> {
    frame.size = 0;
    frame.alignment = frame_slots::CELL;
    frame.locals.clear();
    for local in &f.locals {
        let alignment = usize::from(local.alignment.max(1));
        if !alignment.is_power_of_two() {
            return Err("invalid local alignment".into());
        }
        frame.alignment = frame.alignment.max(alignment);
        frame.size = align(frame.size, alignment);
        frame.locals.push(frame.size);
        frame.size += usize::from(local.size);
    }
    if let Some(local) = returned_local(f, &frame.known) {
        frame.result = frame.locals[local];
    } else {
        frame.result = frame.size;
        frame.size += f.return_type.map_or(0, |t| usize::from(t.size));
    }
    frame.fixed_size = frame.size;
    let temp_base = align(frame.size, frame_slots::CELL);
    let n = f.instructions.len();
    let words = f.values.len().div_ceil(64);
    let mut labels = HashMap::new();
    for (i, inst) in f.instructions.iter().enumerate() {
        if let Inst::Label(l) = inst {
            labels.insert(*l, i);
        }
        for v in operands(inst).into_iter().chain(destination(inst)) {
            if v >= f.values.len() {
                return Err(format!("{}: invalid value {v}", f.name));
            }
        }
    }
    let mut successors = vec![vec![]; n];
    for (i, inst) in f.instructions.iter().enumerate() {
        let targets = match inst {
            Inst::Jump(l) => vec![*l],
            Inst::Branch { yes, no, .. } => vec![*yes, *no],
            Inst::Return(_) | Inst::Trap { .. } => continue,
            _ => {
                if i + 1 < n {
                    successors[i].push(i + 1);
                }
                continue;
            }
        };
        for target in targets {
            successors[i].push(*labels.get(&target).ok_or("missing branch label")?);
        }
    }
    let mut incoming = vec![vec![0u64; words]; n];
    let mut outgoing = incoming.clone();
    loop {
        let mut changed = false;
        for i in (0..n).rev() {
            let mut live = vec![0u64; words];
            for &next in &successors[i] {
                for (a, b) in live.iter_mut().zip(&incoming[next]) {
                    *a |= *b;
                }
            }
            outgoing[i] = live.clone();
            if let Some(dst) = destination(&f.instructions[i]) {
                bit_clear(&mut live, dst);
            }
            for v in effective_operands(&f.instructions[i], &frame.known) {
                if frame.known[v].is_none() {
                    bit_set(&mut live, v);
                }
            }
            if incoming[i] != live {
                incoming[i] = live;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut edges = vec![BTreeSet::new(); f.values.len()];
    for inst in &f.instructions {
        if let Inst::Address {
            address: Address::Value(pinned),
            ..
        } = inst
        {
            for v in 0..f.values.len() {
                if v != *pinned && frame.known[v].is_none() {
                    edges[*pinned].insert(v);
                    edges[v].insert(*pinned);
                }
            }
        }
    }
    for (i, inst) in f.instructions.iter().enumerate() {
        if let Some(dst) = destination(inst) {
            if frame.known[dst].is_some() {
                continue;
            }
            let mut live: Vec<_> = bit_values(&outgoing[i]).collect();
            // Scalar cells allow exact in-place reuse. Aggregates prohibit
            // partial overlaps because a value copy must preserve its source.
            if f.values[dst].size > 4 {
                live.extend(effective_operands(inst, &frame.known));
            }
            for v in live {
                if v != dst && frame.known[v].is_none() {
                    edges[dst].insert(v);
                    edges[v].insert(dst);
                }
            }
        }
    }
    let mut order: Vec<_> = (0..f.values.len())
        .filter(|&v| frame.known[v].is_none() && !captured(v))
        .collect();
    order.sort_by_key(|&v| {
        (
            std::cmp::Reverse(edges[v].len()),
            std::cmp::Reverse(f.values[v].size),
            v,
        )
    });
    let allocation = |v: ValueId| align(usize::from(f.values[v].size), frame_slots::CELL);
    frame.values = vec![None; f.values.len()];
    for v in order {
        let size = allocation(v);
        if size == 0 {
            return Err("zero-sized value".into());
        }
        let mut offset = 0;
        loop {
            let collision = edges[v]
                .iter()
                .filter_map(|&other| frame.values[other].map(|p| (p, allocation(other))))
                .find(|&(p, s)| offset < p + s && p < offset + size);
            if let Some((p, s)) = collision {
                offset = p + s;
            } else {
                break;
            }
        }
        frame.values[v] = Some(offset);
        frame.size = frame.size.max(temp_base + offset + size);
    }
    for offset in frame.values.iter_mut().flatten() {
        *offset += temp_base;
    }
    Ok(())
}

#[cfg(test)]
fn frames(program: &Program) -> Result<Vec<Frame>, String> {
    initial_frames(program, &call_graph(program)?)
}

#[cfg(test)]
fn initial_frames(program: &Program, graph: &CallGraph) -> Result<Vec<Frame>, String> {
    let bounds = global_writes::ProgramBounds::analyze(program, &mut ProofCache::default());
    frames_with_bounds(program, graph, &bounds).map(|(frames, _)| frames)
}

fn frames_with_bounds(
    program: &Program,
    graph: &CallGraph,
    bounds: &global_writes::ProgramBounds,
) -> Result<(Vec<Frame>, Vec<global_writes::AccessPlan>), String> {
    use crate::c99::range::{index_operand_maxima, IndexFacts};
    let mut arguments = HashMap::<&str, Vec<u32>>::new();
    let mut frames: Vec<_> = program.functions.iter().map(|_| Frame::default()).collect();
    let mut plans: Vec<_> = frames
        .iter()
        .map(|_| global_writes::AccessPlan::default())
        .collect();
    for &id in &graph.order {
        let f = &program.functions[id];
        let mut facts = IndexFacts {
            isolation: bounds.local_isolation(f),
            ..IndexFacts::default()
        };
        if graph.private[id] {
            facts.inputs = arguments.remove(f.name.as_str()).unwrap_or_default();
        }
        let bounds = index_operand_maxima(f, program, &mut facts).unwrap_or_default();
        if !bounds.is_empty() {
            for (at, base, index) in facts.page_reads {
                plans[id].indexed.insert(
                    at,
                    global_writes::IndexedWindow {
                        base,
                        index,
                        width: 1,
                        page_read: true,
                    },
                );
            }
        }
        // Every call contributes, including repeated calls from one caller.
        // A missing analysis or unobserved site contributes the full domain.
        for (at, inst) in f.instructions.iter().enumerate() {
            if let Inst::Call { function, args, .. } = inst {
                let maxima = arguments
                    .entry(function)
                    .or_insert_with(|| vec![0; args.len()]);
                if let Some(site) = facts
                    .calls
                    .get(&at)
                    .filter(|site| site.len() == maxima.len())
                {
                    for (max, &n) in maxima.iter_mut().zip(site) {
                        *max = (*max).max(n);
                    }
                } else {
                    maxima.fill(u32::MAX);
                }
            }
        }
        frames[id] = frame_with_accesses(f, program, &Default::default(), bounds)?;
    }
    layout_frames(graph, &mut frames)?;
    Ok((frames, plans))
}

/// Refine loads and indexed addresses once from caller-proven windows. The proof
/// comes from conservative frames, never from facts it enables itself.
fn refine_frames(
    program: &Program,
    graph: &CallGraph,
    original: Vec<Frame>,
    accesses: &[global_writes::AccessPlan],
) -> Result<Vec<Frame>, String> {
    let mut frames = program
        .functions
        .iter()
        .zip(original)
        .zip(accesses)
        .map(|((function, frame), plan)| {
            if !plan.indexed.is_empty() || plan.stores.iter().any(|&known_global| known_global) {
                frame_with_accesses(function, program, plan, frame.operand_maxima)
            } else {
                Ok(frame)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    layout_frames(graph, &mut frames)?;
    Ok(frames)
}

fn call_graph(program: &Program) -> Result<CallGraph, String> {
    CallGraph::acyclic(program)?
        .ok_or_else(|| "recursive call graph is unsupported by static 6502 ABI".into())
}

fn layout_frames(graph: &CallGraph, frames: &mut [Frame]) -> Result<(), String> {
    for frame in frames.iter_mut() {
        frame.base = 0;
    }
    for &i in &graph.order {
        let end = frames[i].base + frames[i].size;
        for &next in &graph.edges[i] {
            let child = &mut frames[next];
            child.base = child.base.max(align(end, child.alignment));
        }
    }
    if frames.iter().any(|f| f.base + f.size > 65535) {
        return Err("activation arena exceeds 16-bit address space".into());
    }
    Ok(())
}
/// Size/speed choices for native whole-program emission.
/// Storage available to the flat linker. The same bounds must be supplied
/// to link::build_in. External adapters retain their own segment policy.
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    pub page: ZeroPage,
    pub zp_frames: bool,
    /// Price unmarked objects after honoring explicit requests and frames.
    pub auto_globals: bool,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            page: ZeroPage::default(),
            zp_frames: true,
            auto_globals: false,
        }
    }
}

impl Placement {
    pub(in crate::targets) fn external() -> Self {
        Self {
            zp_frames: false,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct EmitOptions {
    /// Extract repeated leaves: twelve extra cycles and one stack level per call.
    /// The hardware stack page, including inactive bytes, must be ABI-owned.
    /// Emission reserves sixteen bytes beyond its bounded entry/call/push use
    /// for caller/interrupt use; callers must honor that combined stack budget.
    pub outline: bool,
    /// Keep private temporary bytes in spare physical registers when liveness
    /// and the 6502 instruction constraints prove a strict size improvement.
    pub register_allocation: bool,
    /// Coalesce aggregate snapshots only with a proven disjoint copy source.
    pub aggregate_copy: bool,
    /// Compare dense table dispatch with the fully optimized linear body.
    pub switch_tables: bool,
}

impl Default for EmitOptions {
    fn default() -> Self {
        Self {
            outline: false,
            register_allocation: true,
            aggregate_copy: true,
            switch_tables: true,
        }
    }
}

pub fn emit(program: &Program) -> Result<String, String> {
    emit_with_options(program, EmitOptions::default())
}

pub fn emit_with_options(program: &Program, options: EmitOptions) -> Result<String, String> {
    emit_with_profile(program, options, &crate::profile::Profile::default())
}

/// Profile information only guides optional extraction. It never changes the ABI.
pub fn emit_with_profile(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
) -> Result<String, String> {
    Ok(emit_layout(
        program,
        options,
        profile,
        Placement::external(),
        MosCpu::Nmos6502,
    )?
    .text)
}

/// Emit for the default flat window of $40..$ef. Platform adapters
/// using emit_with_profile keep the traditional 21-byte scratch ABI.
pub fn emit_flat_with_profile(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
) -> Result<String, String> {
    Ok(emit_flat_with_diagnostics(program, options, profile)?.assembly)
}

/// Report placement only for the chosen layout. Discarded optimization
/// trials and custom ABIs must never produce a flat-link warning.
pub fn emit_flat_with_diagnostics(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
) -> Result<FlatOutput, String> {
    emit_placed(program, options, profile, Placement::default())
}

/// Use the selected memory budget for every candidate, including retries
/// after inlining, frame packing and switch layout.
pub fn emit_placed(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
    placement: Placement,
) -> Result<FlatOutput, String> {
    let mut layout = emit_layout(program, options, profile, placement, MosCpu::Nmos6502)?;
    if options.register_allocation {
        if let Some(placed) = finish::place_pages(&layout.text, &layout.direct) {
            layout.text = placed;
        }
    }
    Ok(FlatOutput {
        assembly: layout.text,
        frame_spill: layout.frame_spill,
    })
}

pub(in crate::targets) fn emit_layout(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
    placement: Placement,
    cpu: MosCpu,
) -> Result<Layout, String> {
    let emit =
        |p: &Program, scratch| emit_in(p, options, profile, MemoryPlan { placement, scratch }, cpu);
    let original = emit(program, Scratch::ALL)?;
    if !placement.auto_globals {
        return Ok(original);
    }

    // Give an overflowing call overlay first claim on any unreferenced
    // compiler scratch. For layouts that already fit, keep the full ABI
    // and offer the spare bytes to automatic globals as before.
    let (candidate, scratch) = if let Some(spill) = original.frame_spill {
        if spill.required > placement.page.available(1) {
            return Ok(original);
        }
        let used = Scratch::referenced(&original.text);
        if used == Scratch::ALL {
            return Ok(original);
        }
        (None, used)
    } else {
        let Some(candidate) = auto_page::candidate(program, &original.text, original.spare_page)
        else {
            return Ok(original);
        };
        (Some(candidate), Scratch::ALL)
    };
    // Moving objects can change pointer proofs, call-frame lifetimes and
    // helper selection. Recompile, then verify the new layout's own needs.
    let Ok(trial) = emit(candidate.as_ref().unwrap_or(program), scratch) else {
        return Ok(original);
    };
    if let (Some((code, rom)), Some((old_code, old_rom))) = (trial.bytes, original.bytes) {
        if trial.frame_spill.is_none()
            && code < old_code
            && rom <= old_rom
            && (scratch == Scratch::ALL || scratch.covers(Scratch::referenced(&trial.text)))
        {
            return Ok(trial);
        }
    }
    Ok(original)
}

#[derive(Clone, Copy)]
struct MemoryPlan {
    placement: Placement,
    scratch: Scratch,
}

fn emit_in(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
    memory: MemoryPlan,
    cpu: MosCpu,
) -> Result<Layout, String> {
    let projected = (cpu == MosCpu::Nmos6502 && options.register_allocation && !options.outline)
        .then(|| fill::propagate(program, profile))
        .flatten();
    let program = projected.as_ref().unwrap_or(program);
    let mut proofs = ProofCache::default();
    if options.register_allocation {
        if let Some(candidate) = crate::c99::opt::deferred_fields(program, &mut proofs, profile) {
            if let Ok(trial) = emit_program(
                &candidate.program,
                options,
                profile,
                memory,
                cpu,
                &mut proofs,
            ) {
                // Speed builds can trade bytes for fewer reads. Size builds
                // and zero-page spills still require a smaller linked image.
                if !options.outline && trial.frame_spill.is_none() {
                    return Ok(trial);
                }
                let mut best = emit_program(program, options, profile, memory, cpu, &mut proofs)?;
                best.consider(trial);
                return Ok(best);
            }
        }
    }
    emit_program(program, options, profile, memory, cpu, &mut proofs)
}

fn emit_program(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
    memory: MemoryPlan,
    cpu: MosCpu,
    proofs: &mut ProofCache,
) -> Result<Layout, String> {
    // Forwarding and stride selection preserve all effective addresses.
    // A relative argument replaces a word with a byte, so the original
    // parameter window no longer applies to it. The word-only eligibility
    // check in bounded_accesses filters these out. Merging changes the graph
    // and needs fresh windows.
    let windows = if options.register_allocation {
        global_writes::ProgramBounds::analyze(program, proofs)
    } else {
        global_writes::ProgramBounds::default()
    };
    let select = |candidate: &Program,
                  advances: &stride::Advances,
                  program: &global_writes::ProgramBounds| {
        let bounds = global_writes::AccessBounds { program, advances };
        select_layout(candidate, options, profile, memory, cpu, &bounds)
    };
    let empty = stride::Advances::new();
    let mut best = select(program, &empty, &windows)?;
    if !options.register_allocation {
        return Ok(best);
    }
    // Capture before considering any alternative. Rewrites may renumber
    // values and instruction positions even if they do not change calls.
    let stores = std::mem::take(&mut best.stores);
    let (forwarded, mut stride_trial) = stride::alternatives(program, proofs, &stores);
    let mut costs = best.body_bytes.clone();
    if let Some(trial) = forwarded
        .as_ref()
        .and_then(|p| select(p, &empty, &windows).ok())
    {
        costs.clone_from(&trial.body_bytes);
        best.consider(trial);
    }
    let baseline = forwarded.as_ref().unwrap_or(program);
    let mut priced_walks = None;
    if let Some(walks) = &mut stride_trial {
        if let Ok(trial) = select(&walks.program, &walks.advances, &windows) {
            // Forwarding can remove a pointer slot that is cheaper than
            // multiplying, or remove many more snapshots than a walk saves.
            // Compare equivalent bodies before charging the final layout.
            let mixed = stride::retain_smaller(walks, baseline, &trial.body_bytes, &costs);
            priced_walks = Some(&*walks);
            best.consider(trial);
            if mixed {
                if let Ok(trial) = select(&walks.program, &walks.advances, &windows) {
                    best.consider(trial);
                }
            }
        }
    }
    // Settle the private argument representation before inlining. Price
    // all callers and callees together, then inline only one ABI. The
    // relative trial already includes independent scalar edits and walks.
    let selected = priced_walks
        .map(|walks| (&walks.program, &walks.advances))
        .or_else(|| forwarded.as_ref().map(|p| (p, &empty)));
    let relative = stride::relative_arguments(program, proofs, &windows, selected).filter(|r| {
        select(&r.program, &r.advances, &windows).is_ok_and(|trial| best.consider(trial))
    });
    let baseline = if let Some(r) = &relative {
        priced_walks = None;
        &r.program
    } else {
        baseline
    };
    // Inlining changes the call graph and can lengthen register lifetimes.
    // Rebuild all access proofs and price the resulting frame overlay.
    let (single, repeated) = inline::candidates(baseline, profile);
    if let Some(mut inlined) = single {
        let bounds = global_writes::ProgramBounds::analyze(&inlined, proofs);
        if let Ok(trial) = select(&inlined, &empty, &bounds) {
            best.consider(trial);
        }
        // Replacing an untouched body with its equivalent walk preserves
        // this call graph and the parameter bounds. Reprice the full layout
        // once, irrespective of the number of independent walks.
        if let Some(advances) = priced_walks.and_then(|w| w.apply_unchanged(baseline, &mut inlined))
        {
            if let Ok(trial) = select(&inlined, &advances, &bounds) {
                best.consider(trial);
            }
        }
    }
    // Repeated leaves get one layout, regardless of how many sites were
    // expanded. Do not rerun forwarding, pointer or other inlining trials.
    if let Some(expanded) = repeated {
        let bounds = global_writes::ProgramBounds::analyze(&expanded, proofs);
        if let Ok(trial) = select(&expanded, &empty, &bounds) {
            best.consider(trial);
        }
    }
    if cpu == MosCpu::Nmos6502 && options.outline {
        if let Some(shared) = crate::c99::merge::candidate(program, profile) {
            if let Ok(trial) = select(
                &shared,
                &empty,
                &global_writes::ProgramBounds::analyze(&shared, proofs),
            ) {
                best.consider(trial);
            }
        }
    }
    Ok(best)
}

impl Layout {
    fn consider(&mut self, trial: Self) -> bool {
        // A longer lifetime or changed call graph can spill the entire
        // overlay. Charge the final placement, including aligned tables.
        if (trial.frame_spill.is_none() || self.frame_spill.is_some())
            && matches!((trial.bytes, self.bytes),
                (Some(new), Some(old)) if inline::prefer(new,trial.hot_calls,old,self.hot_calls))
        {
            *self = trial;
            return true;
        }
        false
    }
}

fn select_layout(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
    memory: MemoryPlan,
    cpu: MosCpu,
    windows: &global_writes::AccessBounds<'_>,
) -> Result<Layout, String> {
    let mut contracts_checked = false;
    for function in &program.functions {
        for inst in &function.instructions {
            match inst {
                Inst::FarLoad { .. } | Inst::FarStore { .. } if cpu != MosCpu::W65C816 => {
                    return Err(format!("{}: far memory requires --target 65816 or CC8B_FAR_MAPPED with eb_far_bank", function.name));
                }
                Inst::Contract { site, .. } => return Err(format!(
                    "{}: unresolved contract site {site}; run contract analysis before native emission",
                    function.name
                )),
                Inst::Rotate { dst, src, left } => {
                    let source = function.values.get(*src);
                    let valid = source.is_some_and(|ty| {
                        !ty.signed && matches!(ty.size, 1 | 2 | 4)
                            && *left > 0 && u16::from(*left) < ty.size * 8
                            && function.values.get(*dst) == Some(ty)
                    });
                    if !valid {
                        return Err(format!("{}: invalid unsigned rotate types/count", function.name));
                    }
                }
                Inst::Guard { site, .. } | Inst::Trap { site } => {
                    if *site > u32::from(u16::MAX) {
                        return Err(format!("{}: contract site {site} exceeds the 16-bit failure ABI", function.name));
                    }
                    contracts_checked = true;
                }
                _ => {}
            }
        }
    }
    let graph = call_graph(program)?;
    let (conservative_frames, mut proven_accesses) =
        frames_with_bounds(program, &graph, windows.program)?;
    global_writes::plans(program, &conservative_frames, windows, &mut proven_accesses);
    let mut frames = refine_frames(program, &graph, conservative_frames, &proven_accesses)?;
    if options.aggregate_copy {
        for (function, frame) in program.functions.iter().zip(&mut frames) {
            if function.values.iter().any(|v| v.size > 4) {
                frame.copies =
                    aggregate_copy::plans(program, function, frame, &use_counts(function));
            }
        }
    }
    let mut out = String::from(match cpu {
        MosCpu::Nmos6502 => "; Native C99 6502, static nonrecursive ABI, binary-mode entry.\n.setcpu \"6502\"\n",
        MosCpu::W65C816 => "; Native W65C816. E=0, M=X=1, direct page and banks zero, binary mode.\n.setcpu \"65816\"\n.a8\n.i8\n",
    });
    let MemoryPlan { placement, scratch } = memory;
    scratch.emit(&mut out);
    let mut globals = BTreeMap::new();
    let flat = placement.zp_frames;
    let (zp_used, object_alignment) = emit_objects(
        &mut out,
        program,
        placement.page,
        scratch.bytes(),
        (flat || placement.auto_globals).then_some(&mut globals),
    )?;
    // Use the actual placement, including alignment, skipped objects and
    // the page budget. A hot declaration alone cannot justify (zp),Y.
    if options.register_allocation && !globals.is_empty() {
        for frame in &mut frames {
            for (id, value) in frame.known.iter().enumerate() {
                if let Some(Known::Storage(name)) = value {
                    if globals.get(name).is_some_and(|&len| len >= 2) {
                        frame.indirect_globals.insert(id);
                    }
                }
            }
        }
    }
    let mut direct: BTreeSet<_> = globals.into_keys().collect();
    let alignment = frames
        .iter()
        .map(|f| f.alignment)
        .max()
        .unwrap_or(frame_slots::CELL);
    let capacity = placement.page.available(alignment.max(object_alignment));
    let frame_start = align(zp_used, alignment);
    let available = capacity.saturating_sub(frame_start);
    let mut compact_size = None;
    if cpu == MosCpu::W65C816 || options.register_allocation {
        let bounds = global_writes::bounded_accesses(program, &frames, windows);
        for (frame, bounded) in frames.iter_mut().zip(bounds) {
            frame.cpu = cpu;
            frame.speed =
                cpu == MosCpu::Nmos6502 && options.register_allocation && !options.outline;
            frame.bounded_accesses = bounded;
        }
        if options.register_allocation {
            windows.program.mark_frames(program, &graph, &mut frames);
            // Uniform slots help outlining, but their padding is reclaimable.
            // Price the compact overlay on a copy. The candidate reruns
            // argument binding with the actual capacity after placement.
            if placement.auto_globals && flat && options.outline {
                let mut compact = frames.clone();
                abi::place_arguments(program, &mut compact, &graph, frame_slots::Packing::Compact)?;
                compact_size = Some(frame_slots::extent(&compact));
            }
            let packing = if options.outline {
                frame_slots::Packing::PreferSharing {
                    budget: flat.then_some(available),
                }
            } else {
                frame_slots::Packing::Compact
            };
            abi::place_arguments(program, &mut frames, &graph, packing)?;
        }
    }
    let size = frame_slots::extent(&frames);
    // Extra byte-aligned objects go before the overlay. Round its
    // last legal start down, including any usable alignment gap.
    let spare_page = if flat {
        let reserve = compact_size.map_or(size, |compact| compact.min(size));
        let last = capacity.saturating_sub(reserve);
        (last - last % alignment).saturating_sub(zp_used)
    } else {
        placement
            .page
            .available(object_alignment)
            .saturating_sub(zp_used)
    };
    // Keep aliases, array addresses and public arguments contiguous.
    // Even an empty frame can require padding past the declared end.
    // External adapters may have only the mandatory scratch bytes.
    out.push_str(".segment \"BSS\"\n");
    if flat && frame_start <= capacity && size <= available {
        direct.insert("__eb_frames".to_owned());
        direct.extend(symbols::frame_aliases(program, &frames).into_keys());
        // The flat target can dereference a pointer right in its frame.
        // Make this layout explicit even if its source is reassembled
        // without the flat link driver's normal preamble.
        if options.register_allocation {
            for (f, frame) in program.functions.iter().zip(&mut frames) {
                frame.indirect_bytes =
                    register_flow::eligible_bytes(&peephole::private_bytes(f, frame), f, frame);
            }
            out.push_str(".ifndef CC8B_ZP_FRAMES\nCC8B_ZP_FRAMES = 1\n.endif\n");
        }
        out.push_str(".ifdef CC8B_ZP_FRAMES\n.segment \"ZEROPAGE\"\n.endif\n");
    }
    writeln!(out, ".align {alignment}\n__eb_frames: .res {size}").unwrap();
    if contracts_checked {
        out.push_str(".segment \"BSS\"\n.export __eb_contract_site\n__eb_contract_site: .res 2\n");
    }
    for (f, frame) in program.functions.iter().zip(&frames) {
        writeln!(
            out,
            "; {}: {} frame bytes at activation offset {}",
            f.name, frame.size, frame.base
        )
        .unwrap();
        writeln!(out, ".export .ident(\"{0}\") := __eb_fn_{0}", f.name).unwrap();
        for (id, offset) in frame.locals.iter().enumerate() {
            writeln!(
                out,
                "{} = __eb_frames + {}",
                local_symbol(f, id),
                frame.base + offset
            )
            .unwrap();
        }
        for (id, offset) in frame.values.iter().enumerate() {
            if let Some(offset) = offset {
                writeln!(
                    out,
                    "{}__value{id} = __eb_frames + {}",
                    f.name,
                    frame.base + offset
                )
                .unwrap();
            }
        }
        for (index, &local) in f.params.iter().enumerate() {
            let offset = frame.locals.get(local).ok_or("invalid parameter local")?;
            writeln!(
                out,
                ".export {0}__arg{1}\n{0}__arg{1} = __eb_frames + {2}",
                f.name,
                index,
                frame.base + offset
            )
            .unwrap();
        }
        writeln!(
            out,
            ".export {0}__result\n{0}__result = __eb_frames + {1}",
            f.name,
            frame.base + frame.result
        )
        .unwrap();
    }
    out.push_str(".segment \"CODE\"\n");
    let calls = call_preservation::call_effects(program, &graph);
    let mut bodies = Vec::with_capacity(frames.len());
    let mut tables = Vec::new();
    let mut transfer_proofs = ProofCache::default();
    // Refinement and frame packing leave the IR and object identities
    // intact. Reuse the conservative store proofs for instruction selection.
    for ((f, frame), writes) in program.functions.iter().zip(&frames).zip(&proven_accesses) {
        let transfers = if options.aggregate_copy {
            crate::c99::byte_loop::plans(program, f, |at| {
                transfer_proofs
                    .bounded_loads(program)
                    .get(&f.name)
                    .is_some_and(|set| set.contains(&at))
            })
        } else {
            BTreeMap::new()
        };
        let (linear, table) = selection::choose(
            program,
            f,
            frame,
            &writes.stores,
            &calls,
            options,
            &transfers,
        )?;
        if let Some(table) = table {
            tables.push((bodies.len(), table));
        }
        bodies.push(linear);
    }
    let image = Image {
        program,
        options,
        profile,
        flat,
        cpu,
        frames: &frames,
        graph: &graph,
        out: &out,
        direct: &direct,
        spare_page,
        frame_spill: (flat && size > available).then_some(FrameSpill {
            required: size,
            available,
        }),
    };
    // Switching alters machine-level edges, never the source graph, proof
    // positions, ABI or frame assignment. Keep just two complete layouts
    // regardless of how many functions contain switches.
    let mut layout = if tables.is_empty() {
        image.link(bodies, calls)
    } else {
        let linear = image.link(bodies.clone(), calls.clone());
        // Call preservation can shorten one linear dispatch enough to
        // reverse a local win. Use the settled body costs before grouping
        // the remaining tables in our one alternative image.
        let mut changed = false;
        for (i, table) in tables {
            if matches!((table.bytes(), linear.body_bytes[i]),
                (Some(new), Some(old)) if new < old)
            {
                bodies[i] = table;
                changed = true;
            }
        }
        if changed {
            let selected = image.link(bodies, calls);
            // Compare complete placed images including aligned RODATA.
            if matches!((selected.bytes, linear.bytes),
                (Some((code, rom)), Some((old_code, old_rom))) if code <= old_code && rom <= old_rom)
            {
                selected
            } else {
                linear
            }
        } else {
            linear
        }
    };
    // Only the selected image needs the direct page symbols for final placement.
    layout.direct = direct;
    layout.stores = proven_accesses.into_iter().map(|p| p.stores).collect();
    Ok(layout)
}

struct Image<'a> {
    program: &'a Program,
    options: EmitOptions,
    profile: &'a crate::profile::Profile,
    flat: bool,
    cpu: MosCpu,
    frames: &'a [Frame],
    graph: &'a CallGraph,
    out: &'a str,
    direct: &'a BTreeSet<String>,
    spare_page: usize,
    frame_spill: Option<FrameSpill>,
}

impl Image<'_> {
    fn link(&self, mut bodies: Vec<selection::Candidate>, calls: CallEffects) -> Layout {
        let Self {
            program,
            options,
            profile,
            flat,
            cpu,
            frames,
            graph,
            out,
            direct,
            spare_page,
            frame_spill,
        } = *self;
        let mut helpers = BTreeSet::new();
        // The page-checked copy loop costs 22 additional bytes per image.
        // In size builds, pay for it only for a profiled hot caller.
        let mut index_copies = !options.outline;
        let mut indirect_edges = BTreeMap::new();
        for (f, body) in program.functions.iter().zip(&mut bodies) {
            index_copies |= body.helpers.contains("copy_small") && profile.protects(&f.name);
            helpers.append(&mut body.helpers);
            indirect_edges.extend(body.switches.edges.clone());
        }
        let finish = |bodies: &[selection::Candidate]| {
            let mut assembly = out.to_owned();
            // Only the flat ABI reserves the entire hardware stack page.
            // Custom adapters may observe even an inactive return address.
            let speed = flat
                && cpu == MosCpu::Nmos6502
                && options.register_allocation
                && !options.outline
                && !program.roots.is_empty();
            if speed {
                single_call::append(&mut assembly, bodies, program, graph, profile);
            } else {
                for body in bodies {
                    body.append_to(&mut assembly);
                }
            }
            helpers::emit(
                &mut assembly,
                &helpers,
                cpu,
                index_copies,
                options.register_allocation && !options.outline,
            );
            if options.outline {
                let mut code =
                    outline::optimize(assembly, program, frames, &indirect_edges, profile);
                // Prove the stack bound before indirect calls obscure the CFG.
                // Each subsequent pass accounts for the extra return addresses.
                if let Some(mut stack) = outline::stack_required(&code, program, &indirect_edges, 0)
                {
                    let mut changed = false;
                    if code.contains("jmp (__eb_dst)") {
                        if let Some((text, required)) = crate::dispatch::optimize(
                            &code,
                            crate::dispatch::Cpu::Mos,
                            profile,
                            stack,
                        ) {
                            code = text;
                            stack = required;
                            changed = true;
                        }
                    }
                    if let Some((text, required)) = suffix::share(&code, profile, stack) {
                        code = text;
                        stack = required;
                        changed = true;
                    }
                    if changed {
                        writeln!(code, "; Stack bound including switch calls, shared suffixes and IRQ reserve: {stack}/256.").unwrap();
                    }
                }
                finish::optimize(&code, direct).unwrap_or(code)
            } else if options.register_allocation {
                // Inlining and register allocation shorten branches even in
                // speed builds. Leave size-only placement and BRA substitutes
                // to the outliner.
                let assembly = if speed {
                    outline::tail_calls(assembly, program).0
                } else {
                    assembly
                };
                finish::simplify_jumps(&assembly, direct).unwrap_or(assembly)
            } else {
                assembly
            }
        };
        // Outlining can lose a repeated sequence after a locally profitable
        // allocation. Keep the original complete image if that reverses the win.
        let text = finish(&bodies);
        let mut layout = Layout {
            bytes: selection::placed_bytes(&text, direct),
            hot_calls: inline::hot_calls(program, profile),
            text,
            body_bytes: bodies.iter().map(selection::Candidate::bytes).collect(),
            stores: Vec::new(),
            direct: BTreeSet::new(),
            spare_page,
            frame_spill,
            calls,
        };
        if options.register_allocation {
            if let Some(summaries) = call_preservation::optimize(
                program,
                frames,
                &graph.order,
                &layout.calls,
                &mut bodies,
                direct,
            ) {
                let improved = finish(&bodies);
                let bytes = selection::placed_bytes(&improved, direct);
                if matches!((bytes, layout.bytes),
                (Some((code, rom)), Some((old_code, old_rom))) if code < old_code && rom <= old_rom)
                {
                    layout.bytes = bytes;
                    layout.text = improved;
                    layout.body_bytes = bodies.iter().map(selection::Candidate::bytes).collect();
                    layout.calls.summaries = summaries;
                }
            }
        }
        layout
    }
}
// Keep the bank-safety proof and the emitted segment order in agreement.
fn object_segment(object: &Object) -> &'static str {
    if object.read_only {
        "RODATA"
    } else if object.relocations.is_empty() && object.data.iter().all(|&b| b == 0) {
        "BSS"
    } else {
        "DATA"
    }
}

// Only explicitly marked mutable zero objects compete for zero page. A
// custom linker with less scratch can omit CC8B_ZP_GLOBALS. Its normal BSS
// clear then covers these objects as well. No data image is emitted either way.
fn emit_objects(
    out: &mut String,
    program: &Program,
    page: ZeroPage,
    scratch: usize,
    mut direct: Option<&mut BTreeMap<String, usize>>,
) -> Result<(usize, usize), String> {
    let mut zp_used = scratch;
    let mut zp_alignment = 1;
    for object in &program.objects {
        object.validate_placement()?;
        let segment = object_segment(object);
        writeln!(out, ".segment \"{segment}\"").unwrap();
        if object.placement == ObjectPlacement::ZeroPage {
            let alignment = usize::from(object.alignment).max(1);
            let next = align(zp_used, alignment) + object.data.len();
            let required = alignment.max(zp_alignment);
            if next <= page.available(required) {
                zp_alignment = required;
                if zp_used == scratch {
                    // The flat emitter may address a placed pointer directly.
                    // Its assembly must also work without the link preamble.
                    if direct.is_some() {
                        out.push_str(".ifndef CC8B_ZP_GLOBALS\nCC8B_ZP_GLOBALS = 1\n.endif\n");
                    }
                    out.push_str(".ifdef CC8B_ZP_GLOBALS\n.segment \"ZEROPAGE\"\n.exportzp __cc8b_zp_bss_start\n__cc8b_zp_bss_start:\n.endif\n");
                } else {
                    out.push_str(".ifdef CC8B_ZP_GLOBALS\n.segment \"ZEROPAGE\"\n.endif\n");
                }
                if let Some(direct) = &mut direct {
                    direct.insert(format!("__eb_obj_{}", object.name), object.data.len());
                }
                zp_used = next;
            }
        }
        writeln!(out, ".export .ident(\"{0}\") := __eb_obj_{0}", object.name).unwrap();
        if object.alignment > 1 {
            writeln!(out, ".align {}", object.alignment).unwrap();
        }
        writeln!(out, "__eb_obj_{}:", object.name).unwrap();
        if segment == "BSS" {
            writeln!(out, "    .res {}", object.data.len()).unwrap();
            continue;
        }
        let relocations: BTreeMap<_, _> = object
            .relocations
            .iter()
            .map(|r| (usize::from(r.offset), r))
            .collect();
        let mut offset = 0;
        while offset < object.data.len() {
            if let Some(r) = relocations.get(&offset) {
                if offset + 2 > object.data.len() {
                    return Err("relocation past object".into());
                }
                writeln!(
                    out,
                    "    .word {}",
                    expression(&global_symbol(program, &r.symbol), i32::from(r.addend))
                )
                .unwrap();
                offset += 2;
            } else {
                let start = offset;
                while offset < object.data.len()
                    && offset - start < 16
                    && !relocations.contains_key(&offset)
                {
                    offset += 1;
                }
                out.push_str("    .byte ");
                for (i, byte) in object.data[start..offset].iter().enumerate() {
                    if i != 0 {
                        out.push(',');
                    }
                    write!(out, "${byte:02x}").unwrap();
                }
                out.push('\n');
            }
        }
    }
    if zp_used > scratch {
        out.push_str(".segment \"BSS\"\n.ifdef CC8B_ZP_GLOBALS\n.segment \"ZEROPAGE\"\n.exportzp __cc8b_zp_bss_end\n__cc8b_zp_bss_end:\n.endif\n");
    }
    Ok((zp_used, zp_alignment))
}
const SPEED_EXPANSION_BYTES: u8 = 48;

struct Emitter<'a> {
    program: &'a Program,
    calls: &'a CallEffects,
    function: &'a Function,
    frame: &'a Frame,
    text: String,
    serial: usize,
    helpers: &'a mut BTreeSet<String>,
    // Facts describe physical source bytes, not ValueIds: colored slots and
    // mutable IR definitions can give different values the same storage.
    pointers: [Option<[PointerByte; 2]>; 2],
    global_writes: &'a [bool],
    global_write: bool,
    // One shared allowance for expanding inline operations in a speed build.
    // Each choice consumes a conservative byte estimate once, in order.
    expansion_budget: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PointerByte {
    Frame(usize),
    Immediate(String),
}

impl Emitter<'_> {
    fn spend_expansion(&mut self, bytes: u8) -> bool {
        let Some(left) = self.expansion_budget.checked_sub(bytes) else {
            return false;
        };
        self.expansion_budget = left;
        true
    }

    fn register_result(&self) -> Option<u16> {
        self.calls.signatures[&self.function.name].result
    }

    fn line(&mut self, opcode: &str, operand: impl AsRef<str>) {
        let operand = operand.as_ref();
        self.pointer_effect(opcode, operand);
        let global_store = self.global_write
            && opcode == "sta"
            && (operand.ends_with(",y") || operand.ends_with(",x"));
        if operand.is_empty() {
            writeln!(self.text, "    {opcode}").unwrap();
        } else {
            writeln!(
                self.text,
                "    {opcode} {operand}{}",
                if global_store {
                    " ; cc8b:global-store"
                } else {
                    ""
                }
            )
            .unwrap();
        }
    }
    fn label(&mut self, label: &str) {
        self.pointers = [None, None];
        writeln!(self.text, "{label}:").unwrap();
    }

    // Normalize all local aliases to an activation-arena byte. In particular,
    // writes through __localN, __valueN, __argN and __eb_frames must invalidate
    // the same fact. Unknown expressions deliberately fail closed.
    fn frame_byte(&self, operand: &str) -> Option<usize> {
        let split = operand.find(['+', '-']).unwrap_or(operand.len());
        let (name, mut suffix) = operand.split_at(split);
        let mut address = if name == "__eb_frames" {
            0
        } else {
            let name = name.strip_prefix(&format!("{}__", self.function.name))?;
            let offset = if let Some(id) = name.strip_prefix("local") {
                *self.frame.locals.get(id.parse::<usize>().ok()?)?
            } else if let Some(id) = name.strip_prefix("value") {
                self.frame
                    .values
                    .get(id.parse::<usize>().ok()?)?
                    .as_ref()
                    .copied()?
            } else if let Some(id) = name.strip_prefix("arg") {
                let local = *self.function.params.get(id.parse::<usize>().ok()?)?;
                *self.frame.locals.get(local)?
            } else if name == "result" {
                self.frame.result
            } else {
                return None;
            };
            self.frame.base.checked_add(offset)?
        };
        while !suffix.is_empty() {
            let sign = suffix.as_bytes()[0];
            suffix = &suffix[1..];
            let end = suffix.find(['+', '-']).unwrap_or(suffix.len());
            let amount = suffix[..end].parse::<usize>().ok()?;
            address = match sign {
                b'+' => address.checked_add(amount)?,
                b'-' => address.checked_sub(amount)?,
                _ => return None,
            };
            suffix = &suffix[end..];
        }
        Some(address)
    }

    fn pointer_byte(&self, operand: String) -> Option<PointerByte> {
        if operand.starts_with('#') {
            Some(PointerByte::Immediate(operand))
        } else {
            self.frame_byte(&operand).map(PointerByte::Frame)
        }
    }

    fn pointer_effect(&mut self, opcode: &str, operand: &str) {
        match opcode {
            "sta" | "stx" | "sty" | "inc" | "dec" | "asl" | "lsr" | "rol" | "ror" => {
                if matches!(opcode, "asl" | "lsr" | "rol" | "ror")
                    && (operand == "a" || operand.is_empty())
                {
                    return;
                }
                if let Some(address) = self.frame_byte(operand) {
                    for pointer in &mut self.pointers {
                        if pointer
                            .as_ref()
                            .is_some_and(|bytes| bytes.contains(&PointerByte::Frame(address)))
                        {
                            *pointer = None;
                        }
                    }
                } else if let Some((scratch, byte)) = scratch_byte(operand) {
                    if byte < 2 {
                        if scratch == "__eb_src" {
                            self.pointers[0] = None;
                        }
                        if scratch == "__eb_dst" {
                            self.pointers[1] = None;
                        }
                    }
                } else if !self.global_write {
                    // An indirect, indexed, or otherwise unknown write may
                    // change a pointer's backing bytes or scratch itself.
                    self.pointers = [None, None];
                }
            }
            "lda" | "ldx" | "ldy" | "adc" | "sbc" | "and" | "ora" | "eor" | "cmp" | "cpx"
            | "cpy" | "bit" | "tax" | "tay" | "txa" | "tya" | "inx" | "iny" | "dex" | "dey"
            | "clc" | "sec" | "cld" | "sed" | "clv" | "cli" | "sei" | "pha" | "pla" | "php"
            | "plp" | "nop" => {}
            // Calls, all control-flow edges, and unknown instructions end the
            // straight-line proof. In particular, no first-iteration fact can
            // leak into a loop or across the static call ABI's frame overlay.
            _ => self.pointers = [None, None],
        }
    }

    /// Keep the ordinary scratch snapshot for a deferred address or an
    /// exposed pointer. For a multi-byte load, the result can be colored
    /// over the pointer, destroying it before the next indexed read.
    fn indirect_pointer(
        &mut self,
        value: ValueId,
        preferred: &'static str,
        result: Option<ValueId>,
    ) -> String {
        if !self.frame.indirect_bytes.is_empty()
            && matches!(self.frame.known[value], None | Some(Known::Storage(_)))
            && self.ty(value).size == 2
        {
            if let Some(low) = self.frame_byte(&self.byte(value, 0)) {
                let clobbered = result.is_some_and(|dst| {
                    let width = usize::from(self.ty(dst).size);
                    let start = self.slot_offset(dst);
                    width > 1 && start < low + 2 && low < start + width - 1
                });
                if !clobbered
                    && self.frame.indirect_bytes.contains(&low)
                    && self.frame.indirect_bytes.contains(&(low + 1))
                {
                    return format!("__eb_frames+{low}");
                }
            }
        }
        self.memory_pointer(value, preferred).to_owned()
    }

    fn memory_pointer(&mut self, value: ValueId, preferred: &'static str) -> &'static str {
        // A deferred offset requires CLC/ADC. Its carry effect cannot simply
        // disappear, so initially cache only plain two-byte pointer copies.
        let bytes = if matches!(
            self.frame.known[value],
            Some(Known::Offset(..) | Known::Relocated(..))
        ) {
            None
        } else {
            self.pointer_byte(self.byte(value, 0))
                .zip(self.pointer_byte(self.byte(value, 1)))
                .map(|(low, high)| [low, high])
        };
        if let Some(bytes) = &bytes {
            for (index, pointer) in self.pointers.iter().enumerate() {
                if pointer.as_ref() == Some(bytes) {
                    return if index == 0 { "__eb_src" } else { "__eb_dst" };
                }
            }
        }
        self.pointer(value, preferred);
        self.pointers[usize::from(preferred == "__eb_dst")] = bytes;
        preferred
    }
    fn fresh(&mut self) -> String {
        self.serial += 1;
        format!("{}__internal{}", self.function.name, self.serial)
    }
    fn block(&self, label: Label) -> String {
        format!("{}__block{label}", self.function.name)
    }
    fn ty(&self, v: ValueId) -> ValueType {
        self.function.values[v]
    }
    fn slot_offset(&self, v: ValueId) -> usize {
        self.frame
            .outgoing
            .get(&v)
            .copied()
            .unwrap_or_else(|| self.frame.base + self.frame.values[v].expect("materialized value"))
    }
    fn slot(&self, v: ValueId, byte: usize) -> String {
        format!("__eb_frames+{}", self.slot_offset(v) + byte)
    }
    fn byte(&self, v: ValueId, byte: usize) -> String {
        match &self.frame.known[v] {
            Some(Known::Constant(n)) => format!(
                "#{}{:02x}",
                '$',
                if byte < 4 { (n >> (byte * 8)) & 255 } else { 0 }
            ),
            Some(Known::Address(name, offset)) => match byte {
                0 => format!("#<{}", expression(name, *offset)),
                1 => format!("#>{}", expression(name, *offset)),
                _ => "#0".into(),
            },
            Some(Known::Storage(name)) => format!("{name}+{byte}"),
            Some(Known::WidenedByte(source)) => {
                if byte == 0 {
                    self.byte(*source, 0)
                } else {
                    "#0".into()
                }
            }
            Some(
                Known::Offset(..)
                | Known::CancelledDifference(..)
                | Known::Indexed(..)
                | Known::IndirectIndex { .. }
                | Known::Relocated(..),
            ) => {
                unreachable!("deferred address used as scalar")
            }
            None => self.slot(v, byte),
        }
    }
    fn direct_address(&self, v: ValueId) -> Option<String> {
        match &self.frame.known[v] {
            // Parentheses in an instruction operand select indirect addressing
            // in ca65. Keep grouping only in immediate/relocation expressions.
            Some(Known::Address(s, o)) => Some(if *o == 0 {
                s.clone()
            } else {
                format!("{s}{o:+}")
            }),
            Some(Known::Constant(n)) => Some(format!("{}{:04x}", '$', n & 65535)),
            None
            | Some(
                Known::Storage(_)
                | Known::Offset(_, _)
                | Known::CancelledDifference(..)
                | Known::Indexed(..)
                | Known::IndirectIndex { .. }
                | Known::Relocated(..)
                | Known::WidenedByte(_),
            ) => None,
        }
    }
    fn pointer(&mut self, v: ValueId, scratch: &str) {
        if let Some(Known::Indexed(name, displacement, index)) = &self.frame.known[v] {
            // Compute the start once, including the carry. Advancing a byte
            // index itself would wrap when a record crosses offset 255.
            let base = expression(name, *displacement);
            let low = self.byte(*index, 0);
            self.line("lda", low);
            self.line("clc", "");
            self.line("adc", format!("#<{base}"));
            self.line("sta", scratch);
            self.line("lda", format!("#>{base}"));
            self.line("adc", "#0");
            self.line("sta", format!("{scratch}+1"));
            return;
        }
        if let Some(Known::Relocated(name, displacement, index)) = &self.frame.known[v] {
            // Let the linker absorb the constant bias, including a borrow
            // from the low byte. Preserve the carry through both additions.
            let base = expression(name, *displacement);
            self.line("clc", "");
            for (byte, select) in ["<", ">"].iter().enumerate() {
                self.line("lda", self.byte(*index, byte));
                self.line("adc", format!("#{select}{base}"));
                self.line("sta", format!("{scratch}+{byte}"));
            }
            return;
        }
        if let Some(Known::Offset(base, offset)) = self.frame.known[v] {
            self.line("clc", "");
            for byte in 0..2 {
                self.line("lda", self.byte(base, byte));
                self.line("adc", format!("#{}", (offset >> (byte * 8)) & 255));
                self.line("sta", format!("{scratch}+{byte}"));
            }
            return;
        }
        for b in 0..2 {
            self.line("lda", self.byte(v, b));
            self.line("sta", format!("{scratch}+{b}"));
        }
    }
    fn fixed_pointer(&mut self, address: &str, scratch: &str) {
        self.line("lda", format!("#<({address})"));
        self.line("sta", scratch);
        self.line("lda", format!("#>({address})"));
        self.line("sta", format!("{scratch}+1"));
    }
    fn helper(&mut self, name: &str) {
        self.helpers.insert(name.into());
        self.line("jsr", format!("__eb_{name}"));
    }
    fn count(&mut self, n: u16) {
        self.line("lda", format!("#{}", n & 255));
        self.line("sta", "__eb_len");
        self.line("lda", format!("#{}", n >> 8));
        self.line("sta", "__eb_len+1");
    }
    fn copy_count(&mut self, size: u16) {
        if (9..=255).contains(&size) {
            self.line("ldx", format!("#{size}"));
            self.helper("copy_small");
        } else {
            self.count(size);
            self.helper("copy");
        }
    }
    // Absolute device addresses are near pointers too. At $ffff, byte
    // two is $0000. Leaving "$ffff+1" to ca65 can select a long access.
    fn direct_byte(address: &str, b: usize) -> String {
        if let Some(base) = address
            .strip_prefix('$')
            .and_then(|s| u16::from_str_radix(s, 16).ok())
        {
            if base.checked_add(b as u16).is_none() {
                return format!("${:04x}", base.wrapping_add(b as u16));
            }
        }
        format!("{address}+{b}")
    }

    // Advance a scratch pointer modulo 65536. Native (dp),Y addressing
    // would otherwise carry into the next data bank on a boundary.
    fn advance_near(&mut self, pointer: &str) {
        let next = self.fresh();
        self.line("inc", pointer);
        self.line("bne", &next);
        self.line("inc", format!("{pointer}+1"));
        self.label(&next);
    }

    fn native_unbounded(&self, address: ValueId, size: u16) -> bool {
        self.frame.cpu == MosCpu::W65C816
            && size > 1
            && !matches!(self.frame.known[address], Some(Known::IndirectIndex { .. }))
            && !self.frame.bounded_accesses.contains(&address)
    }

    fn value_to_memory(&mut self, v: ValueId, address: &str, size: u16) {
        if size <= 8 {
            for b in 0..usize::from(size) {
                self.line("lda", self.byte(v, b));
                self.line("sta", Self::direct_byte(address, b));
            }
        } else {
            self.fixed_pointer(address, "__eb_dst");
            if let Some(Known::Constant(0)) = self.frame.known[v] {
                self.count(size);
                self.helper("zero");
            } else {
                self.fixed_pointer(&self.slot(v, 0), "__eb_src");
                self.copy_count(size);
            }
        }
    }
    fn copy_value(&mut self, dst: ValueId, src: ValueId) {
        let address = self.slot(dst, 0);
        if self.frame.known[src].is_none() && address == self.slot(src, 0) {
            return;
        }
        self.value_to_memory(src, &address, self.ty(dst).size);
    }
    fn boolean_result(&mut self, dst: ValueId) {
        self.line("sta", self.slot(dst, 0));
        if self.ty(dst).size > 1 {
            self.line("lda", "#0");
            for b in 1..usize::from(self.ty(dst).size) {
                self.line("sta", self.slot(dst, b));
            }
        }
    }
    fn cast(&mut self, dst: ValueId, src: ValueId, boolean: bool) {
        if boolean {
            self.normalize(dst, src, false);
            return;
        }
        let from = usize::from(self.ty(src).size);
        let to = usize::from(self.ty(dst).size);
        if to > from && self.ty(src).signed {
            let positive = self.fresh();
            let done = self.fresh();
            self.line("lda", self.byte(src, from - 1));
            self.line("bpl", &positive);
            self.line("lda", "#$ff");
            self.line("jmp", &done);
            self.label(&positive);
            self.line("lda", "#0");
            self.label(&done);
            self.line("sta", "__eb_tmp");
        }
        for b in 0..from.min(to) {
            self.line("lda", self.byte(src, b));
            self.line("sta", self.slot(dst, b));
        }
        if to > from {
            self.line(
                "lda",
                if self.ty(src).signed {
                    "__eb_tmp"
                } else {
                    "#0"
                },
            );
            for b in from..to {
                self.line("sta", self.slot(dst, b));
            }
        }
    }
    fn far_operand(&mut self, bank: ValueId, offset: ValueId) -> String {
        let address = [
            self.byte(offset, 0),
            self.byte(offset, 1),
            self.byte(bank, 0),
        ];
        far::operand(address, |op, arg| self.line(op, arg))
    }

    /// An indexed local can alias other frame bytes. Only an allocated
    /// global with a proven in-object index is disjoint from the frame.
    fn indexed_global(&self, base: &str) -> bool {
        base.split_once('+')
            .and_then(|(name, _)| name.strip_prefix("__eb_obj_"))
            .is_some_and(|name| self.program.objects.iter().any(|o| o.name == name))
    }

    fn load(&mut self, dst: ValueId, address: ValueId) {
        let size = self.ty(dst).size;
        if let Some((base, index)) = self.absolute_index(address) {
            let marker = if self.indexed_global(&base) {
                " ; cc8b:global-load"
            } else {
                ""
            };
            self.line("ldy", self.byte(index, 0));
            for byte in 0..usize::from(size) {
                self.line("lda", format!("{base}+{byte},y{marker}"));
                self.line("sta", self.slot(dst, byte));
            }
            return;
        }
        if size > 8 {
            self.pointer(address, "__eb_src");
            self.fixed_pointer(&self.slot(dst, 0), "__eb_dst");
            self.copy_count(size);
        } else if let Some(base) = self.direct_address(address) {
            for b in 0..usize::from(size) {
                self.line("lda", Self::direct_byte(&base, b));
                self.line("sta", self.slot(dst, b));
            }
        } else if self.native_unbounded(address, size) {
            self.pointer(address, "__eb_src");
            self.line("ldy", "#0");
            for b in 0..usize::from(size) {
                if b != 0 {
                    self.advance_near("__eb_src");
                }
                self.line("lda", "(__eb_src),y");
                self.line("sta", self.slot(dst, b));
            }
        } else {
            let pointer = self.prepare_indirect(address, size, "__eb_src", Some(dst));
            // Both scratch and allocated globals are outside the frame.
            // An indirect frame operand must still expose its two reads.
            let marker = if (pointer == "__eb_src" || pointer.starts_with("__eb_obj_"))
                && self.frame.bounded_accesses.contains(&address)
            {
                " ; cc8b:global-load"
            } else {
                ""
            };
            for b in 0..usize::from(size) {
                self.line("lda", format!("({pointer}),y{marker}"));
                self.line("sta", self.slot(dst, b));
                if b + 1 < usize::from(size) {
                    self.line("iny", "");
                }
            }
        }
    }
    fn store(&mut self, address: ValueId, src: ValueId) {
        let size = self.ty(src).size;
        if let Some((base, index)) = self.absolute_index(address) {
            self.line("ldy", self.byte(index, 0));
            for byte in 0..usize::from(size) {
                self.line("lda", self.byte(src, byte));
                self.line("sta", format!("{base}+{byte},y"));
            }
            return;
        }
        if let Some(base) = self.direct_address(address) {
            self.value_to_memory(src, &base, size);
        } else if size > 8 {
            self.pointer(address, "__eb_dst");
            if let Some(Known::Constant(0)) = self.frame.known[src] {
                self.count(size);
                self.helper("zero");
            } else {
                self.fixed_pointer(&self.slot(src, 0), "__eb_src");
                self.copy_count(size);
            }
        } else if self.native_unbounded(address, size) {
            self.pointer(address, "__eb_dst");
            self.line("ldy", "#0");
            for b in 0..usize::from(size) {
                if b != 0 {
                    self.advance_near("__eb_dst");
                }
                self.line("lda", self.byte(src, b));
                self.line("sta", "(__eb_dst),y");
            }
        } else {
            // Both paths immediately overwrite A/NZ with LDY/LDA. Reusing
            // the pointer therefore need not reconstruct the setup's A.
            let pointer = self.prepare_indirect(address, size, "__eb_dst", None);
            for b in 0..usize::from(size) {
                self.line("lda", self.byte(src, b));
                self.line("sta", format!("({pointer}),y"));
                if b + 1 < usize::from(size) {
                    self.line("iny", "");
                }
            }
        }
    }
    fn prepare_indirect(
        &mut self,
        address: ValueId,
        size: u16,
        scratch: &'static str,
        result: Option<ValueId>,
    ) -> String {
        if let Some((base, index)) = self.page_index(address, size) {
            // Keep the base low byte intact. The indirect access will
            // add Y, including the carry that adjusts the page.
            self.line("ldy", self.byte(index, 0));
            self.line("lda", format!("#<{base}"));
            self.line("sta", scratch);
            self.line("clc", "");
            self.line("lda", self.byte(index, 1));
            self.line("adc", format!("#>{base}"));
            self.line("sta", format!("{scratch}+1"));
            return scratch.to_owned();
        }
        // The 65816 adds Y to the full banked address. C pointer arithmetic
        // and peekw/pokew require the offset to wrap in 16 bits instead.
        // Materialize the word addition before accessing an unbounded base.
        let (base, y) = match self.frame.known[address] {
            Some(Known::IndirectIndex { base, index }) => (base, self.byte(index, 0)),
            Some(Known::Offset(base, offset))
                if u32::from(offset) + u32::from(size) <= 256
                    && (offset == 0
                        || self.frame.cpu == MosCpu::Nmos6502
                        || self.frame.bounded_accesses.contains(&address)) =>
            {
                (base, format!("#{offset}"))
            }
            _ => (address, "#0".to_owned()),
        };
        // A single access cannot overwrite a pointer needed by a later
        // byte of this operation. A word store still needs a snapshot.
        let pointer = match &self.frame.known[base] {
            Some(Known::Storage(name))
                if size == 1
                    && self.ty(base).size == 2
                    && self.frame.indirect_globals.contains(&base) =>
            {
                name.clone()
            }
            _ => self.indirect_pointer(base, scratch, result),
        };
        self.line("ldy", y);
        pointer
    }
    fn fixed_address_value(&mut self, dst: ValueId, name: &str) {
        self.line("lda", format!("#<({name})"));
        self.line("sta", self.slot(dst, 0));
        self.line("lda", format!("#>({name})"));
        self.line("sta", self.slot(dst, 1));
    }
    fn byte_loop(&mut self, plan: &crate::c99::byte_loop::Plan<'_>) {
        use crate::c99::byte_loop::{Destination, Source};
        if let (Source::Parameter(id), Destination::Bytes(d)) = (plan.source, plan.dest) {
            // The read window and the destination extent are both proved.
            // Keep overlapping transfers forward, one read per write.
            let at = self.frame.base + self.frame.locals[id];
            let src = if self.frame.indirect_bytes.contains(&at)
                && self.frame.indirect_bytes.contains(&(at + 1))
            {
                format!("__eb_frames+{at}")
            } else {
                let slot = local_symbol(self.function, id);
                for byte in 0..2 {
                    self.line("lda", format!("{slot}+{byte}"));
                    self.line("sta", format!("__eb_src+{byte}"));
                }
                "__eb_src".to_owned()
            };
            let step = self.fresh();
            self.line("ldy", "#0");
            self.label(&step);
            self.line("lda", format!("({src}),y"));
            self.line("sta", format!("__eb_obj_{}+{},y", d.name, d.offset));
            self.line("iny", "");
            self.line("cpy", format!("#{}", plan.len));
            self.line("bne", &step);
        } else {
            self.direct_byte_loop(plan);
        }
        if let Some((local, value)) = plan.write_back {
            self.line("lda", format!("#{}", value));
            self.line("sta", local_symbol(self.function, local));
        }
    }

    fn direct_byte_loop(&mut self, plan: &crate::c99::byte_loop::Plan<'_>) {
        use crate::c99::byte_loop::{Destination, Slice, Source};
        let addr = |s: Slice| format!("__eb_obj_{}+{},x", s.name, s.offset);
        // A descending loop saves CPX. Overlapping regions must retain the
        // source loop's forward read/write order, including propagation.
        let reverse = match (plan.dest, plan.source) {
            (Destination::Bytes(d), Source::Bytes(s)) => {
                plan.len <= 128
                    && (s.name != d.name || s.offset.abs_diff(d.offset) >= usize::from(plan.len))
            }
            (Destination::Bytes(_), Source::Fill(_)) => plan.len <= 128,
            (_, Source::Parameter(_)) => unreachable!("indirect copy requires a named destination"),
            (Destination::Port(_) | Destination::Exchange(_), _) => false,
        };
        // Constant data to one port needs only a countdown, even above 128.
        let countdown = matches!(
            (plan.dest, plan.source),
            (Destination::Port(_), Source::Fill(_))
        );
        let initial = if countdown {
            plan.len
        } else if reverse {
            plan.len - 1
        } else {
            0
        };
        let step = self.fresh();
        self.line("ldx", format!("#{initial}"));
        if let Source::Fill(n) = plan.source {
            self.line("lda", format!("#{n}"));
        }
        self.label(&step);
        if let Source::Bytes(s) = plan.source {
            self.line("lda", addr(s));
        }
        let dest = match plan.dest {
            Destination::Exchange(d) => {
                let Source::Bytes(s) = plan.source else {
                    unreachable!("exchange requires two buffers")
                };
                self.line("tay", "");
                self.line("lda", addr(d));
                self.line("sta", addr(s));
                self.line("tya", "");
                addr(d)
            }
            Destination::Bytes(d) => addr(d),
            Destination::Port(a) => format!("${a:04x}"),
        };
        self.line("sta", dest);
        if reverse || countdown {
            self.line("dex", "");
            self.line(if reverse { "bpl" } else { "bne" }, &step);
        } else {
            self.line("inx", "");
            self.line("cpx", format!("#{}", plan.len));
            self.line("bne", &step);
        }
    }

    fn contract_trap(&mut self, site: u32) {
        self.line("lda", format!("#{}", site & 255));
        self.line("sta", "__eb_contract_site");
        self.line("lda", format!("#{}", site >> 8));
        self.line("sta", "__eb_contract_site+1");
        let stopped = self.fresh();
        self.label(&stopped);
        self.line("brk", "");
        // BRK stacks PC+2. A handler returning with RTI must land on the jump
        // and trap again, never resume code whose contract did not hold.
        self.line("nop", "");
        self.line("jmp", &stopped);
    }
    fn branch_from(&mut self, inst: &Inst, yes: &str, no: &str) -> bool {
        match inst {
            Inst::Binary { op, lhs, rhs, .. }
                if matches!(
                    op,
                    Binary::Eq | Binary::Ne | Binary::Lt | Binary::Le | Binary::Gt | Binary::Ge
                ) =>
            {
                self.compare_branch(*op, *lhs, *rhs, yes, no)
            }
            Inst::Unary {
                op: Unary::LogicalNot,
                src,
                ..
            } => self.branch_value(*src, no, yes),
            Inst::Cast {
                boolean: true, src, ..
            } => self.branch_value(*src, yes, no),
            _ => return false,
        }
        true
    }

    fn function(
        &mut self,
        coalesce_aggregates: bool,
        variant: selection::Variant<'_>,
    ) -> Result<switch::Output, String> {
        self.label(&format!("__eb_fn_{}", self.function.name));
        self.receive_register_argument();
        let cursor = if let selection::Variant::Cursor(plan) = variant {
            self.rebase(plan);
            Some(plan)
        } else {
            None
        };
        let coalesce_aggregates = coalesce_aggregates && cursor.is_none();
        let uses = use_counts(self.function);
        let rerolled = if coalesce_aggregates {
            crate::c99::reroll::plans(self.program, self.function)
        } else {
            BTreeMap::new()
        };
        let transfers = match variant {
            selection::Variant::Standard { transfers, .. } => Some(transfers),
            selection::Variant::Cursor(_) => None,
        };
        let switches = if matches!(variant, selection::Variant::Standard { tables: true, .. }) {
            switch::plans(self.program, self.function, &self.frame.known, &uses)
        } else {
            BTreeMap::new()
        };
        let omitted: BTreeSet<_> = switches
            .values()
            .flat_map(|plan| plan.omitted.iter().copied())
            .collect();
        let carry_plan = self.carry_plan();
        let shifts = if cursor.is_none() && self.frame.cpu == MosCpu::Nmos6502 {
            conditional_shift::plans(self.program, self.function, self.frame, &carry_plan)
        } else {
            BTreeMap::new()
        };
        let mut arithmetic_result = None;
        let mut switch_output = switch::Output::default();
        let mut argument_ready = None;
        let mut skip_until = 0;
        let mut skip = None;
        for (position, inst) in self.function.instructions.iter().enumerate() {
            self.global_write = self.global_writes.get(position).copied().unwrap_or(false);
            let skipped =
                position < skip_until || skip == Some(position) || omitted.contains(&position);
            if let Some(plan) = cursor {
                if let Some(&(dst, src)) = plan.low_bytes.get(&position) {
                    if skipped {
                        return Err("cursor byte observation consumed by another selection".into());
                    }
                    self.offset_byte(plan, dst, src);
                    continue;
                }
            }
            if skipped {
                continue;
            }
            if let Some(plan) = switches.get(&position) {
                self.switch_dispatch(plan, &mut switch_output);
                skip_until = plan.end + 1;
                continue;
            }
            if let Some(plan) = rerolled.get(&position) {
                self.reroll(plan);
                skip_until = plan.end;
                continue;
            }
            if let Some(plan) = transfers.and_then(|plans| plans.get(&position)) {
                self.byte_loop(plan);
                skip_until = plan.end;
                continue;
            }
            if let Some(plan) = self.frame.copies.get(&position) {
                debug_assert!(coalesce_aggregates);
                skip_until = self.aggregate_copy(position, plan);
                continue;
            }
            if self.carry_rotate(position, &carry_plan) {
                continue;
            }
            if let Some(shift) = shifts.get(&position) {
                self.conditional_shift(shift);
                skip_until = shift.end;
                continue;
            }
            if let Some(end) = self.lane_update(position, &uses, &shifts) {
                skip_until = end;
                continue;
            }
            if let Some(end) = self.byte_update(position, &uses) {
                skip_until = end;
                continue;
            }
            if self.snapshot_store(position, &uses) {
                skip = Some(position + 1);
                continue;
            }
            if matches!(
                inst,
                Inst::Load { .. }
                    | Inst::Binary {
                        op: Binary::Shl,
                        ..
                    }
            ) && !switches.contains_key(&(position + 1))
                && !omitted.contains(&(position + 1))
            {
                if let Some(end) = self.memory_operand(position, &uses) {
                    skip_until = end;
                    continue;
                }
            }
            if let Some(plan) = self.frame.scaled.get(&position) {
                if self.scaled_access(plan) {
                    skip_until = plan.end;
                    continue;
                }
            }
            if let Some(end) = self
                .shifted_sum(position, &uses)
                .or_else(|| self.widening_shift(position, &uses))
            {
                skip_until = end;
                continue;
            }
            if self.shifted_byte(position, &uses) {
                skip = Some(position + 1);
                continue;
            }
            if self.indirect_byte_result(position, &uses).is_some()
                || self.result_placement(position, &uses)
            {
                skip = Some(position + 1);
                continue;
            }
            if let Inst::Rotate { dst, src, left } = inst {
                if self.register_result().is_none()
                    && uses[*dst] == 1
                    && matches!(self.function.instructions.get(position + 1),
                        Some(Inst::Return(Some(value))) if value == dst)
                {
                    self.rotate(None, *src, *left);
                    self.line("rts", "");
                    skip = Some(position + 1);
                    continue;
                }
            }
            if let Inst::WideningMul { dst, lhs, rhs } = inst {
                // Address-taking counts as a use too: a sole return guarantees
                // no observer requires this private temporary's storage.
                if self.register_result().is_none()
                    && uses[*dst] == 1
                    && matches!(
                        self.function.instructions.get(position + 1),
                        Some(Inst::Return(Some(value))) if value == dst
                    )
                {
                    self.widening_mul(position, None, *lhs, *rhs);
                    self.line("rts", "");
                    skip = Some(position + 1);
                    continue;
                }
            }

            // A comparison used only by the following guard or branch can
            // select the successor directly, without storing a C boolean.
            if let Some(dst) = destination(inst).filter(|&v| uses[v] == 1) {
                match self.function.instructions.get(position + 1) {
                    Some(Inst::Branch { condition, yes, no }) if *condition == dst => {
                        if let Some(flag) = self.wrap_flag(arithmetic_result.take(), position) {
                            self.branch_flags(flag, &self.block(*yes), &self.block(*no));
                            skip = Some(position + 1);
                            continue;
                        }
                        if self.branch_from(inst, &self.block(*yes), &self.block(*no)) {
                            skip = Some(position + 1);
                            continue;
                        }
                    }
                    Some(Inst::Guard { condition, site }) if *condition == dst => {
                        let pass = self.fresh();
                        let fail = self.fresh();
                        if self.branch_from(inst, &pass, &fail) {
                            self.label(&fail);
                            self.contract_trap(*site);
                            self.label(&pass);
                            skip = Some(position + 1);
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            if destination(inst).is_some_and(|dst| self.frame.known[dst].is_some()) {
                continue;
            }
            match inst {
                Inst::Const { dst, value } => {
                    if self.ty(*dst).size > 4 && *value != 0 {
                        return Err("nonzero aggregate constant".into());
                    }
                    if self.ty(*dst).size > 8 {
                        self.fixed_pointer(&self.slot(*dst, 0), "__eb_dst");
                        self.count(self.ty(*dst).size);
                        self.helper("zero");
                    } else {
                        for b in 0..usize::from(self.ty(*dst).size) {
                            self.line(
                                "lda",
                                format!("#{}", if b < 4 { (value >> (b * 8)) & 255 } else { 0 }),
                            );
                            self.line("sta", self.slot(*dst, b));
                        }
                    }
                }
                Inst::Address { dst, address } => match address {
                    Address::Value(v) => {
                        self.fixed_address_value(*dst, &format!("{}__value{v}", self.function.name))
                    }
                    Address::Global(s) => {
                        self.fixed_address_value(*dst, &global_symbol(self.program, s))
                    }
                    Address::Local(id) => {
                        self.fixed_address_value(*dst, &local_symbol(self.function, *id))
                    }
                },
                Inst::Copy { dst, src } => self.copy_value(*dst, *src),
                Inst::Cast { dst, src, boolean } => self.cast(*dst, *src, *boolean),
                Inst::Load { dst, address, .. } => {
                    if self.load_register_argument(position, *dst, *address, &uses) {
                        argument_ready = Some(position + 1);
                    } else {
                        self.load(*dst, *address);
                    }
                }
                Inst::Store { address, src, .. } => self.store(*address, *src),
                // A constant zero bank uses the normal near modes, including
                // direct-page pointers. Each IR operation still touches one byte.
                Inst::FarLoad { dst, bank, offset }
                    if matches!(self.frame.known[*bank], Some(Known::Constant(0))) =>
                {
                    self.load(*dst, *offset);
                }
                Inst::FarStore { bank, offset, src }
                    if matches!(self.frame.known[*bank], Some(Known::Constant(0))) =>
                {
                    self.store(*offset, *src);
                }
                Inst::FarLoad { dst, bank, offset } => {
                    let operand = self.far_operand(*bank, *offset);
                    self.line("lda", operand);
                    self.line("sta", self.slot(*dst, 0));
                }
                Inst::FarStore { bank, offset, src } => {
                    let operand = self.far_operand(*bank, *offset);
                    self.line("lda", self.byte(*src, 0));
                    self.line("sta", operand);
                }
                Inst::Vram { args, fill } => self.video_write(*args, *fill),
                Inst::Fill {
                    address,
                    value,
                    count,
                } => {
                    if self.frame.speed && self.fixed_fill(*address, *value, *count) {
                        continue;
                    }
                    self.pointer(*address, "__eb_dst");
                    self.value_to_memory(*count, "__eb_len", 2);
                    self.line("lda", self.byte(*value, 0));
                    self.helper("fill");
                }
                Inst::Unary { dst, op, src } => {
                    if matches!(op, Unary::LogicalNot) {
                        self.normalize(*dst, *src, true);
                    } else {
                        if matches!(op, Unary::Neg) {
                            self.line("sec", "");
                        }
                        for b in 0..usize::from(self.ty(*dst).size) {
                            if matches!(op, Unary::Neg) {
                                self.line("lda", "#0");
                                self.line("sbc", self.byte(*src, b));
                            } else {
                                self.line("lda", self.byte(*src, b));
                                self.line("eor", "#$ff");
                            }
                            self.line("sta", self.slot(*dst, b));
                        }
                    }
                }
                Inst::Binary { dst, op, lhs, rhs } => {
                    self.binary(position, *dst, *op, *lhs, *rhs)?;
                    if matches!(op, Binary::Add | Binary::Sub) {
                        arithmetic_result = Some(self.arithmetic_result(position));
                    }
                }
                Inst::Rotate { dst, src, left } => self.rotate(Some(*dst), *src, *left),
                Inst::WideningMul { dst, lhs, rhs } => {
                    self.widening_mul(position, Some(*dst), *lhs, *rhs)
                }
                Inst::BcdAdd {
                    dst,
                    lhs,
                    rhs,
                    bytes,
                } => {
                    self.bcd_add(&self.slot(*dst, 0), *lhs, *rhs, *bytes);
                    arithmetic_result = Some(self.arithmetic_result(position));
                }
                Inst::Label(l) => self.label(&self.block(*l)),
                Inst::Jump(l) => self.line("jmp", self.block(*l)),
                Inst::Branch { condition, yes, no } => {
                    self.branch_value(*condition, &self.block(*yes), &self.block(*no));
                }
                Inst::Guard { condition, site } => {
                    // Test every original condition byte before any facts
                    // supplied by this guard may affect subsequent code.
                    self.line("lda", self.byte(*condition, 0));
                    for byte in 1..usize::from(self.ty(*condition).size) {
                        self.line("ora", self.byte(*condition, byte));
                    }
                    let passed = self.fresh();
                    self.line("bne", &passed);
                    self.contract_trap(*site);
                    self.label(&passed);
                }
                Inst::Refine { .. } => {}
                Inst::Trap { site } => self.contract_trap(*site),
                Inst::Contract { site, .. } => {
                    return Err(format!("unresolved contract site {site}"))
                }
                Inst::Call {
                    dst,
                    function,
                    args,
                } => {
                    let callee = self
                        .program
                        .functions
                        .iter()
                        .find(|f| &f.name == function)
                        .ok_or("undefined call")?;
                    if args.len() != callee.params.len() {
                        return Err("call argument count mismatch".into());
                    }
                    let register_argument = self.calls.signatures[function].argument;
                    for (i, arg) in args.iter().enumerate() {
                        if self.frame.outgoing.contains_key(arg)
                            || register_argument
                                .is_some_and(|argument| i >= argument.first_parameter)
                        {
                            continue;
                        }
                        self.value_to_memory(
                            *arg,
                            &format!("{function}__arg{i}"),
                            callee.locals[callee.params[i]].size,
                        );
                    }
                    if let Some(argument) =
                        register_argument.filter(|_| argument_ready != Some(position))
                    {
                        self.pass_register_argument(args, argument);
                    }
                    self.line("jsr", format!("__eb_fn_{function}"));
                    if let Some(dst) = dst {
                        if let Some(width) = self.calls.signatures[function].result {
                            if self.capture_register_result(*dst, width, position, &uses) {
                                skip = Some(position + 1);
                            }
                            continue;
                        }
                        if coalesce_aggregates
                            && self.store_call_result(position, callee, *dst, &uses)
                        {
                            skip = Some(position + 1);
                            continue;
                        }
                        let size = self.ty(*dst).size;
                        if size > 8 {
                            self.fixed_pointer(&format!("{function}__result"), "__eb_src");
                            self.fixed_pointer(&self.slot(*dst, 0), "__eb_dst");
                            self.copy_count(size);
                        } else {
                            for b in 0..usize::from(size) {
                                self.line("lda", format!("{function}__result+{b}"));
                                self.line("sta", self.slot(*dst, b));
                            }
                        }
                    }
                }
                Inst::Return(value) => {
                    if let Some(v) = value {
                        if self.return_in_registers(*v) {
                            self.line("rts", "");
                            continue;
                        }
                        let already_in_result = (0..usize::from(self.ty(*v).size)).all(|byte| {
                            self.frame_byte(&self.byte(*v, byte))
                                == Some(self.frame.base + self.frame.result + byte)
                        });
                        if !already_in_result {
                            self.value_to_memory(
                                *v,
                                &format!("{}__result", self.function.name),
                                self.ty(*v).size,
                            );
                        }
                    }
                    self.line("rts", "");
                }
            }
        }
        if !matches!(
            self.function.instructions.last(),
            Some(Inst::Return(_) | Inst::Trap { .. })
        ) {
            self.line("rts", "");
        }
        Ok(switch_output)
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    fn guard_program(width: u16, site: u32) -> Program {
        Program {
            objects: Vec::new(),
            roots: vec!["guarded".into()],
            functions: vec![Function {
                name: "guarded".into(),
                params: vec![0],
                return_type: None,
                locals: vec![Local {
                    name: "condition".into(),
                    size: width,
                    alignment: 1,
                    volatile: false,
                }],
                values: vec![
                    ValueType::WORD,
                    ValueType {
                        size: width,
                        signed: false,
                    },
                ],
                instructions: vec![
                    Inst::Address {
                        dst: 0,
                        address: Address::Local(0),
                    },
                    Inst::Load {
                        dst: 1,
                        address: 0,
                        volatile: false,
                    },
                    Inst::Guard { condition: 1, site },
                    Inst::Return(None),
                ],
            }],
        }
    }

    #[test]
    fn guards_test_every_original_byte_and_report_full_site_word() {
        for width in [1, 2, 4] {
            let assembly = emit(&guard_program(width, 0x1234)).unwrap();
            assert!(assembly.contains("lda guarded__local0+0"));
            for byte in 1..width {
                assert!(assembly.contains(&format!("ora guarded__local0+{byte}")));
            }
            assert!(assembly.contains("lda #52\n    sta __eb_contract_site"));
            assert!(assembly.contains("lda #18\n    sta __eb_contract_site+1"));
            assert!(assembly.contains(".export __eb_contract_site\n__eb_contract_site: .res 2"));
            assert!(assembly.contains("brk\n    nop\n    jmp guarded__internal"));
        }
    }

    #[test]
    fn guard_conditions_keep_pre_store_snapshot_alive() {
        let mut program = guard_program(4, 1);
        let function = &mut program.functions[0];
        function.values.push(ValueType {
            size: 4,
            signed: false,
        });
        function.instructions.splice(
            2..2,
            [
                Inst::Const { dst: 2, value: 0 },
                Inst::Store {
                    address: 0,
                    src: 2,
                    volatile: false,
                },
            ],
        );
        let known = known_values(&program.functions[0], &program);
        assert_eq!(
            known[1], None,
            "the guard must not reread the overwritten local"
        );
        assert_eq!(operands(&program.functions[0].instructions[4]), vec![1]);
        let assembly = emit(&program).unwrap();
        let save = assembly.find("sta __eb_frames+").unwrap();
        let overwrite = assembly.find("sta guarded__local0").unwrap();
        assert!(save < overwrite);
    }

    #[test]
    fn trap_storage_is_lazy_and_failed_traps_do_not_return() {
        let mut program = guard_program(1, 1);
        program.functions[0].instructions = vec![Inst::Return(None)];
        assert!(!emit(&program).unwrap().contains("__eb_contract_site"));
        program.functions[0].instructions = vec![Inst::Trap { site: 65535 }];
        let assembly = emit(&program).unwrap();
        assert!(assembly.contains("__eb_contract_site"));
        assert!(assembly.contains("brk\n    nop\n    jmp guarded__internal"));
        assert!(!assembly.contains("    rts"));
    }

    #[test]
    fn unresolved_and_unrepresentable_contract_sites_are_diagnostics() {
        let mut program = guard_program(1, 65536);
        assert!(emit(&program).unwrap_err().contains("16-bit failure ABI"));
        program.functions[0].instructions[2] = Inst::Contract {
            kind: ContractKind::Assume,
            condition: 1,
            site: 7,
        };
        assert!(emit(&program)
            .unwrap_err()
            .contains("unresolved contract site 7"));
    }
}
