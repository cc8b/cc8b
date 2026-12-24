//! Bounded global accesses through arguments, cursors and temporaries.
//! A complete window protects the compiler's pointer backing cells from
//! stores and keeps banked addressing inside one object. It never implies
//! that two user pointers are disjoint.
use super::*;
use std::collections::VecDeque;

use crate::c99::copy::{ObjectWindow as Window, ParameterWindows};

/// Reused by layout variants which preserve all calls and effective addresses.
#[derive(Default)]
pub(super) struct ProgramBounds {
    parameters: ParameterWindows,
    bounded_writes: BTreeSet<String>,
    confined: BTreeSet<String>,
}

impl ProgramBounds {
    pub fn analyze(program: &Program, proofs: &mut ProofCache) -> Self {
        let parameters = proofs.parameter_windows(program);
        let bounded_writes = proofs.bounded_writes(program);
        let mut confined = bounded_writes.clone();
        let loads = proofs.bounded_loads(program);
        for f in &program.functions {
            // Bounded writes alone do not rule out observing an active slot
            // through a numeric address. Require every read to be in bounds.
            let reads = loads.get(&f.name);
            if f.instructions
                .iter()
                .enumerate()
                .any(|(at, inst)| match inst {
                    Inst::Load { .. } => !reads.is_some_and(|s| s.contains(&at)),
                    Inst::Store { volatile: true, .. } => true,
                    _ => false,
                })
                || !crate::c99::copy::direct_locals(f)
            {
                confined.remove(&f.name);
            }
        }
        Self {
            parameters,
            bounded_writes,
            confined,
        }
    }

    /// A read can observe a caller's storage but cannot change its value.
    /// Retaining an index bound therefore needs only the write proof, unlike
    /// removing the storage itself. Recheck local uses on the current variant.
    pub fn local_isolation(&self, f: &Function) -> crate::c99::range::LocalIsolation<'_> {
        crate::c99::range::LocalIsolation::for_function(f, &self.bounded_writes)
    }

    /// A callee can read a caller's slot even when it never writes it.
    /// Resolve children first, using the actual nonrecursive call graph.
    pub fn isolated(&self, program: &Program, graph: &CallGraph) -> Vec<bool> {
        let mut isolated = vec![false; program.functions.len()];
        for &id in graph.order.iter().rev() {
            isolated[id] = self.confined.contains(&program.functions[id].name)
                && graph.edges[id].iter().all(|&child| isolated[child]);
        }
        isolated
    }

    pub fn mark_frames(&self, program: &Program, graph: &CallGraph, frames: &mut [Frame]) {
        for (frame, isolated) in frames.iter_mut().zip(self.isolated(program, graph)) {
            frame.isolated = isolated;
        }
    }
}

pub(super) struct AccessBounds<'a> {
    pub program: &'a ProgramBounds,
    pub advances: &'a stride::Advances,
}

impl Window {
    fn shifted(self, offset: i64) -> Option<Self> {
        let before = i64::from(self.before) + offset;
        let after = i64::from(self.after) - offset;
        Some(Self {
            before: u16::try_from(before).ok()?,
            after: u16::try_from(after).ok()?,
        })
    }
    fn union(self, other: Self) -> Self {
        Self {
            before: self.before.min(other.before),
            after: self.after.min(other.after),
        }
    }
    /// A dynamic displacement can be anywhere between zero and its bound.
    /// Keep the guaranteed space on *both* sides for subsequent field offsets.
    fn displaced(self, maximum: u32, subtract: bool) -> Option<Self> {
        let end = i64::from(maximum);
        Some(self.union(self.shifted(if subtract { -end } else { end })?))
    }
}

fn global(program: &Program, known: &Option<Known>) -> Option<Window> {
    let Some(Known::Address(name, offset)) = known else {
        return None;
    };
    let object = program
        .objects
        .iter()
        .find(|object| !object.read_only && *name == global_symbol(program, &object.name))?;
    let offset = usize::try_from(*offset).ok()?;
    Some(Window {
        before: u16::try_from(offset).ok()?,
        after: u16::try_from(object.data.len().checked_sub(offset)?).ok()?,
    })
}

#[derive(Clone, PartialEq, Eq)]
struct State {
    parameters: Vec<bool>,
    values: Vec<Option<Window>>,
}
impl State {
    fn clobber(&mut self) {
        self.parameters.fill(false);
        self.values.fill(None);
    }
    fn join(&mut self, other: &Self, widen: bool) -> bool {
        let old = self.clone();
        for (ours, theirs) in self.parameters.iter_mut().zip(&other.parameters) {
            *ours &= *theirs;
        }
        for (ours, theirs) in self.values.iter_mut().zip(&other.values) {
            *ours = match (*ours, *theirs) {
                (Some(a), Some(b)) if !widen || a == b => Some(a.union(b)),
                _ => None,
            };
        }
        *self != old
    }
}

struct Context<'a> {
    program: &'a Program,
    function: &'a Function,
    frame: &'a Frame,
    inputs: &'a [Option<Window>],
    // Track pointer-valued locals only in the caller-first analysis.
    // These occupy the tail of State::values, so all kills and CFG joins apply.
    tracked_locals: &'a [bool],
    advances: Option<&'a BTreeMap<usize, Window>>,
}

/// A summary is contextual: a helper writing through its pointer argument is
/// safe only for this caller's complete allocated-global window. Cache only
/// completed proofs, and reject recursive dependencies instead of assuming a
/// fixed point. No summary describes returned pointers or disjoint globals.
struct CallSummaries<'a> {
    program: &'a Program,
    frames: &'a [Frame],
    names: HashMap<&'a str, usize>,
    // Used only for the bank proof, never for deferred loads or aliasing.
    bss_stores: BTreeSet<(&'a str, usize)>,
    eligible: Vec<Vec<bool>>,
    cache: HashMap<(usize, Vec<Option<Window>>), bool>,
    active: BTreeSet<usize>,
}

impl CallSummaries<'_> {
    fn preserves(&mut self, function: &str, mut inputs: Vec<Option<Window>>) -> bool {
        let Some(&id) = self.names.get(function) else {
            return false;
        };
        if inputs.len() != self.eligible[id].len() || self.active.contains(&id) {
            return false;
        }
        for (input, eligible) in inputs.iter_mut().zip(&self.eligible[id]) {
            if !eligible {
                *input = None;
            }
        }
        let key = (id, inputs.clone());
        if let Some(&answer) = self.cache.get(&key) {
            return answer;
        }
        // Bound contextual expansion independently of the per-function CFG
        // worklist. Exhaustion loses an optimization, never a clobber.
        if self.active.len() >= 32 || self.cache.len() + self.active.len() >= 4096 {
            return false;
        }
        self.active.insert(id);
        let context = Context {
            program: self.program,
            function: &self.program.functions[id],
            frame: &self.frames[id],
            inputs: &inputs,
            tracked_locals: &[],
            advances: None,
        };
        let answer = function_plan(context, self, |_, _, _, _| {}).preserves;
        self.active.remove(&id);
        self.cache.insert(key, answer);
        answer
    }
}

struct Plan {
    stores: Vec<bool>,
    preserves: bool,
}

/// Facts at an addition, before either operand can change. The bound
/// includes both the caller's object and the remaining range of Y.
pub(super) struct IndexedWindow {
    pub base: ValueId,
    pub index: ValueId,
    pub width: u16,
}

#[derive(Default)]
pub(super) struct AccessPlan {
    pub stores: Vec<bool>,
    pub indexed: BTreeMap<usize, IndexedWindow>,
}

impl Context<'_> {
    fn value(&self, state: &State, id: ValueId) -> Option<Window> {
        global(self.program, &self.frame.known[id]).or(state.values[id])
    }

    fn indexed_window(&self, state: &State, at: usize) -> Option<IndexedWindow> {
        let Inst::Binary {
            op: Binary::Add,
            lhs,
            rhs,
            ..
        } = self.function.instructions[at]
        else {
            return None;
        };
        let &[left, right] = self.frame.operand_maxima.get(at)?;
        for (base, index, maximum) in [(lhs, rhs, right), (rhs, lhs, left)] {
            let (None | Some(Known::Storage(_)), Some(maximum @ 0..=255)) =
                (&self.frame.known[base], maximum)
            else {
                continue;
            };
            if let Some(window) = self.value(state, base) {
                let end = window.after.min(256);
                if maximum < u32::from(end) {
                    return Some(IndexedWindow {
                        base,
                        index,
                        width: end - maximum as u16,
                    });
                }
            }
        }
        None
    }

    /// An indirect,Y access on the 65816 carries into the next bank. A
    /// wrapped 16-bit result may be in bounds while its base is not. Require
    /// the complete access to fit the original base's window without wrapping
    /// either the effective address or the byte index. Known::Offset supplies
    /// the exact base relationship. Both facts must still hold at this use.
    fn bounded_access(&self, state: &State, inst: &Inst) -> Option<ValueId> {
        let (address, value) = match *inst {
            Inst::Load {
                address,
                dst,
                volatile: false,
            } => (address, dst),
            Inst::Store {
                address,
                src,
                volatile: false,
            } => (address, src),
            _ => return None,
        };
        let width = self.function.values[value].size;
        let (base, offset) = match self.frame.known[address] {
            Some(Known::Offset(base, offset @ 0..=255)) if offset > 0 || width > 1 => {
                (base, offset)
            }
            // A relocated byte access may use the low subscript in Y. Its
            // whole window has to be valid even for a single-byte store.
            Some(Known::Relocated(..)) => (address, 0),
            // A word at Y=0 needs a proof for Y=1. Even a single-byte
            // read can otherwise observe the active caller's private frame.
            // After exact cancellation a byte load can use the final
            // address window without displacing the pointer. Byte stores
            // at Y=0 already have a separate per-instruction store proof.
            None | Some(Known::Storage(_) | Known::Offset(_, 0))
                if width > 1 || matches!(inst, Inst::Load { .. }) =>
            {
                (address, 0)
            }
            _ => return None,
        };
        let end = offset.checked_add(width)?;
        let window = self.value(state, base)?;
        let displaced = self.value(state, address)?;
        ((1..=8).contains(&width)
            && end <= 256
            && end <= window.after
            && window.shifted(i64::from(offset))? == displaced)
            .then_some(address)
    }
    fn local(&self, address: ValueId, width: u16) -> Option<usize> {
        let Some(Known::Address(name, offset)) = &self.frame.known[address] else {
            return None;
        };
        let end = usize::try_from(*offset)
            .ok()?
            .checked_add(usize::from(width))?;
        self.function
            .locals
            .iter()
            .enumerate()
            .find_map(|(id, local)| {
                (!local.volatile
                    && *name == local_symbol(self.function, id)
                    && end <= usize::from(local.size))
                .then_some(id)
            })
    }
    fn transfer(
        &self,
        state: &mut State,
        at: usize,
        inst: &Inst,
        summaries: &mut CallSummaries<'_>,
    ) -> (bool, bool) {
        let mut result = None;
        let mut safe_store = false;
        let mut preserves = true;
        match inst {
            Inst::Address { dst, .. } => result = global(self.program, &self.frame.known[*dst]),
            Inst::Copy { src, .. }
            | Inst::Cast {
                src,
                boolean: false,
                ..
            } => {
                if self.function.values[*src].size == 2 {
                    result = self.value(state, *src);
                }
            }
            Inst::Binary { op, lhs, rhs, .. } if matches!(op, Binary::Add | Binary::Sub) => {
                if let Some(Known::Constant(offset)) = self.frame.known[*rhs] {
                    let offset =
                        i64::from(offset & 65535) * if *op == Binary::Sub { -1 } else { 1 };
                    result = self
                        .value(state, *lhs)
                        .and_then(|window| window.shifted(offset));
                } else if let (Binary::Add, Some(Known::Constant(offset))) =
                    (op, &self.frame.known[*lhs])
                {
                    result = self
                        .value(state, *rhs)
                        .and_then(|window| window.shifted(i64::from(offset & 65535)));
                } else {
                    // The range analysis already bounds Mul and WideningMul
                    // without target overflow. Consume the bound at this use,
                    // never at an earlier definition of a mutable IR value.
                    if let Some(&[left, right]) = self.frame.operand_maxima.get(at) {
                        result = self
                            .value(state, *lhs)
                            .and_then(|window| window.displaced(right?, *op == Binary::Sub));
                        if result.is_none() && *op == Binary::Add {
                            result = self
                                .value(state, *rhs)
                                .and_then(|window| window.displaced(left?, false));
                        }
                    }
                }
            }
            Inst::Load {
                dst,
                address,
                volatile: false,
            } => {
                if self.function.values[*dst].size == 2 {
                    if let Some(local) = self.local(*address, 2) {
                        if self.function.locals[local].size == 2 {
                            if let Some(parameter) =
                                self.function.params.iter().position(|&p| p == local)
                            {
                                if state.parameters[parameter] {
                                    result = self.inputs[parameter];
                                }
                            } else if self.tracked_locals.get(local) == Some(&true) {
                                result = state.values[self.function.values.len() + local];
                            }
                        }
                    }
                }
            }
            Inst::Store {
                address,
                src,
                volatile: false,
            } => {
                let width = self.function.values[*src].size;
                safe_store = self
                    .value(state, *address)
                    .is_some_and(|window| width <= window.after);
                if !safe_store {
                    if let Some(local) = self.local(*address, width) {
                        if self.tracked_locals.get(local) == Some(&true) {
                            // A partial overwrite loses the whole pointer.
                            state.values[self.function.values.len() + local] = if width == 2 {
                                self.advances
                                    .and_then(|updates| updates.get(&at))
                                    .copied()
                                    .or_else(|| self.value(state, *src))
                            } else {
                                None
                            };
                        }
                    } else if !summaries
                        .bss_stores
                        .contains(&(self.function.name.as_str(), at))
                    {
                        state.clobber();
                        preserves = false;
                    }
                }
            }
            Inst::Call { function, args, .. } => {
                let inputs = args.iter().map(|&arg| self.value(state, arg)).collect();
                preserves = summaries.preserves(function, inputs);
                if !preserves {
                    state.clobber();
                }
            }
            Inst::Vram { .. }
            | Inst::FarLoad { .. }
            | Inst::FarStore { .. }
            | Inst::Fill { .. }
            | Inst::Load { volatile: true, .. }
            | Inst::Store { volatile: true, .. } => {
                state.clobber();
                preserves = false;
            }
            _ => {}
        }
        if let Some(dst) = destination(inst) {
            state.values[dst] = if self.function.values[dst].size == 2 {
                result
            } else {
                None
            };
        }
        (safe_store, preserves)
    }
}

fn function_plan(
    context: Context<'_>,
    summaries: &mut CallSummaries<'_>,
    mut visit: impl FnMut(&Context<'_>, &State, usize, &Inst),
) -> Plan {
    let f = context.function;
    let n = f.instructions.len();
    let mut plan = vec![false; n];
    if n == 0 {
        return Plan {
            stores: plan,
            preserves: true,
        };
    }
    let labels: HashMap<_, _> = f
        .instructions
        .iter()
        .enumerate()
        .filter_map(|(i, inst)| {
            if let Inst::Label(label) = inst {
                Some((*label, i))
            } else {
                None
            }
        })
        .collect();
    let mut entries = vec![None; n];
    entries[0] = Some(State {
        parameters: context.inputs.iter().map(Option::is_some).collect(),
        values: vec![None; f.values.len() + context.tracked_locals.len()],
    });
    let mut pending = VecDeque::from([0]);
    let mut queued = vec![false; n];
    queued[0] = true;
    let mut changes = vec![0; n];
    let mut steps = 0;
    while let Some(at) = pending.pop_front() {
        queued[at] = false;
        steps += 1;
        if steps > n.saturating_mul(128) {
            return Plan {
                stores: plan,
                preserves: false,
            };
        }
        let mut state = entries[at].as_ref().unwrap().clone();
        context.transfer(&mut state, at, &f.instructions[at], summaries);
        let successors = match &f.instructions[at] {
            Inst::Jump(label) => vec![labels[label]],
            Inst::Branch { yes, no, .. } => vec![labels[yes], labels[no]],
            Inst::Return(_) | Inst::Trap { .. } => vec![],
            _ if at + 1 < n => vec![at + 1],
            _ => vec![],
        };
        for next in successors {
            let changed = if let Some(entry) = &mut entries[next] {
                entry.join(&state, changes[next] >= 8)
            } else {
                entries[next] = Some(state.clone());
                true
            };
            if changed {
                changes[next] += 1;
                if !queued[next] {
                    queued[next] = true;
                    pending.push_back(next);
                }
            }
        }
    }
    let mut preserves = true;
    for (at, entry) in entries.into_iter().enumerate() {
        if let Some(mut state) = entry {
            // Observe converged facts only, before this instruction's effects.
            visit(&context, &state, at, &f.instructions[at]);
            let (store, retained) =
                context.transfer(&mut state, at, &f.instructions[at], summaries);
            plan[at] = store;
            preserves &= retained;
        }
    }
    Plan {
        stores: plan,
        preserves,
    }
}

fn eligible_parameters(program: &Program, f: &Function) -> Vec<bool> {
    let (escaped, origins) = crate::c99::opt::escaping_locals(f);
    f.params
        .iter()
        .map(|&local| {
            program.is_private(f) && f.locals[local].size == 2
            && !f.locals[local].volatile && !escaped.contains(&local)
            && !f.instructions.iter().any(|inst| {
                matches!(inst, Inst::Store { address, .. } if origins[*address].contains(&local))
            })
        })
        .collect()
}

fn call_summaries<'a>(program: &'a Program, frames: &'a [Frame]) -> CallSummaries<'a> {
    CallSummaries {
        program,
        frames,
        bss_stores: BTreeSet::new(),
        names: program
            .functions
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.as_str(), i))
            .collect(),
        eligible: program
            .functions
            .iter()
            .map(|f| eligible_parameters(program, f))
            .collect(),
        cache: HashMap::new(),
        active: BTreeSet::new(),
    }
}

/// A runtime subscript can have a wider range than its array. Even when the
/// compiler can't prove the subscript in bounds, it can sometimes exclude a
/// write to any frame. emit_objects places fixed BSS globals consecutively
/// before the frame overlay. Ignore padding and optional zero-page globals
/// when computing the minimum space left in that segment.
///
/// This fact only protects the bytes holding a pointer. It does not extend
/// the pointer's object window or authorize an indexed access to the array.
fn fixed_bss_stores<'a>(program: &'a Program, frames: &[Frame]) -> BTreeSet<(&'a str, usize)> {
    let mut suffix = HashMap::new();
    let mut remaining = 0usize;
    for object in program.objects.iter().rev() {
        if object.placement != ObjectPlacement::ZeroPage && object_segment(object) == "BSS" {
            remaining += object.data.len();
            suffix.insert(global_symbol(program, &object.name), remaining);
        }
    }
    let mut stores = BTreeSet::new();
    if suffix.is_empty() {
        return stores;
    }
    for (f, frame) in program.functions.iter().zip(frames) {
        let mut space = vec![0; f.values.len()];
        for (at, inst) in f.instructions.iter().enumerate() {
            match *inst {
                // relocate_words requires a single definition and a single
                // use in the same straight-line region without side effects.
                // Use the original add's operands and bounds together. The
                // relocation itself may already include a folded index bias.
                Inst::Binary {
                    dst,
                    op: Binary::Add,
                    lhs,
                    rhs,
                } if matches!(frame.known[dst], Some(Known::Relocated(..))) => {
                    let Some(bounds) = frame.operand_maxima.get(at) else {
                        continue;
                    };
                    for (base, bound) in [(lhs, bounds[1]), (rhs, bounds[0])] {
                        let (Some(Known::Address(name, offset)), Some(max)) =
                            (&frame.known[base], bound)
                        else {
                            continue;
                        };
                        let Some(&span) = suffix.get(name) else {
                            continue;
                        };
                        if let Ok(start) = usize::try_from(*offset) {
                            space[dst] = span.saturating_sub(start).saturating_sub(max as usize);
                        }
                    }
                }
                Inst::Store {
                    address,
                    src,
                    volatile: false,
                } if space[address] >= usize::from(f.values[src].size) => {
                    stores.insert((f.name.as_str(), at));
                }
                _ => {}
            }
        }
    }
    stores
}

/// Propagate the intersection of *all* private call sites in caller-first
/// order. A missing call site (unreachable code or exhausted CFG budget)
/// leaves its callee pending, so no partial set of callers can justify it.
/// Contextual clobber summaries never publish their own access proofs.
fn propagate(
    mut summaries: CallSummaries<'_>,
    windows: &AccessBounds<'_>,
    mut observe: impl FnMut(usize, &Context<'_>, &State, usize, &Inst),
) -> Vec<Option<Plan>> {
    let program = summaries.program;
    let frames = summaries.frames;
    let names = summaries.names.clone();
    let mut pending = vec![0usize; frames.len()];
    for inst in program.functions.iter().flat_map(|f| &f.instructions) {
        if let Inst::Call { function, .. } = inst {
            if let Some(&callee) = names.get(function.as_str()) {
                pending[callee] += 1;
            }
        }
    }
    let mut ready: Vec<_> = (0..frames.len()).filter(|&id| pending[id] == 0).collect();
    let mut inputs: Vec<Option<Vec<Option<Window>>>> = vec![None; frames.len()];
    let mut result: Vec<_> = frames.iter().map(|_| None).collect();
    while let Some(id) = ready.pop() {
        let function = &program.functions[id];
        let mut args = inputs[id]
            .take()
            .unwrap_or_else(|| vec![None; function.params.len()]);
        // A rewritten induction can defeat local range propagation. The
        // arguments still have the original all-callers guarantee. Keep
        // the same eligibility, clobber and per-dereference checks below.
        let known = windows.program.parameters.get(&function.name);
        for (i, (arg, eligible)) in args.iter_mut().zip(&summaries.eligible[id]).enumerate() {
            if !eligible {
                *arg = None;
            } else if arg.is_none() {
                *arg = known.and_then(|args| args.get(i)).copied().flatten();
            }
        }
        let escaped = crate::c99::opt::escaping_locals(function).0;
        let tracked: Vec<_> = function
            .locals
            .iter()
            .enumerate()
            .map(|(i, local)| {
                local.size == 2
                    && !local.volatile
                    && !escaped.contains(&i)
                    && !function.params.contains(&i)
            })
            .collect();
        let context = Context {
            program,
            function,
            frame: &frames[id],
            inputs: &args,
            tracked_locals: &tracked,
            advances: windows.advances.get(&function.name),
        };
        let plan = function_plan(context, &mut summaries, |context, state, at, inst| {
            observe(id, context, state, at, inst);
            let Inst::Call { function, args, .. } = inst else {
                return;
            };
            let Some(&callee) = names.get(function.as_str()) else {
                return;
            };
            if args.len() != program.functions[callee].params.len() {
                return;
            }
            let actual = args.iter().map(|&arg| context.value(state, arg));
            if let Some(previous) = &mut inputs[callee] {
                for (window, next) in previous.iter_mut().zip(actual) {
                    *window = window.zip(next).map(|(a, b)| a.union(b));
                }
            } else {
                inputs[callee] = Some(actual.collect());
            }
            pending[callee] -= 1;
            if pending[callee] == 0 {
                ready.push(callee);
            }
        });
        result[id] = Some(plan);
    }
    result
}

/// Only a complete object window can justify deferring an address or a
/// load. Never use the weaker BSS placement fact in this analysis.
pub(super) fn plans(
    program: &Program,
    frames: &[Frame],
    windows: &AccessBounds<'_>,
) -> Vec<AccessPlan> {
    let mut result: Vec<_> = frames.iter().map(|_| AccessPlan::default()).collect();
    let effects = propagate(
        call_summaries(program, frames),
        windows,
        |id, context, state, at, _| {
            if let Some(window) = context.indexed_window(state, at) {
                result[id].indexed.insert(at, window);
            }
        },
    );
    for ((plan, effect), function) in result.iter_mut().zip(effects).zip(&program.functions) {
        // Unreachable call sites can leave an entire callee unvisited.
        plan.stores = effect.map_or_else(|| vec![false; function.instructions.len()], |p| p.stores);
    }
    result
}

pub(super) fn bounded_accesses(
    program: &Program,
    frames: &[Frame],
    windows: &AccessBounds<'_>,
) -> Vec<BTreeSet<ValueId>> {
    let mut summaries = call_summaries(program, frames);
    summaries.bss_stores = fixed_bss_stores(program, frames);
    // A single address may be used repeatedly. Every dereference must
    // fit its entire width, even when an earlier use was narrower.
    let mut remaining = vec![BTreeMap::<ValueId, usize>::new(); frames.len()];
    for (counts, f) in remaining.iter_mut().zip(&program.functions) {
        for inst in &f.instructions {
            if let Inst::Load { address, .. } | Inst::Store { address, .. } = *inst {
                *counts.entry(address).or_default() += 1;
            }
        }
    }
    propagate(summaries, windows, |id, context, state, _, inst| {
        if let Some(address) = context.bounded_access(state, inst) {
            *remaining[id].get_mut(&address).unwrap() -= 1;
        }
    });
    remaining
        .into_iter()
        .map(|counts| {
            counts
                .into_iter()
                .filter_map(|(id, n)| (n == 0).then_some(id))
                .collect()
        })
        .collect()
}

#[cfg(test)]
pub(super) fn test_plans(program: &Program, frames: &[Frame]) -> Vec<AccessPlan> {
    plans(
        program,
        frames,
        &AccessBounds {
            program: &ProgramBounds::analyze(program, &mut ProofCache::default()),
            advances: &Default::default(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(body: &str, calls: &str) -> Program {
        let source = format!(
            r#"
#include <cc8b.h>
uint8_t data[64], other[64];
static void touch(uint8_t *p, uint8_t n) {{
    if(n == 99u) p[0] = n;
    {body}
}}
void entry(uint8_t n, uint8_t *unknown) {{ {calls} }}
"#
        );
        crate::c99::compile(&source, &[], &["entry".into()], true).unwrap()
    }
    fn flags(program: &Program) -> Vec<bool> {
        let frames = super::super::frames(program).unwrap();
        let index = program
            .functions
            .iter()
            .position(|f| f.name == "touch")
            .unwrap();
        let all = test_plans(program, &frames);
        program.functions[index]
            .instructions
            .iter()
            .zip(&all[index].stores)
            .filter_map(|(inst, flag)| matches!(inst, Inst::Store { .. }).then_some(*flag))
            .collect()
    }

    #[test]
    fn isolated_frames_need_every_callee_read_to_be_bounded() {
        for (source, safe) in [
            ("p[7]", true),
            ("p[8]", false),
            ("*(const uint8_t *)0x4200u", false),
            ("*(const volatile uint8_t *)p", false),
        ] {
            let program = compile(
                &format!("other[0] = {source};"),
                "touch(data, n); touch(data + 56, n);",
            );
            let graph = call_graph(&program).unwrap();
            let mut frames = super::super::frames(&program).unwrap();
            let mut proofs = ProofCache::default();
            assert!(proofs.bounded_writes(&program).contains("entry"));
            let bounds = ProgramBounds::analyze(&program, &mut proofs);
            assert!(bounds.confined.contains("entry"));
            bounds.mark_frames(&program, &graph, &mut frames);
            for (f, frame) in program.functions.iter().zip(frames) {
                assert_eq!(frame.isolated, safe, "{} with {source}", f.name);
            }
        }
    }

    fn bounded_offsets(program: &Program, name: &str) -> Vec<u16> {
        let frames = super::super::frames(program).unwrap();
        let id = program
            .functions
            .iter()
            .position(|f| f.name == name)
            .unwrap();
        bounded_accesses(
            program,
            &frames,
            &AccessBounds {
                program: &ProgramBounds::analyze(program, &mut ProofCache::default()),
                advances: &Default::default(),
            },
        )[id]
            .iter()
            .map(|&address| match frames[id].known[address] {
                Some(Known::Offset(_, offset)) => offset,
                _ => 0,
            })
            .collect()
    }

    #[test]
    fn argument_windows_intersect_objects_and_reject_unknown_callers() {
        let mut proofs = ProofCache::default();
        for (calls, expected) in [
            (
                "touch(data + 10u,n); touch(other + 59u,n);",
                Some(Window {
                    before: 10,
                    after: 5,
                }),
            ),
            ("touch(data + 10u,n); touch(unknown,n);", None),
            ("touch(data + 10u,n); touch(other + 64u,n);", None),
        ] {
            let mut p = compile("p[1] = n;", calls);
            let window = |proofs: &mut ProofCache, p: &Program| {
                proofs
                    .parameter_windows(p)
                    .get("touch")
                    .and_then(|args| args[0])
            };
            assert_eq!(window(&mut proofs, &p), expected, "{calls}");
            p.roots.push("touch".into());
            assert_eq!(window(&mut proofs, &p), None);
        }
    }

    #[test]
    fn bounded_fields_need_a_complete_window_at_every_call() {
        let body = "p[1]=n; *(uint16_t *)(p+2u)=(uint16_t)p[4];";
        for (calls, expected) in [
            ("touch(data,n);touch(other+59u,n);", vec![1, 2, 4]),
            ("touch(data,n);touch(other+60u,n);", vec![1, 2]),
            ("touch(data,n);touch(other+61u,n);", vec![1]),
            ("touch(data,n);touch(unknown,n);", vec![]),
            ("touch(data,n);touch(data-1u,n);", vec![]),
            ("touch(data,n);touch(data+65535u,n);", vec![]),
        ] {
            let program = compile(body, calls);
            let mut offsets = bounded_offsets(&program, "touch");
            offsets.sort_unstable();
            assert_eq!(offsets, expected, "{calls}");
        }
        let mut program = compile(body, "touch(data,n);touch(other,n);");
        program.roots.push("touch".into());
        assert!(bounded_offsets(&program, "touch").is_empty());
    }

    #[test]
    fn byte_read_at_zero_needs_a_live_window_from_every_caller() {
        for (second, fits) in [
            ("other + 63u", true),
            ("other + 64u", false),
            ("unknown", false),
            ("(uint8_t *)0x8000u", false),
        ] {
            let calls = format!("touch(data, n); touch({second}, n);");
            let program = compile("other[0] = *p;", &calls);
            assert_eq!(
                bounded_offsets(&program, "touch").contains(&0),
                fits,
                "{second}"
            );
        }
    }

    #[test]
    fn zero_displacement_still_needs_room_for_all_bytes() {
        for (offset, fits) in [(62, true), (63, false)] {
            let program = compile(
                "*(uint16_t *)p=n;",
                &format!("touch(data,n);touch(other+{offset}u,n);"),
            );
            assert_eq!(bounded_offsets(&program, "touch").contains(&0), fits);
        }
    }

    #[test]
    fn private_helpers_intersect_dynamic_local_windows_after_clobbers() {
        let helpers = "static void leaf(uint8_t *q, uint8_t n) { q[3] = n; }";
        for (effect, fits) in [
            ("", true),
            ("if(n) q = other + 60u;", true),
            ("if(n) q = other + 61u;", false),
            ("if(n) q = (uint8_t *)0xffffu;", false),
            ("*((uint8_t *)&q) = n;", false),
            ("if(n) *((uint8_t *)0x8000u) = n;", false),
            ("if(n) leaf((uint8_t *)0x8000u, n);", false),
        ] {
            let body = format!("uint8_t *q = p + ((uint16_t)(n & 15u) * 4u); {effect} leaf(q,n);");
            let program = with_helpers(helpers, &body);
            assert_eq!(
                bounded_offsets(&program, "leaf").contains(&3),
                fits,
                "{effect}"
            );
        }
    }

    #[test]
    fn indexed_bss_stores_preserve_only_the_frame_across_calls() {
        // Keep the caller's upper bound unknown. The mask in leaf spans
        // both 64-byte objects, so only the BSS suffix proves isolation.
        for (store, fits) in [
            ("data[n & 127u] = n;", true),
            ("data[n] = n;", false),
            ("other[n & 127u] = n;", false),
            ("data[(n & 127u) + 1u] = n;", false),
            ("data[(n & 127u) - 1u] = n;", false),
            ("*(uint16_t *)(data + (n & 127u)) = n;", false),
            ("*(volatile uint8_t *)(data + (n & 127u)) = n;", false),
        ] {
            let program = with_helpers(
                &format!("static void leaf(uint8_t *q,uint8_t n){{ {store} q[1]=n; }}"),
                "if(n > 0u) leaf(p,n);",
            );
            assert_eq!(
                bounded_offsets(&program, "leaf").contains(&1),
                fits,
                "{store}"
            );
            assert_eq!(
                bounded_offsets(&program, "touch").contains(&3),
                fits,
                "{store}"
            );
            // The separate proof used to defer loads stays object-local.
            assert!(!flags(&program).last().unwrap(), "{store}");
        }
    }

    #[test]
    fn caller_guards_can_establish_an_object_local_store() {
        let program = with_helpers(
            "static void leaf(uint8_t *q,uint8_t n){ data[n] = n; q[1]=n; }",
            "if(n < 64u) leaf(p,n);",
        );
        assert!(bounded_offsets(&program, "leaf").contains(&1));
        assert!(bounded_offsets(&program, "touch").contains(&3));
        assert!(*flags(&program).last().unwrap());
        let frames = super::super::frames(&program).unwrap();
        assert!(fixed_bss_stores(&program, &frames).is_empty());
    }

    #[test]
    fn only_fixed_bss_contributes_to_the_guaranteed_span() {
        let original = with_helpers(
            "static void leaf(uint8_t n){ data[n & 127u] = n; }",
            "leaf(n);",
        );
        let mut frames = super::super::frames(&original).unwrap();
        assert_eq!(fixed_bss_stores(&original, &frames).len(), 1);
        for id in [0, 1] {
            for placement in ["optional", "initialized", "readonly", "relocated", "short"] {
                let mut program = original.clone();
                let object = &mut program.objects[id];
                match placement {
                    "optional" => object.placement = ObjectPlacement::ZeroPage,
                    "initialized" => object.data[0] = 1,
                    "readonly" => object.read_only = true,
                    "relocated" => object.relocations.push(Relocation {
                        offset: 0,
                        symbol: "data".into(),
                        addend: 0,
                    }),
                    _ => object.data.truncate(63),
                }
                let layout = super::super::frames(&program).unwrap();
                assert!(
                    fixed_bss_stores(&program, &layout).is_empty(),
                    "{id} {placement}"
                );
            }
        }
        for frame in &mut frames {
            frame.operand_maxima.clear();
        }
        assert!(fixed_bss_stores(&original, &frames).is_empty());
    }

    #[test]
    fn repeated_field_must_fit_the_widest_dereference() {
        for (offset, fits) in [(61, true), (62, false)] {
            let mut program = compile(
                "p[1]=n;",
                &format!("touch(data,n);touch(other+{offset}u,n);"),
            );
            let id = program
                .functions
                .iter()
                .position(|f| f.name == "touch")
                .unwrap();
            let frames = super::super::frames(&program).unwrap();
            let f = &mut program.functions[id];
            let (at, address) = f
                .instructions
                .iter()
                .enumerate()
                .find_map(|(at, inst)| {
                    let Inst::Store { address, .. } = *inst else {
                        return None;
                    };
                    matches!(frames[id].known[address], Some(Known::Offset(_, 1)))
                        .then_some((at, address))
                })
                .unwrap();
            // Reuse the exact IR address for a word load and a byte store.
            let dst = f.values.len();
            f.values.push(ValueType::WORD);
            f.instructions.insert(
                at,
                Inst::Load {
                    dst,
                    address,
                    volatile: false,
                },
            );
            let frames = super::super::frames(&program).unwrap();
            assert!(matches!(
                frames[id].known[address],
                Some(Known::Offset(_, 1))
            ));
            assert_eq!(
                bounded_accesses(
                    &program,
                    &frames,
                    &AccessBounds {
                        program: &ProgramBounds::analyze(&program, &mut ProofCache::default()),
                        advances: &Default::default()
                    }
                )[id]
                    .contains(&address),
                fits
            );
        }
    }

    #[test]
    fn computed_result_alone_cannot_authorize_a_wrapped_base() {
        let program = compile("p[1]=n;", "touch(data,n);touch(other,n);");
        let id = program
            .functions
            .iter()
            .position(|f| f.name == "touch")
            .unwrap();
        let frames = super::super::frames(&program).unwrap();
        let f = &program.functions[id];
        let (inst, address, base) = f
            .instructions
            .iter()
            .find_map(|inst| {
                let Inst::Store { address, .. } = *inst else {
                    return None;
                };
                let Some(Known::Offset(base, 1)) = frames[id].known[address] else {
                    return None;
                };
                Some((inst, address, base))
            })
            .unwrap();
        let context = Context {
            program: &program,
            function: f,
            frame: &frames[id],
            inputs: &[],
            tracked_locals: &[],
            advances: None,
        };
        let mut state = State {
            parameters: vec![],
            values: vec![None; f.values.len()],
        };
        state.values[address] = Some(Window {
            before: 1,
            after: 63,
        });
        assert_eq!(context.bounded_access(&state, inst), None);
        state.values[base] = Some(Window {
            before: 63,
            after: 1,
        });
        assert_eq!(context.bounded_access(&state, inst), None);
        state.values[base] = Some(Window {
            before: 0,
            after: 64,
        });
        assert_eq!(context.bounded_access(&state, inst), Some(address));
    }

    #[test]
    fn bounded_fields_reject_clobbers_at_joins_and_loop_backedges() {
        for effect in [
            "*((uint8_t *)0x8000u)=n;",
            "if(n!=0u) *((uint8_t *)0x8000u)=n;",
            "while(n!=0u){*((uint8_t *)0x8000u)=n;--n;}",
            "(void)*((volatile uint8_t *)p);",
        ] {
            let body = format!("p[1]=n;{effect}p[2]=p[3];");
            let program = compile(&body, "touch(data,n);touch(other,n);");
            assert_eq!(bounded_offsets(&program, "touch"), [1], "{effect}");
        }
    }

    fn with_helpers(helpers: &str, body: &str) -> Program {
        let mut program = crate::c99::compile(
            &format!(
                r#"
#include <cc8b.h>
uint8_t data[64], other[64];
{helpers}
static void touch(uint8_t *p, uint8_t n) {{
    p[0]=n;
    {body}
    p[2]=n;
    p[3]=n;
}}
void entry(uint8_t n) {{ touch(data,n); touch(other,n); }}
"#
            ),
            &[],
            &["entry".into()],
            false,
        )
        .unwrap();
        // Keep real call boundaries while folding the raw frontend's constant
        // byte-index scaling. Whole-program optimization would inline these
        // deliberately tiny helpers and stop exercising call summaries.
        for id in 0..program.functions.len() {
            let known = known_values(&program.functions[id], &program);
            for inst in &mut program.functions[id].instructions {
                if let Inst::Binary {
                    dst,
                    op: Binary::Mul,
                    lhs,
                    rhs,
                } = inst
                {
                    if let (Some(Known::Constant(a)), Some(Known::Constant(b))) =
                        (&known[*lhs], &known[*rhs])
                    {
                        *inst = Inst::Const {
                            dst: *dst,
                            value: a.wrapping_mul(*b) & 65535,
                        };
                    }
                }
            }
        }
        program
    }

    fn summary_frames(program: &Program) -> Vec<Frame> {
        // Test the summary's independent recursion rejection without invoking
        // the native ABI's earlier recursive-layout rejection.
        program
            .functions
            .iter()
            .map(|f| frame(f, program).unwrap())
            .collect()
    }

    #[test]
    fn contextual_calls_preserve_only_global_windows_not_global_identity() {
        let helpers = r#"
static void leaf(uint8_t *p,uint8_t *q,uint8_t n) {
    uint16_t local=(uint16_t)n+1u;
    p[0]=(uint8_t)local;
    q[1]=(uint8_t)(q[0]+p[0]);
}
static void middle(uint8_t *p,uint8_t n) { leaf(p,p,n); }
"#;
        for body in [
            "middle(p,n);",
            "while(n!=0u){middle(p,n);p[1]=n;--n;}",
            "if(n!=0u)middle(p,n);else leaf(other,p,n);",
            "leaf(p,p+1u,n);leaf(other,p,n);",
        ] {
            let program = with_helpers(helpers, body);
            let found = flags(&program);
            assert_eq!(&found[found.len() - 2..], &[true, true], "{body}");
        }
        // Public/address-taken bodies with fixed destinations need no pointer
        // facts at all. Their exact defined bodies can still be summarized.
        let program = with_helpers("void leaf(void){data[0]=7u;}", "leaf();");
        assert!(flags(&program).last().unwrap());
    }

    #[test]
    fn contextual_calls_check_every_actual_window_and_complete_store_width() {
        for (declaration, offset, fits) in [
            ("p[1]=n;", 62, true),
            ("p[1]=n;", 63, false),
            ("*(uint16_t *)p=n;", 62, true),
            ("*(uint16_t *)p=n;", 63, false),
            ("*(uint32_t *)p=n;", 60, true),
            ("*(uint32_t *)p=n;", 61, false),
            ("p[65535u]=n;", 0, false),
        ] {
            let program = with_helpers(
                &format!("static void leaf(uint8_t *p,uint8_t n){{{declaration}}}"),
                &format!("leaf(p+{offset}u,n);"),
            );
            assert_eq!(
                *flags(&program).last().unwrap(),
                fits,
                "{declaration} + {offset}"
            );
        }
        for body in [
            "leaf(data,n);leaf((uint8_t *)0x8000u,n);",
            "leaf(data,n);if(n!=0u)leaf((uint8_t *)0x8000u,n);",
            "leaf(data,n);uint8_t local[4];leaf(local,n);",
            "leaf(data,n);leaf(data+64u,n);",
            "leaf(data,n);leaf(data-1u,n);",
            "leaf(data,n);leaf(data+65535u,n);",
        ] {
            let program = with_helpers("static void leaf(uint8_t *p,uint8_t n){p[0]=n;}", body);
            assert!(!flags(&program).last().unwrap(), "{body}");
        }
    }

    #[test]
    fn transitive_unknown_volatile_mutable_and_escaped_effects_fail_closed() {
        for effect in [
            "*((uint8_t *)0x8000u)=n;",
            "*((volatile uint8_t *)p)=n;",
            "(void)*((volatile uint8_t *)p);",
            "if(n!=0u)*((uint8_t *)0x8000u)=n;",
            "while(n!=0u){*((uint8_t *)0x8000u)=n;--n;}",
            "p+=n;p[0]=n;",
            "uint8_t **alias=&p;*alias=other;p[0]=n;",
        ] {
            let program = with_helpers(
                &format!(
                    r#"
static void leaf(uint8_t *p,uint8_t n){{{effect}}}
static void middle(uint8_t *p,uint8_t n){{leaf(p,n);}}
"#
                ),
                "if(n!=0u)middle(p,n);",
            );
            assert!(!flags(&program).last().unwrap(), "{effect}");
        }
        let mut program = with_helpers(
            "static void leaf(uint8_t *p,uint8_t n){p[0]=n;}",
            "leaf(p,n);",
        );
        program.objects[0].relocations.push(Relocation {
            offset: 0,
            symbol: "leaf".into(),
            addend: 0,
        });
        assert!(!flags(&program).last().unwrap());

        let program = with_helpers(
            "static uint8_t *leaf(uint8_t n){data[0]=n;return data;}",
            "uint8_t *q=leaf(n);q[0]=n;",
        );
        assert!(
            !flags(&program).last().unwrap(),
            "returned pointer is not a summary fact"
        );
        let program = with_helpers("static void leaf(uint8_t **p){*p=other;}", "leaf(&p);");
        assert!(
            !flags(&program).last().unwrap(),
            "caller parameter storage escapes"
        );

        // A value temporary is also part of the active caller's frame. Passing
        // its address must not acquire the window of the pointer stored there.
        let mut program = with_helpers(
            "static void leaf(uint8_t *p,uint8_t n){p[0]=n;}",
            "leaf(p,n);",
        );
        let touch = program
            .functions
            .iter_mut()
            .find(|f| f.name == "touch")
            .unwrap();
        let at = touch
            .instructions
            .iter()
            .position(|inst| matches!(inst, Inst::Call { .. }))
            .unwrap();
        let Inst::Call { args, .. } = &mut touch.instructions[at] else {
            unreachable!()
        };
        let value = args[0];
        let address = touch.values.len();
        args[0] = address;
        touch.values.push(ValueType::WORD);
        touch.instructions.insert(
            at,
            Inst::Address {
                dst: address,
                address: Address::Value(value),
            },
        );
        assert!(
            !flags(&program).last().unwrap(),
            "caller value storage escapes"
        );
    }

    #[test]
    fn summaries_reject_unknown_functions_recursion_and_exhausted_budgets() {
        let program = with_helpers("static void leaf(void){}", "leaf();");
        let frames = summary_frames(&program);
        let mut summaries = call_summaries(&program, &frames);
        assert!(summaries.preserves("leaf", vec![]));
        assert!(!summaries.preserves("external", vec![]));
        summaries.cache.clear();
        for id in 0..4096 {
            summaries.cache.insert((id + 100, vec![]), false);
        }
        assert!(!summaries.preserves("leaf", vec![]));

        for body in ["leaf(p,n);", "if(n!=0u)leaf(p,(uint8_t)(n-1u));"] {
            let program = with_helpers(
                &format!("static void leaf(uint8_t *p,uint8_t n){{{body}}}"),
                "leaf(p,n);",
            );
            let frames = summary_frames(&program);
            let mut summaries = call_summaries(&program, &frames);
            assert!(!summaries.preserves(
                "leaf",
                vec![
                    Some(Window {
                        before: 0,
                        after: 64
                    }),
                    None
                ]
            ));
        }
        let mut helpers = String::new();
        for id in (0..34).rev() {
            let body = if id == 33 {
                String::new()
            } else {
                format!("leaf{}();", id + 1)
            };
            helpers.push_str(&format!("static void leaf{id}(void){{{body}}}\n"));
        }
        let program = with_helpers(&helpers, "leaf0();");
        let frames = summary_frames(&program);
        let mut summaries = call_summaries(&program, &frames);
        assert!(!summaries.preserves("leaf0", vec![]));
        assert!(summaries.preserves("leaf33", vec![]));
    }

    #[test]
    fn scaled_global_windows_cover_the_complete_product_and_store_width() {
        for expression in ["(uint16_t)n * 2u", "(uint16_t)n << 1", "2u * (uint16_t)n"] {
            for (extent, expected) in [(535, false), (536, true)] {
                let source = format!(
                    "#include <stdint.h>\nuint8_t data[{extent}];\n\
                     void entry(uint8_t n){{ data[24u + ({expression}) + 1u]=n; }}"
                );
                let program = crate::c99::compile(&source, &[], &["entry".into()], true).unwrap();
                let frames = super::super::frames(&program).unwrap();
                let stores = test_plans(&program, &frames);
                assert_eq!(
                    stores[0].stores.iter().any(|&safe| safe),
                    expected,
                    "{source}"
                );
            }
        }
        let window = Window {
            before: 4,
            after: 512,
        };
        assert_eq!(
            window.displaced(510, false),
            Some(Window {
                before: 4,
                after: 2
            })
        );
        assert_eq!(
            window.displaced(4, true),
            Some(Window {
                before: 0,
                after: 512
            })
        );
        assert_eq!(window.displaced(5, true), None);
        assert_eq!(window.displaced(65535, false), None);
    }

    #[test]
    fn dynamic_products_need_bounded_factors_and_no_negative_or_wrapping_offset() {
        for (index, expected) in [
            ("(uint16_t)(n & 15u) * (uint16_t)(m & 15u)", true),
            ("(uint16_t)n * (uint16_t)m", false),
            ("(uint16_t)(int8_t)n * 2u", false),
            ("(uint16_t)(n * 32768u)", false),
        ] {
            let source = format!(
                "#include <stdint.h>\nuint8_t data[226];\n\
                 void entry(uint8_t n,uint8_t m){{ data[{index}]=n; }}"
            );
            let program = crate::c99::compile(&source, &[], &["entry".into()], true).unwrap();
            let frames = super::super::frames(&program).unwrap();
            let stores = test_plans(&program, &frames);
            assert_eq!(
                stores[0].stores.iter().any(|&safe| safe),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn every_call_must_supply_a_bounded_global_window() {
        let body = "p[1]=1u; p[2]=2u; p[3]=3u;";
        for calls in [
            "touch(data,n);touch(data+20u,n);",
            "touch(data,n);touch(other,n);",
        ] {
            assert!(flags(&compile(body, calls)).iter().filter(|&&v| v).count() >= 4);
        }
        for calls in [
            "touch(data,n);touch(unknown,n);",
            "touch(data,n);touch((uint8_t *)0x8000u,n);",
            "uint8_t local[64];touch(data,n);touch(local,n);",
            "touch(data,n);touch(data+64u,n);",
            "touch(data,n);touch(data-1u,n);",
            "touch(data,n);touch(data+65535u,n);",
        ] {
            assert!(flags(&compile(body, calls)).iter().all(|&v| !v), "{calls}");
        }
        let boundary = flags(&compile(body, "touch(data,n);touch(data+63u,n);"));
        assert_eq!(
            boundary.iter().filter(|&&v| v).count(),
            1,
            "only p[0] fits every call site's complete extent"
        );
    }

    #[test]
    fn public_and_address_escaped_functions_do_not_get_private_parameter_facts() {
        for mode in 0..3 {
            let mut program = compile("p[1]=1u;p[2]=2u;", "touch(data,n);touch(other,n);");
            match mode {
                0 => program.roots.push("touch".into()),
                1 => program.objects[0].relocations.push(Relocation {
                    offset: 0,
                    symbol: "touch".into(),
                    addend: 0,
                }),
                2 => {
                    let f = program
                        .functions
                        .iter_mut()
                        .find(|f| f.name == "entry")
                        .unwrap();
                    let dst = f.values.len();
                    f.values.push(ValueType::WORD);
                    f.instructions.insert(
                        0,
                        Inst::Address {
                            dst,
                            address: Address::Global("touch".into()),
                        },
                    );
                }
                _ => unreachable!(),
            }
            assert!(flags(&program).iter().all(|&v| !v), "mode{mode}");
        }
    }

    #[test]
    fn unknown_effects_kill_provenance_across_straight_lines_joins_and_loops() {
        for effect in [
            "*((uint8_t *)0x8000u)=n;",
            "*((volatile uint8_t *)0x8000u)=n;",
            "(void)*((volatile uint8_t *)0x8000u);",
            "if(n!=0u) *((uint8_t *)0x8000u)=n;",
            "while(n!=0u){*((uint8_t *)0x8000u)=n;--n;}",
        ] {
            let program = compile(
                &format!("p[1]=1u;{effect}p[2]=2u;p[3]=3u;"),
                "touch(data,n);touch(other,n);",
            );
            let found = flags(&program);
            assert!(
                found.iter().any(|&v| v),
                "earlier safe stores survive: {effect}"
            );
            assert_eq!(&found[found.len() - 2..], &[false, false], "{effect}");
        }
        let mut program = compile("p[1]=1u;p[2]=2u;", "touch(data,n);touch(other,n);");
        let f = program
            .functions
            .iter_mut()
            .find(|f| f.name == "touch")
            .unwrap();
        let at = f
            .instructions
            .iter()
            .rposition(|i| matches!(i, Inst::Store { .. }))
            .unwrap();
        f.instructions.insert(
            at,
            Inst::Call {
                dst: None,
                function: "unknown_effect".into(),
                args: vec![],
            },
        );
        program.functions.push(Function {
            name: "unknown_effect".into(),
            params: vec![],
            return_type: None,
            locals: vec![],
            values: vec![ValueType::WORD, ValueType::BYTE],
            instructions: vec![
                Inst::Const {
                    dst: 0,
                    value: 0x8000,
                },
                Inst::Load {
                    dst: 1,
                    address: 0,
                    volatile: true,
                },
                Inst::Return(None),
            ],
        });
        assert!(!flags(&program).last().unwrap());
    }

    #[test]
    fn mutable_or_escaping_parameters_and_wrapped_extents_fail_closed() {
        for body in [
            "p+=n;p[1]=1u;p[2]=2u;",
            "uint8_t **alias=&p;*alias=(uint8_t *)0x8000u;p[1]=1u;p[2]=2u;",
            "p[65535u]=1u;",
            "*((uint16_t *)(p+63u))=1u;",
        ] {
            let found = flags(&compile(body, "touch(data,n);touch(other,n);"));
            assert!(!found.last().unwrap(), "{body}");
        }
        let mut program = compile("p[1]=1u;p[2]=2u;", "touch(data,n);touch(other,n);");
        let f = program
            .functions
            .iter_mut()
            .find(|f| f.name == "touch")
            .unwrap();
        f.locals[f.params[0]].volatile = true;
        assert!(flags(&program).iter().all(|&v| !v));
    }
}
