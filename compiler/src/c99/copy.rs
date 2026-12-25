//! Object bounds for native selection and optional scalar copy coalescing.
//!
//! The bounds proof is shared. Each target decides whether to use the
//! copy plans and which instruction or calling convention implements one.
//!
//! The proof is deliberately local: source addresses share a readonly global
//! base, every destination is within a proved mutable object, and addresses
//! advance by exactly the scalar width. Only nonvolatile load/store pairs with
//! no other memory effects between them qualify. In particular, byte index
//! addition is linear only when known bits/ranges prove it cannot wrap.
//!
//! Private, immutable parameters may inherit facts from *all* direct callers.
//! Roots, escaped functions, unknown callers/arguments, mutable parameters and
//! volatile parameters never acquire those facts. Only proved in-object
//! readonly reads permit aggregate snapshots.
//! Otherwise byte copies retain their forward read/write order with one LDIR,
//! including when explicit 16-bit arithmetic wraps into overlapping memory.
mod induction;
mod packed;
mod pointers;
pub(crate) mod relative;
use crate::c99::{ir::*, verify};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Bounds {
    /// Inclusive byte offsets within each possible global object.
    objects: BTreeMap<String, (u32, u32)>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fact {
    min: u32,
    max: u32,
    zero: u32,
    constant: Option<u32>,
    bounds: Option<Bounds>,
}
fn mask(size: u16) -> u32 {
    match size {
        1 => 255,
        2 => 65535,
        _ => u32::MAX,
    }
}
/// Tightest unsigned upper bound <= `max` that satisfies all known `zero` bits.
/// Unlike `max & !zero`, clearing a forbidden high bit allows every lower bit
/// not in `zero` to be 1 (e.g. `max = 8, zero = 8` yields `7`, not `0`).
fn tighten_max_with_zero(max: u32, zero: u32) -> u32 {
    let bad = max & zero;
    if bad == 0 {
        return max;
    }
    let top = 31 - bad.leading_zeros();
    let below = (1u32 << top) - 1;
    let prefix = max & !((1u32 << top) | below);
    (prefix | below) & !zero
}
impl Fact {
    fn unknown(size: u16) -> Self {
        Self {
            min: 0,
            max: mask(size),
            zero: 0,
            constant: None,
            bounds: None,
        }
    }
    fn constant(value: u32, size: u16) -> Self {
        let value = value & mask(size);
        Self {
            min: value,
            max: value,
            zero: !value & mask(size),
            constant: Some(value),
            bounds: None,
        }
    }
    fn join(&mut self, other: &Self) {
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
        self.zero &= other.zero;
        if self.constant != other.constant {
            self.constant = None;
        }
        if let (Some(a), Some(b)) = (&mut self.bounds, &other.bounds) {
            for (name, &(low, high)) in &b.objects {
                a.objects
                    .entry(name.clone())
                    .and_modify(|r| {
                        r.0 = r.0.min(low);
                        r.1 = r.1.max(high);
                    })
                    .or_insert((low, high));
            }
        } else {
            self.bounds = None;
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Base {
    Global(String),
    Local(usize),
    Token(usize),
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Affine {
    base: Base,
    index: Option<usize>,
    offset: i64,
}
#[derive(Clone, Debug)]
struct Value {
    fact: Fact,
    affine: Affine,
}
impl Value {
    fn unknown(size: u16, token: usize) -> Self {
        Self {
            fact: Fact::unknown(size),
            affine: Affine {
                base: Base::Token(token),
                index: None,
                offset: 0,
            },
        }
    }
}

struct LocalAccesses {
    immutable: Vec<bool>,
    fields: bool,
    slots: Vec<Option<(LocalId, u16)>>,
}

/// A parameter's initial value is reliable only if none of its addresses can
/// escape or be written. Counting definitions also rejects mutable IR aliases.
/// A neighboring local can overwrite a parameter through a published
/// pointer or an overwide access. Index every local address once and
/// check each use once, independently of the number of locals. On success
/// the bit for a slot says whether all reads use its entire immutable value.
fn local_accesses(
    f: &Function,
    definitions: &[usize],
    escaped: &BTreeSet<usize>,
) -> Option<LocalAccesses> {
    let mut immutable: Vec<_> = f.locals.iter().map(|local| !local.volatile).collect();
    let mut fields = false;
    if f.locals.is_empty() {
        return Some(LocalAccesses {
            immutable,
            fields,
            slots: Vec::new(),
        });
    }
    let mut slots = vec![None; f.values.len()];
    for (at, inst) in f.instructions.iter().enumerate() {
        if let Inst::Address {
            dst,
            address: Address::Local(id),
        } = *inst
        {
            if definitions[dst] != 1 || escaped.contains(&dst) {
                return None;
            }
            slots[dst] = Some((id, f.locals[id].size));
        } else if let Inst::Binary {
            op: Binary::Add,
            dst,
            lhs,
            rhs,
        } = *inst
        {
            let Some((id, remaining)) = slots[lhs] else {
                continue;
            };
            // Keep a constant field within its original local. Both the
            // address and the displacement must be immutable snapshots.
            // The second walk checks every use of the derived pointer.
            let Inst::Const { dst: offset, value } = f.instructions[at.checked_sub(1)?] else {
                return None;
            };
            if offset != rhs
                || [dst, rhs]
                    .iter()
                    .any(|&v| definitions[v] != 1 || escaped.contains(&v) || f.values[v].size != 2)
                || f.values[lhs].size != 2
            {
                return None;
            }
            let left = remaining.checked_sub(u16::try_from(value).ok()?)?;
            if left == 0 {
                return None;
            }
            slots[dst] = Some((id, left));
            immutable[id] = false;
            fields = true;
        }
    }
    for inst in &f.instructions {
        match *inst {
            Inst::Load {
                dst,
                address,
                volatile,
            } => {
                if let Some((id, remaining)) = slots[address] {
                    if f.values[dst].size > remaining {
                        return None;
                    }
                    immutable[id] &= !volatile && f.values[dst].size == f.locals[id].size;
                }
            }
            Inst::Store { address, src, .. } => {
                if slots[src].is_some() {
                    return None;
                }
                if let Some((id, remaining)) = slots[address] {
                    if f.values[src].size > remaining {
                        return None;
                    }
                    immutable[id] = false;
                }
            }
            Inst::Binary {
                op: Binary::Add,
                dst,
                ..
            } if slots[dst].is_some() => {}
            _ if verify::uses(inst).iter().any(|&v| slots[v].is_some()) => return None,
            _ => {}
        }
    }
    Some(LocalAccesses {
        immutable,
        fields,
        slots,
    })
}

// Rewriters that match direct addresses cannot substitute an arbitrary
// field. Keep their original precondition even when isolation is known.
fn direct_parameters(
    f: &Function,
    definitions: &[usize],
    escaped: &BTreeSet<usize>,
) -> Option<Vec<bool>> {
    let access = local_accesses(f, definitions, escaped)?;
    (!access.fields).then_some(access.immutable)
}

pub(crate) fn isolated_locals(f: &Function) -> bool {
    let (definitions, escaped) = metadata(f);
    escaped.is_empty() && local_accesses(f, &definitions, &escaped).is_some()
}

/// Only direct in-bounds accesses to locals. An address-taken IR
/// snapshot could alias another byte of the active frame.
pub(crate) fn direct_locals(f: &Function) -> bool {
    let (definitions, escaped) = metadata(f);
    escaped.is_empty() && direct_parameters(f, &definitions, &escaped).is_some()
}

/// A straight-line constructor can write its fields into the assignment
/// destination. Only ordinary reads of other private locals can separate
/// the stores. Each write must initialize the next bytes exactly once.
pub(super) fn constructed_result(f: &Function) -> Option<LocalId> {
    let [body @ .., Inst::Load {
        dst,
        address,
        volatile: false,
    }, Inst::Return(Some(result))] = f.instructions.as_slice()
    else {
        return None;
    };
    if dst != result || f.values[*dst].size < 2 || f.locals.iter().any(|l| l.volatile) {
        return None;
    }
    let (definitions, escaped) = metadata(f);
    let slots = local_accesses(f, &definitions, &escaped)?.slots;
    let (local, mut left) = slots.get(*address).copied().flatten()?;
    if left != f.locals[local].size || left != f.values[*dst].size || f.params.contains(&local) {
        return None;
    }
    for inst in body {
        match *inst {
            Inst::Load {
                address,
                volatile: false,
                ..
            } if slots[address]?.0 != local => {}
            Inst::Store {
                address,
                src,
                volatile: false,
            } if slots[address]? == (local, left) => {
                left = left.checked_sub(f.values[src].size)?;
            }
            Inst::Address {
                address: Address::Local(_),
                ..
            }
            | Inst::Const { .. }
            | Inst::Cast { .. }
            | Inst::Copy { .. }
            | Inst::Binary { .. }
            | Inst::Unary { .. }
            | Inst::Rotate { .. } => {}
            _ => return None,
        }
    }
    (left == 0).then_some(local)
}

/// Reuse the address index already built to verify the private locals.
/// Field accesses pin their own slots and cannot stand for whole values.
pub(super) fn immutable_words(f: &Function) -> Option<impl Fn(ValueId) -> Option<LocalId>> {
    let (definitions, escaped) = metadata(f);
    if !escaped.is_empty() {
        return None;
    }
    let facts = local_accesses(f, &definitions, &escaped)?;
    Some(move |address| {
        let (local, width) = facts.slots.get(address).copied().flatten()?;
        (width == 2 && facts.immutable[local]).then_some(local)
    })
}

fn metadata(f: &Function) -> (Vec<usize>, BTreeSet<usize>) {
    let mut definitions = vec![0; f.values.len()];
    for i in &f.instructions {
        if let Some(dst) = verify::destination(i) {
            definitions[dst] += 1;
        }
    }
    (definitions, verify::escaped_values(f).into_iter().collect())
}

struct Analysis<'a> {
    // Only used for the write-isolation proof. Indexed affine equality
    // still requires the original independent no-wrap proof.
    operand_maxima: &'a [[Option<u32>; 2]],
    result_bounds: &'a [Option<(u32, u32)>],
    objects: Option<&'a BTreeMap<&'a str, &'a Object>>,
    returns: Option<&'a BTreeMap<String, Fact>>,
    pointers: Option<pointers::Pointers>,
    f: &'a Function,
    values: Vec<Value>,
    parameters: BTreeMap<usize, Fact>,
    escaped_values: bool,
    stable_values: Vec<bool>,
    invariant_values: Vec<bool>,
    dominating_facts: BTreeMap<usize, Fact>,
    open_def_block: BTreeSet<usize>,
    defined: verify::DefinedValues,
}
impl<'a> Analysis<'a> {
    fn new(f: &'a Function, parameters: &[Fact]) -> Self {
        let (definitions, escaped) = metadata(f);
        let immutable = local_accesses(f, &definitions, &escaped);
        Self {
            operand_maxima: &[],
            result_bounds: &[],
            objects: None,
            returns: None,
            pointers: None,
            f,
            escaped_values: !escaped.is_empty(),
            invariant_values: vec![false; f.values.len()],
            dominating_facts: BTreeMap::new(),
            open_def_block: BTreeSet::new(),
            defined: verify::DefinedValues::analyze(f),
            stable_values: definitions
                .iter()
                .enumerate()
                .map(|(v, &n)| n == 1 && !escaped.contains(&v))
                .collect(),
            values: f
                .values
                .iter()
                .enumerate()
                .map(|(n, t)| Value::unknown(t.size, n))
                .collect(),
            parameters: f
                .params
                .iter()
                .copied()
                .zip(parameters)
                .filter(|(l, _)| {
                    immutable
                        .as_ref()
                        .is_some_and(|access| access.immutable[*l])
                })
                .map(|(l, fact)| (l, fact.clone()))
                .collect(),
        }
    }
    fn for_writes(
        f: &'a Function,
        parameters: &[Fact],
        bounds: &'a crate::c99::range::UnsignedBounds,
        objects: &'a BTreeMap<&'a str, &'a Object>,
        returns: Option<&'a BTreeMap<String, Fact>>,
    ) -> Self {
        let mut analysis = Self::new(f, parameters);
        analysis.operand_maxima = &bounds.operands;
        analysis.result_bounds = &bounds.results;
        analysis.objects = Some(objects);
        analysis.returns = returns;
        analysis.pointers = pointers::Pointers::new(f);
        analysis
    }
    fn reset(&mut self, at: usize) {
        self.invariant_values.fill(false);
        let count = self.values.len();
        for (n, value) in self.values.iter_mut().enumerate() {
            *value = Value::unknown(self.f.values[n].size, (at + 1) * (count + 1) + n);
        }
    }
    fn step_with_calls(&mut self, at: usize, inst: &Inst, safe_calls: &BTreeSet<String>) {
        let loaded = self
            .pointers
            .as_mut()
            .and_then(|p| p.step(at, self.f, &self.values));
        if matches!(
            inst,
            Inst::Label(_)
                | Inst::Jump(_)
                | Inst::Branch { .. }
                | Inst::Return(_)
                | Inst::Trap { .. }
        ) {
            self.open_def_block.clear();
        }
        let control = matches!(inst, Inst::Label(_) | Inst::Jump(_) | Inst::Branch { .. });
        if control || matches!(inst, Inst::Call { function, .. } if safe_calls.contains(function)) {
            // Decide what survives in place. Cloning every affine recipe
            // and then recreating it at each label is expensive, especially
            // for object windows carrying maps. A call destination still
            // receives its own new definition below.
            let destination = verify::destination(inst);
            let isolated = safe_calls.contains(&self.f.name);
            let base = (at + 1) * (self.values.len() + 1);
            for (id, old) in self.values.iter_mut().enumerate() {
                let stable = self.stable_values[id]
                    && Some(id) != destination
                    && self.defined.contains(at, id);
                // A bounded call preserves every stable snapshot. Across a
                // control edge only invariant recipes keep their identity.
                if stable && (!control || self.invariant_values[id]) {
                    continue;
                }
                self.invariant_values[id] = false;
                let size = self.f.values[id].size;
                let mut fresh = Value::unknown(size, base + id);
                if stable && isolated {
                    // A dominating definition can keep its converged domain
                    // across a loop, but never an iteration-specific token.
                    if let Some(dom) = self.dominating_facts.get(&id) {
                        fresh.fact = dom.clone();
                    } else {
                        fresh.fact.bounds = old.fact.bounds.take();
                        let z = old.fact.zero & mask(size);
                        if z != 0 {
                            fresh.fact.zero |= z;
                            fresh.fact.max = tighten_max_with_zero(fresh.fact.max, z);
                        }
                    }
                }
                *old = fresh;
            }
            self.define(at, inst);
        } else {
            self.step(at, inst);
        }
        if let (Some(bounds), Inst::Load { dst, .. }) = (loaded, inst) {
            self.values[*dst].fact.bounds = Some(bounds.clone());
            if !self.escaped_values && self.stable_values[*dst] {
                if let Some(dom) = self.dominating_facts.get_mut(dst) {
                    dom.bounds = Some(bounds);
                }
            }
        }
        if let Inst::Call {
            dst: Some(dst),
            function,
            ..
        } = inst
        {
            if safe_calls.contains(function) {
                if let Some(fact) = self.returns.and_then(|m| m.get(function)) {
                    if self.f.values[*dst].size <= 4 && fact.max <= mask(self.f.values[*dst].size) {
                        self.values[*dst].fact = fact.clone();
                        if !self.escaped_values && self.stable_values[*dst] {
                            self.dominating_facts.insert(*dst, fact.clone());
                        }
                    }
                }
            }
        }
    }
    fn step(&mut self, at: usize, inst: &Inst) {
        if matches!(
            inst,
            Inst::Label(_) | Inst::Jump(_) | Inst::Branch { .. } | Inst::Call { .. }
        ) || self.escaped_values && matches!(inst, Inst::Store { .. } | Inst::Fill { .. })
        {
            self.reset(at);
        }
        self.define(at, inst);
    }
    fn define(&mut self, at: usize, inst: &Inst) {
        if let Inst::Refine { value, lo, hi } = *inst {
            let size = self.f.values[value].size;
            if matches!(size, 1 | 2 | 4) && lo >= 0 {
                let lim = mask(size);
                let lo = u32::try_from(lo).unwrap_or(0);
                let hi = u32::try_from(hi).unwrap_or(lim).min(lim);
                if lo <= hi {
                    let fact = &mut self.values[value].fact;
                    let new_min = fact.min.max(lo);
                    let raw_max = fact.max.min(hi);
                    let masked_max = tighten_max_with_zero(raw_max, fact.zero);
                    let new_max = if new_min <= masked_max {
                        masked_max
                    } else {
                        raw_max
                    };
                    if new_min <= new_max {
                        fact.min = new_min;
                        fact.max = new_max;
                        if new_min == new_max {
                            fact.constant = Some(new_min);
                            fact.zero = !new_min & lim;
                        } else {
                            let diff = new_min ^ new_max;
                            let low = if diff == 0 {
                                0
                            } else {
                                u32::MAX >> diff.leading_zeros()
                            };
                            fact.zero |= !new_min & !low & lim;
                        }
                        if self.open_def_block.contains(&value) {
                            self.dominating_facts.insert(value, fact.clone());
                        }
                    }
                }
            }
            return;
        }
        let Some(dst) = verify::destination(inst) else {
            return;
        };
        let invariant = self.stable_values[dst]
            && match inst {
                Inst::Const { .. }
                | Inst::Address {
                    address: Address::Global(_) | Address::Local(_),
                    ..
                } => true,
                Inst::Copy { src, .. }
                | Inst::Cast {
                    src,
                    boolean: false,
                    ..
                } => self.invariant_values[*src],
                Inst::Binary { lhs, rhs, .. } => {
                    self.invariant_values[*lhs] && self.invariant_values[*rhs]
                }
                Inst::Load {
                    address,
                    volatile: false,
                    ..
                } => {
                    let pointer = &self.values[*address].affine;
                    pointer.offset == 0
                        && pointer.index.is_none()
                        && matches!(pointer.base, Base::Local(local) if self.parameters.contains_key(&local)
                        && self.f.locals[local].size == self.f.values[dst].size)
                }
                _ => false,
            };
        self.invariant_values[dst] = invariant;
        let size = self.f.values[dst].size;
        let mut result = Value::unknown(size, (at + 1) * (self.values.len() + 1) + dst);
        match inst {
            Inst::Const { value, .. } => {
                result.fact = Fact::constant(*value, size);
            }
            Inst::Address { address, .. } => match address {
                Address::Global(name) => {
                    result.affine.base = Base::Global(name.clone());
                    result.fact.bounds = Some(Bounds {
                        objects: [(name.clone(), (0, 0))].into_iter().collect(),
                    });
                }
                Address::Local(local) => result.affine.base = Base::Local(*local),
                Address::Value(_) => {}
            },
            Inst::Copy { src, .. } => result = self.values[*src].clone(),
            Inst::Cast {
                src,
                boolean: false,
                ..
            } => {
                let input = &self.values[*src];
                let source_size = self.f.values[*src].size;
                let source_positive =
                    !self.f.values[*src].signed || input.fact.max <= mask(source_size) >> 1;
                let target_max = if self.f.values[dst].signed {
                    mask(size) >> 1
                } else {
                    mask(size)
                };
                if source_positive && input.fact.max <= target_max {
                    result = input.clone();
                    result.fact.zero |= mask(size) & !mask(source_size);
                } else if size <= source_size {
                    // Truncation keeps known zero bits even when it destroys
                    // the affine relation to the wider source.
                    result.fact.zero = input.fact.zero & mask(size);
                    result.fact.max = mask(size) & !result.fact.zero;
                    if let Some(value) = input.fact.constant {
                        result.fact = Fact::constant(value, size);
                    }
                }
            }
            Inst::Load {
                address,
                volatile: false,
                ..
            } => {
                let a = &self.values[*address].affine;
                if a.offset == 0 && a.index.is_none() {
                    if let Base::Local(local) = a.base {
                        if size == self.f.locals[local].size {
                            if let Some(fact) = self.parameters.get(&local) {
                                result.fact = fact.clone();
                            }
                        }
                    }
                }
            }
            Inst::Binary { op, lhs, rhs, .. } => {
                let a = &self.values[*lhs];
                let b = &self.values[*rhs];
                let limit = mask(size);
                if let (Some(a), Some(b)) = (a.fact.constant, b.fact.constant) {
                    let value = match op {
                        Binary::Add => Some(a.wrapping_add(b)),
                        Binary::Sub => Some(a.wrapping_sub(b)),
                        Binary::Mul => Some(a.wrapping_mul(b)),
                        Binary::And => Some(a & b),
                        Binary::Or => Some(a | b),
                        Binary::Xor => Some(a ^ b),
                        Binary::Shl if b < 32 => Some(a.wrapping_shl(b)),
                        Binary::Shr if b < 32 && !self.f.values[*lhs].signed => Some(a >> b),
                        _ => None,
                    };
                    if let Some(v) = value {
                        result.fact = Fact::constant(v, size);
                    }
                } else {
                    match op {
                        Binary::Add => {
                            let low = a.fact.zero.trailing_ones().min(b.fact.zero.trailing_ones());
                            result.fact.zero = if low == 32 {
                                u32::MAX
                            } else {
                                (1u32 << low) - 1
                            } & limit;
                            result.fact.max = tighten_max_with_zero(
                                u64::from(a.fact.max)
                                    .checked_add(u64::from(b.fact.max))
                                    .filter(|n| *n <= u64::from(limit))
                                    .map_or(limit, |n| n as u32),
                                result.fact.zero,
                            );
                            if u64::from(a.fact.max) + u64::from(b.fact.max) <= u64::from(limit) {
                                result.fact.min = a.fact.min + b.fact.min;
                            } else if size == 2
                                && b.fact
                                    .constant
                                    .is_some_and(|c| c >= 0x8000 && a.fact.min >= 65536 - c)
                            {
                                let sub = 65536 - b.fact.constant.unwrap();
                                result.fact.min = a.fact.min - sub;
                                result.fact.max = a.fact.max - sub;
                            }
                        }
                        Binary::Sub => {
                            if a.fact.min >= b.fact.max {
                                result.fact.min = a.fact.min - b.fact.max;
                                result.fact.max = a.fact.max - b.fact.min;
                            }
                        }
                        Binary::And => {
                            result.fact.zero = (a.fact.zero | b.fact.zero) & limit;
                            result.fact.max = a.fact.max.min(b.fact.max);
                        }
                        Binary::Or => {
                            result.fact.zero = (a.fact.zero & b.fact.zero) & limit;
                            result.fact.max = limit & !result.fact.zero;
                        }
                        Binary::Shl if b.fact.constant.is_some_and(|v| v < u32::from(size) * 8) => {
                            let shift = b.fact.constant.unwrap();
                            let a_max = tighten_max_with_zero(
                                self.operand_maxima
                                    .get(at)
                                    .and_then(|bounds| bounds[0])
                                    .map_or(a.fact.max, |max| max.min(a.fact.max)),
                                a.fact.zero,
                            );
                            result.fact.zero =
                                ((a.fact.zero << shift) | ((1u32 << shift) - 1)) & limit;
                            result.fact.max = if u64::from(a_max) << shift <= u64::from(limit) {
                                a_max << shift
                            } else {
                                limit & !result.fact.zero
                            };
                        }
                        Binary::Shr
                            if b.fact.constant.is_some_and(|v| v < u32::from(size) * 8)
                                && !self.f.values[*lhs].signed =>
                        {
                            let shift = b.fact.constant.unwrap();
                            result.fact.min = a.fact.min >> shift;
                            result.fact.max = a.fact.max >> shift;
                            let high_zeros = if shift == 0 {
                                0
                            } else {
                                !0u32 << (u32::from(size) * 8 - shift)
                            };
                            result.fact.zero = ((a.fact.zero >> shift) | high_zeros) & limit;
                        }
                        Binary::Mul if b.fact.constant == Some(1) => result = a.clone(),
                        Binary::Mul if a.fact.constant == Some(1) => result = b.clone(),
                        Binary::Mul => {
                            // Facts bound unsigned bit patterns, including a
                            // signed value's representation. A product fitting
                            // the destination mask cannot wrap; otherwise keep
                            // the full range. This proves scaled byte indices
                            // without inventing a smaller input domain or an
                            // affine relation between unrelated snapshots.
                            let a_max = tighten_max_with_zero(
                                self.operand_maxima
                                    .get(at)
                                    .and_then(|bounds| bounds[0])
                                    .map_or(a.fact.max, |max| max.min(a.fact.max)),
                                a.fact.zero,
                            );
                            let b_max = tighten_max_with_zero(
                                self.operand_maxima
                                    .get(at)
                                    .and_then(|bounds| bounds[1])
                                    .map_or(b.fact.max, |max| max.min(b.fact.max)),
                                b.fact.zero,
                            );
                            result.fact.max = u64::from(a_max)
                                .checked_mul(u64::from(b_max))
                                .filter(|product| *product <= u64::from(limit))
                                .map_or(limit, |product| product as u32);
                        }
                        _ => {}
                    }
                }
                if matches!(op, Binary::Add | Binary::Sub) {
                    let operands = if b.fact.constant.is_some() {
                        Some((a, b, *op == Binary::Sub))
                    } else if *op == Binary::Add && a.fact.constant.is_some() {
                        Some((b, a, false))
                    } else {
                        None
                    };
                    if let Some((base, constant, subtract)) = operands {
                        let raw = constant.fact.constant.unwrap();
                        let negative_in_object = size == 2
                            && !subtract
                            && raw >= 0x8000
                            && self.objects.zip(base.fact.bounds.as_ref()).is_some_and(
                                |(objects, bounds)| {
                                    let neg = i64::from(raw) - 65536;
                                    !bounds.objects.is_empty()
                                        && bounds.objects.iter().all(|(name, &(lo, hi))| {
                                            objects.get(name.as_str()).is_some_and(|obj| {
                                                lo <= hi
                                                    && u64::from(hi) <= obj.data.len() as u64
                                                    && i64::from(lo) + neg >= 0
                                            })
                                        })
                                },
                            );
                        let offset = if negative_in_object {
                            i64::from(raw) - 65536
                        } else {
                            i64::from(raw) * if subtract { -1 } else { 1 }
                        };
                        let linear = if let Some(bounds) = &base.fact.bounds {
                            size == 2
                                && (offset >= 0
                                    || self.objects.is_some_and(|objects| {
                                        !bounds.objects.is_empty()
                                            && bounds.objects.iter().all(|(name, &(lo, hi))| {
                                                objects.get(name.as_str()).is_some_and(|obj| {
                                                    lo <= hi
                                                        && u64::from(hi) <= obj.data.len() as u64
                                                        && i64::from(lo) + offset >= 0
                                                })
                                            })
                                    }))
                        } else if matches!(base.affine.base, Base::Local(_)) {
                            size == 2 && offset >= 0
                        } else {
                            offset >= 0
                                && u64::from(base.fact.max) + offset as u64 <= u64::from(limit)
                        };
                        if linear {
                            result.affine = base.affine.clone();
                            result.affine.offset += offset;
                            if let Some(bounds) = &base.fact.bounds {
                                result.fact.bounds = bounds
                                    .objects
                                    .iter()
                                    .map(|(name, &(lo, hi))| {
                                        let lo = u32::try_from(i64::from(lo) + offset).ok()?;
                                        let hi = u32::try_from(i64::from(hi) + offset).ok()?;
                                        Some((name.clone(), (lo, hi)))
                                    })
                                    .collect::<Option<BTreeMap<_, _>>>()
                                    .map(|objects| Bounds { objects });
                            }
                        }
                    } else if *op == Binary::Add && size == 2 {
                        let pointer_index = if matches!(a.affine.base, Base::Global(_))
                            && a.affine.index.is_none()
                        {
                            Some((a, b, 1))
                        } else if matches!(b.affine.base, Base::Global(_))
                            && b.affine.index.is_none()
                        {
                            Some((b, a, 0))
                        } else {
                            None
                        };
                        if let Some((pointer, index, operand)) = pointer_index {
                            if let Base::Token(token) = index.affine.base {
                                let maximum = tighten_max_with_zero(
                                    self.operand_maxima
                                        .get(at)
                                        .and_then(|bounds| bounds[operand])
                                        .map_or(index.fact.max, |max| max.min(index.fact.max)),
                                    index.fact.zero,
                                );
                                result.affine = pointer.affine.clone();
                                result.affine.index = Some(token);
                                result.affine.offset += index.affine.offset;
                                result.fact.bounds =
                                    pointer.fact.bounds.as_ref().and_then(|bounds| {
                                        bounds
                                            .objects
                                            .iter()
                                            .map(|(name, &(lo, hi))| {
                                                Some((name.clone(), (lo, hi.checked_add(maximum)?)))
                                            })
                                            .collect::<Option<BTreeMap<_, _>>>()
                                            .map(|objects| Bounds { objects })
                                    });
                            }
                        }
                        if result.fact.bounds.is_none() {
                            if let Some(objects) = self.objects {
                                for (pointer, index, operand) in [(a, b, 1usize), (b, a, 0usize)] {
                                    let Some(bounds) = &pointer.fact.bounds else {
                                        continue;
                                    };
                                    if bounds.objects.is_empty() {
                                        continue;
                                    }
                                    let maximum = tighten_max_with_zero(
                                        self.operand_maxima
                                            .get(at)
                                            .and_then(|ops| ops[operand])
                                            .map_or(index.fact.max, |max| max.min(index.fact.max)),
                                        index.fact.zero,
                                    );
                                    let minimum = index.fact.min.min(maximum);
                                    let bounded = bounds
                                        .objects
                                        .iter()
                                        .map(|(name, &(lo, hi))| {
                                            let obj = objects.get(name.as_str())?;
                                            let new_lo = lo.checked_add(minimum)?;
                                            let new_hi = hi.checked_add(maximum)?;
                                            (new_lo <= new_hi
                                                && u64::from(new_hi) <= obj.data.len() as u64)
                                                .then_some((name.clone(), (new_lo, new_hi)))
                                        })
                                        .collect::<Option<BTreeMap<_, _>>>();
                                    if let Some(mapped) = bounded {
                                        result.fact.bounds = Some(Bounds { objects: mapped });
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Inst::WideningMul { lhs, rhs, .. } => {
                let a = &self.values[*lhs].fact;
                let b = &self.values[*rhs].fact;
                let limit = mask(size);
                if let (Some(ca), Some(cb)) = (a.constant, b.constant) {
                    result.fact = Fact::constant(ca.wrapping_mul(cb), size);
                } else {
                    let a_max = tighten_max_with_zero(
                        self.operand_maxima
                            .get(at)
                            .and_then(|bounds| bounds[0])
                            .map_or(a.max, |max| max.min(a.max)),
                        a.zero,
                    );
                    let b_max = tighten_max_with_zero(
                        self.operand_maxima
                            .get(at)
                            .and_then(|bounds| bounds[1])
                            .map_or(b.max, |max| max.min(b.max)),
                        b.zero,
                    );
                    let tz = (a.zero.trailing_ones() + b.zero.trailing_ones()).min(32);
                    result.fact.zero = if tz >= 32 { u32::MAX } else { (1u32 << tz) - 1 } & limit;
                    result.fact.min =
                        (u64::from(a.min) * u64::from(b.min)).min(u64::from(limit)) as u32;
                    result.fact.max = tighten_max_with_zero(
                        (u64::from(a_max) * u64::from(b_max)).min(u64::from(limit)) as u32,
                        result.fact.zero,
                    );
                }
            }
            _ => {}
        }
        if result.fact.bounds.is_none() {
            if let Some(Some((lo, hi))) = self.result_bounds.get(at).copied() {
                let new_min = result.fact.min.max(lo);
                let raw_max = result.fact.max.min(hi);
                let masked_max = tighten_max_with_zero(raw_max, result.fact.zero);
                let new_max = if new_min <= masked_max {
                    masked_max
                } else {
                    raw_max
                };
                if lo <= hi
                    && new_min <= new_max
                    && (new_min > result.fact.min || new_max < result.fact.max)
                {
                    result.fact.min = new_min;
                    result.fact.max = new_max;
                    self.invariant_values[dst] = false;
                }
            }
        }
        if !self.escaped_values && self.stable_values[dst] {
            self.dominating_facts.insert(dst, result.fact.clone());
            self.open_def_block.insert(dst);
        }
        self.values[dst] = result;
    }
}

struct CallFacts {
    parameters: Vec<Vec<Fact>>,
    /// Argument tuples grouped by callee, before joining facts by parameter.
    call_tuples: Vec<Vec<Vec<Fact>>>,
    returns: BTreeMap<String, Fact>,
}

/// One caller's contribution to a synchronous propagation round. Retain
/// the argument tuples separately, including calls with no arguments.
#[derive(Default)]
struct CallerFacts {
    calls: Vec<(usize, Vec<Fact>)>,
    returned: Option<Fact>,
}

fn parameter_facts_given_calls(
    program: &Program,
    private: &[bool],
    safe_calls: &BTreeSet<String>,
    bounds: &[crate::c99::range::UnsignedBounds],
    spans: &[Vec<induction::Span>],
    rom_ram: Option<&[std::ops::Range<u16>]>,
) -> CallFacts {
    let objects = program
        .objects
        .iter()
        .map(|o| (o.name.as_str(), o))
        .collect();
    let names: BTreeMap<_, _> = program
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str(), i))
        .collect();
    let unknown: Vec<Vec<_>> = program
        .functions
        .iter()
        .map(|f| {
            f.params
                .iter()
                .map(|&l| Fact::unknown(f.locals[l].size))
                .collect()
        })
        .collect();
    let analyze = |id: usize, params: &[Fact], returns: &BTreeMap<String, Fact>| {
        let f = &program.functions[id];
        // A backedge can carry an unsafe write to an earlier instruction.
        // Never reapply entry facts in a function with unproved writes.
        let safe = safe_calls.contains(&f.name);
        let params = if safe { params } else { &unknown[id] };
        let mut analysis = Analysis::for_writes(f, params, &bounds[id], &objects, Some(returns));
        let mut cursors = BTreeMap::new();
        let mut out = CallerFacts::default();
        for (at, inst) in f.instructions.iter().enumerate() {
            match inst {
                Inst::Call { function, args, .. } => {
                    if let Some(&callee) = names.get(function.as_str()) {
                        let values = args
                            .iter()
                            .map(|&v| analysis.values[v].fact.clone())
                            .collect();
                        out.calls.push((callee, values));
                    }
                }
                Inst::Return(Some(val)) if safe => {
                    let result = &analysis.values[*val].fact;
                    if let Some(prior) = &mut out.returned {
                        prior.join(result);
                    } else {
                        out.returned = Some(result.clone());
                    }
                }
                _ => {}
            }
            invalidate_unbounded(&mut analysis, at, inst, &objects, safe_calls, rom_ram);
            analysis.step_with_calls(at, inst, safe_calls);
            if safe && !spans[id].is_empty() {
                induction::apply(&mut analysis, at, &spans[id], &mut cursors);
            }
        }
        out
    };
    let n = program.functions.len();
    let mut facts = unknown.clone();
    let mut returns = BTreeMap::new();
    let mut last_tuples = vec![Vec::new(); n];
    let mut callers: Vec<Option<CallerFacts>> = (0..n).map(|_| None).collect();
    // Each round can propagate only facts already proved in the preceding
    // round. Stopping early therefore loses optimizations, never correctness.
    for _ in 0..n.min(16) {
        let mut incoming: Vec<Option<Vec<Fact>>> = vec![None; n];
        let mut tuples = vec![Vec::new(); n];
        let mut next_returns = BTreeMap::new();
        for (id, caller) in callers.iter_mut().enumerate() {
            let summary = caller.get_or_insert_with(|| analyze(id, &facts[id], &returns));
            for (callee, values) in &summary.calls {
                let distinct = &mut tuples[*callee];
                if distinct.len() <= 32 && !distinct.contains(values) {
                    distinct.push(values.clone());
                }
                if let Some(prior) = &mut incoming[*callee] {
                    for (a, b) in prior.iter_mut().zip(values) {
                        a.join(b);
                    }
                } else {
                    incoming[*callee] = Some(values.clone());
                }
            }
            if let Some(result) = &summary.returned {
                next_returns.insert(program.functions[id].name.clone(), result.clone());
            }
        }
        last_tuples = tuples;
        let next: Vec<_> = private
            .iter()
            .enumerate()
            .map(|(i, &internal)| {
                if internal {
                    incoming[i].take().unwrap_or_else(|| unknown[i].clone())
                } else {
                    unknown[i].clone()
                }
            })
            .collect();
        if next == facts && next_returns == returns {
            break;
        }
        // Within this proof the IR, bounds, spans, safe set and memory map
        // are fixed. Only incoming parameters and direct callee returns
        // can affect a caller. Rejoin even the cached contributions above
        // in program order, preserving tuple limits and round semantics.
        for (id, caller) in callers.iter_mut().enumerate() {
            if facts[id] != next[id]
                || caller.as_ref().is_some_and(|summary| {
                    summary.calls.iter().any(|&(callee, _)| {
                        let name = &program.functions[callee].name;
                        returns.get(name) != next_returns.get(name)
                    })
                })
            {
                *caller = None;
            }
        }
        facts = next;
        returns = next_returns;
    }
    CallFacts {
        parameters: facts,
        call_tuples: last_tuples,
        returns,
    }
}

#[derive(Clone)]
struct CopyPiece {
    load: usize,
    store: usize,
    source: usize,
    destination: usize,
    bytes: u16,
    from: Affine,
    to: Affine,
    source_valid: bool,
}
fn valid_object(
    value: &Value,
    bytes: u16,
    objects: &BTreeMap<&str, &Object>,
    read_only: bool,
) -> bool {
    value.fact.bounds.as_ref().is_some_and(|b| {
        !b.objects.is_empty()
            && b.objects.iter().all(|(name, &(lo, hi))| {
                objects.get(name.as_str()).is_some_and(|o| {
                    o.read_only == read_only
                        && lo <= hi
                        && u64::from(hi) + u64::from(bytes) <= o.data.len() as u64
                })
            })
    })
}
fn consecutive(a: &CopyPiece, b: &CopyPiece) -> bool {
    a.from.base == b.from.base
        && a.from.index == b.from.index
        && a.from.offset + i64::from(a.bytes) == b.from.offset
        && a.to.base == b.to.base
        && a.to.index == b.to.index
        && a.to.offset + i64::from(a.bytes) == b.to.offset
}
fn flush(run: &mut Vec<CopyPiece>, groups: &mut Vec<Vec<CopyPiece>>) {
    if run.iter().map(|p| u32::from(p.bytes)).sum::<u32>() > 4 {
        groups.push(std::mem::take(run));
    } else {
        run.clear();
    }
}
fn groups(f: &Function, params: &[Fact], objects: &BTreeMap<&str, &Object>) -> Vec<Vec<CopyPiece>> {
    let (definitions, escaped) = metadata(f);
    let mut uses = vec![0; f.values.len()];
    for i in &f.instructions {
        for v in verify::uses(i) {
            uses[v] += 1;
        }
    }
    let mut analysis = Analysis::new(f, params);
    let mut pending = None::<(usize, usize, usize, Affine, bool)>;
    let mut run = Vec::<CopyPiece>::new();
    let mut groups = vec![];
    let mut last_definition = vec![None; f.values.len()];
    for (at, inst) in f.instructions.iter().enumerate() {
        // Defining an address-taken snapshot is a memory write, even for a
        // Const or arithmetic instruction. An unchecked 16-bit source address
        // could observe it between two byte copies.
        if verify::destination(inst).is_some_and(|v| escaped.contains(&v)) {
            pending = None;
            flush(&mut run, &mut groups);
            analysis.step(at, inst);
            if let Some(dst) = verify::destination(inst) {
                last_definition[dst] = Some(at);
            }
            continue;
        }
        match inst {
            Inst::Load {
                dst,
                address,
                volatile: false,
            } if uses[*dst] == 1
                && definitions[*dst] == 1
                && !escaped.contains(dst)
                && matches!(f.values[*dst].size, 1 | 2 | 4) =>
            {
                let from = &analysis.values[*address].affine;
                if matches!(&from.base, Base::Global(name) if objects.get(name.as_str()).is_some_and(|o| o.read_only))
                {
                    if pending.is_some() {
                        flush(&mut run, &mut groups);
                    }
                    pending = Some((
                        at,
                        *dst,
                        *address,
                        from.clone(),
                        valid_object(
                            &analysis.values[*address],
                            f.values[*dst].size,
                            objects,
                            true,
                        ),
                    ));
                } else {
                    pending = None;
                    flush(&mut run, &mut groups);
                }
            }
            Inst::Store {
                address,
                src,
                volatile: false,
            } => {
                if let Some((load, value, source, from, source_valid)) = pending.take() {
                    let bytes = f.values[*src].size;
                    if value == *src
                        && definitions[source] == 1
                        && definitions[*address] == 1
                        && !escaped.contains(&source)
                        && !escaped.contains(address)
                        && last_definition[*address].is_some_and(|definition| definition < load)
                        && valid_object(&analysis.values[*address], bytes, objects, false)
                    {
                        let piece = CopyPiece {
                            load,
                            store: at,
                            source,
                            destination: *address,
                            bytes,
                            from,
                            to: analysis.values[*address].affine.clone(),
                            source_valid,
                        };
                        if run.last().is_some_and(|last| !consecutive(last, &piece)) {
                            flush(&mut run, &mut groups);
                        }
                        run.push(piece);
                    } else {
                        flush(&mut run, &mut groups);
                    }
                } else {
                    flush(&mut run, &mut groups);
                }
            }
            Inst::Copy { dst, src }
            | Inst::Cast {
                dst,
                src,
                boolean: false,
            } if pending.as_ref().is_some_and(|p| p.1 == *src) => {
                if uses[*dst] == 1
                    && definitions[*dst] == 1
                    && !escaped.contains(dst)
                    && f.values[*dst].size == f.values[*src].size
                {
                    pending.as_mut().unwrap().1 = *dst;
                } else {
                    pending = None;
                    flush(&mut run, &mut groups);
                }
            }
            Inst::Const { .. }
            | Inst::Address { .. }
            | Inst::Copy { .. }
            | Inst::Cast { .. }
            | Inst::Unary { .. }
            | Inst::Binary { .. }
            | Inst::Rotate { .. }
            | Inst::WideningMul { .. }
            | Inst::BcdAdd { .. } => {}
            _ => {
                pending = None;
                flush(&mut run, &mut groups);
            }
        }
        analysis.step(at, inst);
        if let Some(dst) = verify::destination(inst) {
            last_definition[dst] = Some(at);
        }
    }
    flush(&mut run, &mut groups);
    groups
}
fn transform(f: &mut Function, groups: Vec<Vec<CopyPiece>>) {
    let (_, escaped) = metadata(f);
    let groups: Vec<_> = groups
        .into_iter()
        .filter(|g| g.iter().all(|p| p.source_valid))
        .collect();
    if groups.is_empty() {
        return;
    }
    let mut replacements = BTreeMap::new();
    let mut removed = BTreeSet::new();
    for group in groups {
        let first = &group[0];
        let bytes: u32 = group.iter().map(|p| u32::from(p.bytes)).sum();
        if bytes > 65535 {
            continue;
        }
        let dst = f.values.len();
        f.values.push(ValueType {
            size: bytes as u16,
            signed: false,
        });
        replacements.insert(
            first.load,
            vec![
                Inst::Load {
                    dst,
                    address: first.source,
                    volatile: false,
                },
                Inst::Store {
                    address: first.destination,
                    src: dst,
                    volatile: false,
                },
            ],
        );
        for piece in group {
            removed.insert(piece.load);
            removed.insert(piece.store);
        }
    }
    let mut code = vec![];
    for (at, inst) in f.instructions.iter().enumerate() {
        if let Some(replacement) = replacements.remove(&at) {
            code.extend(replacement);
        }
        if !removed.contains(&at) {
            code.push(inst.clone());
        }
    }
    f.instructions = code;
    // Remove only newly dead pure address/arithmetic work. Loads, stores,
    // guards, calls, and escaped snapshots remain observable and untouched.
    loop {
        let mut live = vec![false; f.values.len()];
        for i in &f.instructions {
            for v in verify::uses(i) {
                live[v] = true;
            }
        }
        let old = f.instructions.len();
        f.instructions.retain(|i| {
            let pure = matches!(
                i,
                Inst::Const { .. }
                    | Inst::Address { .. }
                    | Inst::Copy { .. }
                    | Inst::Cast { .. }
                    | Inst::Unary { .. }
                    | Inst::Binary { .. }
                    | Inst::Rotate { .. }
                    | Inst::WideningMul { .. }
                    | Inst::BcdAdd { .. }
            );
            !pure || verify::destination(i).is_none_or(|v| live[v] || escaped.contains(&v))
        });
        if f.instructions.len() == old {
            break;
        }
    }
}

/// Produce an independently owned program. The shared IR and input source stay
/// unchanged. Fail-closed recognition never needs a speculative runtime guard.
pub(crate) fn optimize(program: &Program, cache: &mut ProofCache) -> Program {
    let params = &cache.get(program).parameters;
    let objects = program
        .objects
        .iter()
        .map(|o| (o.name.as_str(), o))
        .collect();
    let mut result = program.clone();
    for (f, facts) in result.functions.iter_mut().zip(params) {
        let runs = groups(f, facts, &objects);
        transform(f, runs);
    }
    result
}

/// A forward byte transfer preserves each original read/write pair even when
/// 16-bit address arithmetic reaches overlapping memory. No memcpy/noalias
/// assumption or readonly-object provenance is needed for that ordering.
#[derive(Clone, Debug)]
pub(crate) struct ForwardCopy {
    pub source: ValueId,
    pub destination: ValueId,
    pub bytes: u16,
}
#[derive(Clone, Debug, Default)]
pub(crate) struct Plan {
    pub copies: BTreeMap<usize, ForwardCopy>,
    pub updates: BTreeMap<usize, packed::Update>,
    pub skip: BTreeSet<usize>,
}
/// Plans refer to this exact program's instruction indexes. Build them after
/// preprocessing and consume them without changing the IR again.
pub(crate) fn forward_plans(program: &Program, cache: &mut ProofCache) -> BTreeMap<String, Plan> {
    let params = &cache.get(program).parameters;
    let objects = program
        .objects
        .iter()
        .map(|o| (o.name.as_str(), o))
        .collect();
    let mut plans = BTreeMap::new();
    for (f, facts) in program.functions.iter().zip(params) {
        let mut plan = Plan::default();
        for group in groups(f, facts, &objects) {
            if group.len() > 65535 || group.iter().any(|p| p.bytes != 1) {
                continue;
            }
            let first = &group[0];
            plan.copies.insert(
                first.load,
                ForwardCopy {
                    source: first.source,
                    destination: first.destination,
                    bytes: group.len() as u16,
                },
            );
            for piece in group {
                plan.skip.insert(piece.load);
                plan.skip.insert(piece.store);
            }
        }
        packed::plan(f, facts, program, &objects, &mut plan);
        if plan.copies.is_empty() && plan.updates.is_empty() {
            continue;
        }
        let escaped = verify::escaped_values(f);
        // Layout still sees original snapshots, conservatively preserving all
        // source/destination lifetimes. Emission drops only computations made
        // dead by this exact plan, never unrelated memory accesses or guards.
        loop {
            let mut live = vec![false; f.values.len()];
            for update in plan.updates.values() {
                live[update.address] = true;
                live[update.rhs] = true;
            }
            for copy in plan.copies.values() {
                live[copy.source] = true;
                live[copy.destination] = true;
            }
            for (at, i) in f.instructions.iter().enumerate() {
                if !plan.skip.contains(&at) {
                    for v in verify::uses(i) {
                        live[v] = true;
                    }
                }
            }
            let old = plan.skip.len();
            for (at, i) in f.instructions.iter().enumerate() {
                let pure = matches!(
                    i,
                    Inst::Const { .. }
                        | Inst::Address { .. }
                        | Inst::Copy { .. }
                        | Inst::Cast { .. }
                        | Inst::Unary { .. }
                        | Inst::Binary { .. }
                        | Inst::Rotate { .. }
                        | Inst::WideningMul { .. }
                        | Inst::BcdAdd { .. }
                );
                if pure && verify::destination(i).is_some_and(|v| !live[v] && !escaped.contains(&v))
                {
                    plan.skip.insert(at);
                }
            }
            if plan.skip.len() == old {
                break;
            }
        }
        plans.insert(f.name.clone(), plan);
    }
    plans
}

/// A complete access within a declared object cannot alias a different
/// function's frame. Numeric addresses and wrapped offsets do not qualify.
fn within_object(
    analysis: &Analysis<'_>,
    address: ValueId,
    width: u32,
    write: bool,
    objects: &BTreeMap<&str, &Object>,
) -> bool {
    if width == 0 {
        return true;
    }
    let pointer = &analysis.values[address];
    let global = pointer.fact.bounds.as_ref().is_some_and(|bounds| {
        !bounds.objects.is_empty()
            && bounds.objects.iter().all(|(name, &(low, high))| {
                objects.get(name.as_str()).is_some_and(|object| {
                    (!write || !object.read_only)
                        && low <= high
                        && u64::from(high) + u64::from(width) <= object.data.len() as u64
                })
            })
    });
    let local = match pointer.affine.base {
        Base::Local(id) if pointer.affine.index.is_none() && pointer.affine.offset >= 0 => {
            pointer.affine.offset as u64 + u64::from(width) <= u64::from(analysis.f.locals[id].size)
        }
        _ => false,
    };
    global || local
}

fn write_bounded(
    analysis: &Analysis<'_>,
    instruction: &Inst,
    objects: &BTreeMap<&str, &Object>,
    rom_ram: Option<&[std::ops::Range<u16>]>,
) -> bool {
    let (address, width) = match instruction {
        Inst::Store { address, src, .. } => (*address, u32::from(analysis.f.values[*src].size)),
        // The bank may be zero. Device activity can also invalidate
        // ordinary RAM facts even if its own result is discarded.
        Inst::FarStore { .. } | Inst::FarLoad { .. } | Inst::Vram { .. } => return false,
        Inst::Fill { address, count, .. } => (*address, analysis.values[*count].fact.max),
        _ => return true,
    };
    if within_object(analysis, address, width, true, objects) {
        return true;
    }
    // The target can supply the full, final set of RAM allocations. A
    // numeric destination entirely outside them cannot overlap a frame.
    // This reasoning is independent of volatility and never removes or
    // reorders the write itself. The width includes every byte of a fill.
    if let Some(ranges) = rom_ram {
        let fact = &analysis.values[address].fact;
        let lo = u64::from(fact.min);
        let end = u64::from(fact.max) + u64::from(width);
        if !ranges.is_empty() && lo < end && end <= 65536 {
            return ranges
                .iter()
                .all(|ram| end <= u64::from(ram.start) || u64::from(ram.end) <= lo);
        }
    }
    false
}

fn invalidate_unbounded(
    analysis: &mut Analysis<'_>,
    at: usize,
    instruction: &Inst,
    objects: &BTreeMap<&str, &Object>,
    safe_calls: &BTreeSet<String>,
    rom_ram: Option<&[std::ops::Range<u16>]>,
) {
    let unsafe_call =
        matches!(instruction, Inst::Call { function, .. } if !safe_calls.contains(function));
    if unsafe_call || !write_bounded(analysis, instruction, objects, rom_ram) {
        // An unbounded write can reach formal storage or an address-taken IR
        // snapshot through numeric target addresses, even without AddressLocal.
        analysis.parameters.clear();
        analysis.dominating_facts.clear();
        analysis.open_def_block.clear();
        if let Some(pointers) = &mut analysis.pointers {
            pointers.forget(at);
        }
        analysis.reset(at);
    }
}

type BoundsBucket = Vec<((Function, bool), crate::c99::range::UnsignedBounds)>;

/// Candidates begin optimistic but are only removed. Each removal invalidates
/// all callsite facts after an unsafe call/store before the next proof round.
/// The final set proves transitive writes as well as direct writes; callers may
/// therefore keep immutable formal facts only across members of this set.
fn write_proof(
    program: &Program,
    rom_ram: Option<&[std::ops::Range<u16>]>,
    bounds_cache: &mut BTreeMap<String, BoundsBucket>,
) -> Proof {
    // All facts in this proof refer to one immutable program. Reuse the
    // visibility index through every propagation round and the same order
    // proof for every local. On unresolved or recursive graphs fall back to
    // unknown inputs and no local isolation.
    let graph = crate::c99::call_graph::CallGraph::acyclic(program)
        .ok()
        .flatten();
    let non_recursive = graph.is_some();
    let (private, order) = match graph {
        Some(g) => (g.private, g.order),
        None => (
            vec![false; program.functions.len()],
            (0..program.functions.len()).rev().collect(),
        ),
    };

    // Use only converged bounds at the exact pointer addition. A loop
    // guard or checked subtraction can bound a word even when the index
    // cannot be rematerialized across a join. Never narrow the index itself.
    // Non-recursive functions with strictly direct, unescaped local slots
    // retain local-slot bounds across Call/Fill because write_proof rejects
    // any function with an unsafe call or unbounded store/fill.
    let mut bounds_for = |f: &Function, isolated: bool| {
        let bucket = bounds_cache.entry(f.name.clone()).or_default();
        if let Some((_, cached)) = bucket
            .iter()
            .find(|((prev, prev_iso), _)| *prev_iso == isolated && prev == f)
        {
            return cached.clone();
        }
        let computed = if isolated {
            crate::c99::range::unsigned_bounds_with_isolated_locals(f, program)
        } else {
            crate::c99::range::unsigned_bounds(f, program)
        }
        .unwrap_or_default();
        if bucket.len() >= 8 {
            bucket.remove(0);
        }
        bucket.push(((f.clone(), isolated), computed.clone()));
        computed
    };
    let mut bounds: Vec<_> = program
        .functions
        .iter()
        .map(|f| {
            let (defs, esc) = metadata(f);
            let isolated = non_recursive && local_accesses(f, &defs, &esc).is_some();
            bounds_for(f, isolated)
        })
        .collect();
    let spans: Vec<_> = program
        .functions
        .iter()
        .zip(&bounds)
        .map(|(f, bounds)| induction::spans(f, &bounds.results, non_recursive))
        .collect();
    let objects = program
        .objects
        .iter()
        .map(|o| (o.name.as_str(), o))
        .collect();
    let check_function = |f: &Function,
                          parameters: &[Fact],
                          bounds: &crate::c99::range::UnsignedBounds,
                          spans: &[induction::Span],
                          safe: &BTreeSet<String>,
                          returns: &BTreeMap<String, Fact>|
     -> Option<BTreeSet<usize>> {
        let mut analysis = Analysis::for_writes(f, parameters, bounds, &objects, Some(returns));
        let mut cursors = BTreeMap::new();
        let mut reads = BTreeSet::new();
        for (at, instruction) in f.instructions.iter().enumerate() {
            let unsafe_call =
                matches!(instruction, Inst::Call { function, .. } if !safe.contains(function));
            if unsafe_call || !write_bounded(&analysis, instruction, &objects, rom_ram) {
                return None;
            }
            // Query at the read, before its result can redefine the address.
            // A failed read proof does not invalidate a bounded write proof.
            if let Inst::Load {
                address,
                dst,
                volatile: false,
            } = instruction
            {
                if within_object(
                    &analysis,
                    *address,
                    f.values[*dst].size.into(),
                    false,
                    &objects,
                ) {
                    reads.insert(at);
                }
            }
            analysis.step_with_calls(at, instruction, safe);
            if !spans.is_empty() {
                induction::apply(&mut analysis, at, spans, &mut cursors);
            }
        }
        Some(reads)
    };
    let mut safe: BTreeSet<_> = program.functions.iter().map(|f| f.name.clone()).collect();
    loop {
        let CallFacts {
            parameters: facts,
            call_tuples,
            returns,
        } = parameter_facts_given_calls(program, &private, &safe, &bounds, &spans, rom_ram);
        let mut next = safe.clone();
        let mut loads = BTreeMap::new();
        // Check callees first. Rejection is permanent and a caller of
        // an unsafe function must itself be rejected. Propagate that
        // decision up an entire chain before recomputing any arguments.
        // Keep synchronous rounds for graphs without a complete order.
        for &i in order.iter().rev() {
            let f = &program.functions[i];
            if !safe.contains(&f.name) {
                continue;
            }
            let check = |params: &[Fact]| {
                check_function(
                    f,
                    params,
                    &bounds[i],
                    &spans[i],
                    if non_recursive { &next } else { &safe },
                    &returns,
                )
            };
            let verified = check(&facts[i]).or_else(|| {
                let tuples = &call_tuples[i];
                if !private[i] || tuples.len() < 2 || tuples.len() > 32 {
                    return None;
                }
                let mut iter = tuples.iter();
                let mut common = check(iter.next()?)?;
                for tuple in iter {
                    let reads = check(tuple)?;
                    common.retain(|at| reads.contains(at));
                }
                Some(common)
            });
            if let Some(reads) = verified {
                loads.insert(f.name.clone(), reads);
            } else {
                next.remove(&f.name);
            }
        }
        if next == safe {
            // Local bounds may survive a call or fill only under the same
            // write proof that just converged. Never export the optimistic
            // local facts for a function rejected during that proof.
            let mut results = BTreeMap::new();
            let operand_maxima = program
                .functions
                .iter()
                .zip(bounds)
                .filter(|(f, _)| safe.contains(&f.name))
                .map(|(f, b)| {
                    results.insert(f.name.clone(), b.results);
                    (f.name.clone(), b.operands)
                })
                .collect();
            return Proof {
                parameters: facts,
                bounded: safe,
                selection: SelectionFacts {
                    loads,
                    operand_maxima,
                    results,
                },
            };
        }
        // Rejected functions still contribute arguments to private
        // callees in the next round. Their local bounds cannot survive
        // an unproved call or fill. Reanalyze once, including backedges,
        // before using *any* of their outgoing arguments again.
        for (f, facts) in program.functions.iter().zip(&mut bounds) {
            if safe.contains(&f.name) && !next.contains(&f.name) {
                *facts = bounds_for(f, false);
            }
        }
        safe = next;
    }
}

struct Proof {
    parameters: Vec<Vec<Fact>>,
    bounded: BTreeSet<String>,
    selection: SelectionFacts,
}

/// Keep range and memory proofs attached to the exact program being
/// lowered. A mutable value ID can have different bounds at each use.
pub(crate) struct SelectionFacts {
    pub loads: BTreeMap<String, BTreeSet<usize>>,
    pub operand_maxima: BTreeMap<String, Vec<[Option<u32>; 2]>>,
    pub results: BTreeMap<String, Vec<Option<(u32, u32)>>>,
}

fn prove(
    program: &Program,
    rom_ram: Option<&[std::ops::Range<u16>]>,
    bounds_cache: &mut BTreeMap<String, BoundsBucket>,
) -> Proof {
    let mut proof = write_proof(program, rom_ram, bounds_cache);
    // Copy recognition uses a simple block walk. For a function containing any
    // unsafe write/call, discard imported facts altogether rather than letting
    // an initial formal value leak across a later unknown-memory mutation.
    for (function, parameters) in program.functions.iter().zip(&mut proof.parameters) {
        if !proof.bounded.contains(&function.name) {
            *parameters = function
                .params
                .iter()
                .map(|&local| Fact::unknown(function.locals[local].size))
                .collect();
        }
    }
    proof
}

struct CachedProof {
    program: Program,
    rom_ram: Option<Vec<std::ops::Range<u16>>>,
    proof: Proof,
}

/// ABI, frame and switch trials revisit the same IR. Global load reuse, CSE
/// and copy coalescing can each change it, including by reverting a subset
/// of functions in place. Compare the complete IR structurally before reusing
/// a proof. Keep at most two snapshots per candidate in a normal trial
/// (before and after copy coalescing), scoped to one compilation.
#[derive(Default)]
pub(crate) struct ProofCache {
    entries: std::collections::VecDeque<CachedProof>,
    object_sizes: Vec<(String, usize)>,
    bounds_cache: BTreeMap<String, BoundsBucket>,
}

/// Minimum space from the start of the object to the pointer, and
/// from the pointer to one past the object. Both are guaranteed for
/// *every* call, even if different callers pass different objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ObjectWindow {
    pub before: u16,
    pub after: u16,
}

pub(crate) type ParameterWindows = BTreeMap<String, Vec<Option<ObjectWindow>>>;

impl Bounds {
    fn window(&self, sizes: &BTreeMap<&str, usize>) -> Option<ObjectWindow> {
        let mut before = u16::MAX;
        let mut after = u16::MAX;
        for (name, &(lo, hi)) in &self.objects {
            if lo > hi {
                return None;
            }
            let remaining = sizes.get(name.as_str())?.checked_sub(hi as usize)?;
            before = before.min(u16::try_from(lo).ok()?);
            after = after.min(u16::try_from(remaining).ok()?);
        }
        (!self.objects.is_empty()).then_some(ObjectWindow { before, after })
    }
}

impl ProofCache {
    // One baseline plus three attempts each for globals and CSE.
    const LIMIT: usize = 2 * (1 + 3 + 3);

    fn get_with_rom(
        &mut self,
        program: &Program,
        rom_ram: Option<&[std::ops::Range<u16>]>,
    ) -> &Proof {
        if let Some(i) = self
            .entries
            .iter()
            .position(|entry| &entry.program == program && entry.rom_ram.as_deref() == rom_ram)
        {
            return &self.entries[i].proof;
        }
        let sizes: Vec<(String, usize)> = program
            .objects
            .iter()
            .map(|o| (o.name.clone(), o.data.len()))
            .collect();
        if self.object_sizes != sizes {
            self.object_sizes = sizes;
            self.bounds_cache.clear();
        }
        if self.entries.len() == Self::LIMIT {
            self.entries.pop_front();
        }
        let proof = prove(program, rom_ram, &mut self.bounds_cache);
        self.entries.push_back(CachedProof {
            program: program.clone(),
            rom_ram: rom_ram.map(<[std::ops::Range<u16>]>::to_vec),
            proof,
        });
        &self.entries.back().unwrap().proof
    }

    fn get(&mut self, program: &Program) -> &Proof {
        self.get_with_rom(program, None)
    }

    /// Export only the interface, independent of temporary IDs or
    /// instruction positions. A lowering that preserves the calls and
    /// their argument values can retain this even after rewriting a loop.
    pub(crate) fn parameter_windows(&mut self, program: &Program) -> ParameterWindows {
        let sizes = program
            .objects
            .iter()
            .filter(|o| !o.read_only)
            .map(|o| (o.name.as_str(), o.data.len()))
            .collect();
        let proof = self.get(program);
        program
            .functions
            .iter()
            .zip(&proof.parameters)
            .filter(|(f, _)| proof.bounded.contains(&f.name))
            .filter_map(|(f, params)| {
                let args: Vec<_> = params
                    .iter()
                    .map(|fact| fact.bounds.as_ref()?.window(&sizes))
                    .collect();
                args.iter()
                    .any(Option::is_some)
                    .then(|| (f.name.clone(), args))
            })
            .collect()
    }

    /// Direct and transitive writes must stay inside declared mutable
    /// objects. Numeric and private-frame aliases, unknown pointer writes
    /// and wrapping readonly addresses fail closed, even across calls.
    pub(crate) fn bounded_writes(&mut self, program: &Program) -> BTreeSet<String> {
        self.get(program).bounded.clone()
    }

    pub(crate) fn bounded_writes_with_rom(
        &mut self,
        program: &Program,
        rom_ram: Option<&[std::ops::Range<u16>]>,
    ) -> BTreeSet<String> {
        self.get_with_rom(program, rom_ram).bounded.clone()
    }

    /// Instruction positions of nonvolatile reads disjoint from callee
    /// storage, computed with the same converged facts as bounded writes.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn bounded_loads(
        &mut self,
        program: &Program,
    ) -> &BTreeMap<String, BTreeSet<usize>> {
        &self.get(program).selection.loads
    }

    pub(crate) fn selection_facts(
        &mut self,
        program: &Program,
        rom_ram: Option<&[std::ops::Range<u16>]>,
    ) -> &SelectionFacts {
        &self.get_with_rom(program, rom_ram).selection
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_bounds_and_known_bits_cover_every_two_point_input_set() {
        let f = Function {
            name: "facts".into(),
            params: vec![],
            return_type: None,
            locals: vec![],
            values: vec![ValueType::BYTE; 3],
            instructions: vec![],
        };
        let mut analysis = Analysis::new(&f, &[]);
        for left in 0..=255u32 {
            for other in 0..=255u32 {
                let mut fact = Fact::constant(left, 1);
                fact.join(&Fact::constant(other, 1));
                for operand in [0, 7, 8, 15, 127, 128, 240, 247, 248, 255] {
                    for op in [Binary::Add, Binary::And, Binary::Or] {
                        analysis.values[0].fact = fact.clone();
                        analysis.values[1].fact = Fact::constant(operand, 1);
                        analysis.step(
                            0,
                            &Inst::Binary {
                                dst: 2,
                                op,
                                lhs: 0,
                                rhs: 1,
                            },
                        );
                        let result = &analysis.values[2].fact;
                        for input in [left, other] {
                            let actual = match op {
                                Binary::Add => input.wrapping_add(operand) & 255,
                                Binary::And => input & operand,
                                Binary::Or => input | operand,
                                _ => unreachable!(),
                            };
                            assert!(
                                actual <= result.max,
                                "{left}/{other} {op:?} {operand}: {actual} > {}",
                                result.max
                            );
                            assert_eq!(actual & result.zero, 0);
                        }
                        // A finite upper bound need not itself satisfy known
                        // bits. In particular {7,8}&247 has max8, knownzero8.
                        // Shifting that result must not round the bound to0.
                        let result = result.clone();
                        for shift in [1, 3, 7] {
                            analysis.values[0].fact = result.clone();
                            analysis.values[1].fact = Fact::constant(shift, 1);
                            analysis.step(
                                1,
                                &Inst::Binary {
                                    dst: 2,
                                    op: Binary::Shl,
                                    lhs: 0,
                                    rhs: 1,
                                },
                            );
                            for input in [left, other] {
                                let intermediate = match op {
                                    Binary::Add => input.wrapping_add(operand) & 255,
                                    Binary::And => input & operand,
                                    Binary::Or => input | operand,
                                    _ => unreachable!(),
                                };
                                let actual = (intermediate << shift) & 255;
                                assert!(actual <= analysis.values[2].fact.max);
                                assert_eq!(actual & analysis.values[2].fact.zero, 0);
                            }
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn numeric_write_proof_needs_the_final_map_and_every_destination_byte() {
        let mut cache = ProofCache::default();
        let map = [0x200..0x300, 0x4000..0x4100];
        for (expr, safe) in [
            ("p", false),
            ("0x01feu", true),
            ("0x01ffu", false),
            ("0x0200u", false),
            ("0x02ffu", false),
            ("0x0300u", true),
            ("0x3fffu", false),
            ("0x4000u", false),
            ("0x4100u", true),
            ("0xffffu", false),
        ] {
            for qualifier in ["", "volatile"] {
                let source = format!(
                    "#include <stdint.h>\nvoid entry(uint16_t p) {{
                       *({qualifier} uint16_t *)({expr}) = 0x1234u;
                     }}"
                );
                let program = crate::c99::compile(&source, &[], &["entry".into()], true).unwrap();
                assert!(!cache.bounded_writes(&program).contains("entry"));
                assert_eq!(
                    cache
                        .bounded_writes_with_rom(&program, Some(&map))
                        .contains("entry"),
                    safe,
                    "{source}"
                );
                // Reuse the same cache and program with a different allocation.
                let moved = [0x100..0x5000, 0x8000..0x9000];
                assert!(!cache
                    .bounded_writes_with_rom(&program, Some(&moved))
                    .contains("entry"));
            }
        }
    }

    #[test]
    fn write_bounds_reject_readonly_wrap_and_overrun_but_accept_zero_fill() {
        let mut cache = ProofCache::default();
        for (read_only, offset, count, expected) in [
            (false, 0, 8, true),
            (false, 0, 9, false),
            (false, 7, 1, true),
            (false, 7, 2, false),
            (false, 65535, 1, false),
            (true, 0, 1, false),
            (true, 65535, 0, true),
        ] {
            let program = Program {
                objects: vec![Object {
                    placement: Default::default(),
                    name: "data".into(),
                    data: vec![0; 8],
                    relocations: vec![],
                    read_only,
                    alignment: 1,
                }],
                roots: vec!["entry".into()],
                functions: vec![Function {
                    name: "entry".into(),
                    params: vec![],
                    locals: vec![],
                    return_type: None,
                    values: vec![
                        ValueType::WORD,
                        ValueType::WORD,
                        ValueType::WORD,
                        ValueType::BYTE,
                        ValueType::WORD,
                    ],
                    instructions: vec![
                        Inst::Address {
                            dst: 0,
                            address: Address::Global("data".into()),
                        },
                        Inst::Const {
                            dst: 1,
                            value: offset,
                        },
                        Inst::Binary {
                            dst: 2,
                            op: Binary::Add,
                            lhs: 0,
                            rhs: 1,
                        },
                        Inst::Const { dst: 3, value: 1 },
                        Inst::Const {
                            dst: 4,
                            value: count,
                        },
                        Inst::Fill {
                            address: 2,
                            value: 3,
                            count: 4,
                        },
                        Inst::Return(None),
                    ],
                }],
            };
            assert_eq!(
                cache.bounded_writes(&program).contains("entry"),
                expected,
                "readonly={read_only},offset={offset},count={count}"
            );
        }
    }
    #[test]
    fn control_flow_recipe_requires_definition_on_every_path() {
        let mut cache = ProofCache::default();
        for dominates in [false, true] {
            let mut code = vec![Inst::Const { dst: 0, value: 1 }];
            if dominates {
                code.push(Inst::Address {
                    dst: 1,
                    address: Address::Global("data".into()),
                });
            }
            code.extend([
                Inst::Branch {
                    condition: 0,
                    yes: 1,
                    no: 2,
                },
                Inst::Label(1),
            ]);
            if !dominates {
                code.push(Inst::Address {
                    dst: 1,
                    address: Address::Global("data".into()),
                });
            }
            code.extend([
                Inst::Jump(3),
                Inst::Label(2),
                Inst::Jump(3),
                Inst::Label(3),
                Inst::Const { dst: 2, value: 7 },
                Inst::Store {
                    address: 1,
                    src: 2,
                    volatile: false,
                },
                Inst::Return(None),
            ]);
            let program = Program {
                objects: vec![Object {
                    placement: Default::default(),
                    name: "data".into(),
                    data: vec![0; 1],
                    relocations: vec![],
                    read_only: false,
                    alignment: 1,
                }],
                roots: vec!["entry".into()],
                functions: vec![Function {
                    name: "entry".into(),
                    params: vec![],
                    locals: vec![],
                    return_type: None,
                    values: vec![ValueType::BYTE, ValueType::WORD, ValueType::BYTE],
                    instructions: code,
                }],
            };
            assert_eq!(cache.bounded_writes(&program).contains("entry"), dominates);
        }
    }

    fn product_fact(width: u16, left: Fact, right: Fact) -> Fact {
        let function = Function {
            name: "product".into(),
            params: vec![],
            return_type: None,
            locals: vec![],
            values: vec![
                ValueType {
                    size: width,
                    signed: false
                };
                3
            ],
            instructions: vec![],
        };
        let mut analysis = Analysis::new(&function, &[]);
        analysis.values[0].fact = left;
        analysis.values[1].fact = right;
        analysis.step(
            0,
            &Inst::Binary {
                dst: 2,
                op: Binary::Mul,
                lhs: 0,
                rhs: 1,
            },
        );
        analysis.values[2].fact.clone()
    }

    #[test]
    fn product_bounds_cover_all_byte_operand_ranges_and_both_dynamic_operands() {
        for width in [1, 2, 4] {
            for left in 0..=255u32 {
                for right in 0..=255u32 {
                    let mut a = Fact::unknown(width);
                    let mut b = Fact::unknown(width);
                    a.max = left;
                    b.max = right;
                    let fact = product_fact(width, a, b);
                    let product = left * right;
                    let expected = if product <= mask(width) {
                        product
                    } else {
                        mask(width)
                    };
                    assert_eq!(fact.max, expected, "width{width},max{left}*{right}");
                    for x in [0, left / 2, left] {
                        for y in [0, right / 2, right] {
                            let value = (x * y) & mask(width);
                            assert!(value <= fact.max);
                            assert_eq!(value & fact.zero, 0);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn product_bounds_keep_wrapping_words_dwords_and_zero_identity_sound() {
        let edges = [
            0,
            1,
            2,
            127,
            128,
            255,
            256,
            32767,
            32768,
            65535,
            65536,
            0x7fff_ffff,
            0x8000_0000,
            u32::MAX,
        ];
        for width in [1, 2, 4] {
            let limit = mask(width);
            for left in edges.into_iter().filter(|v| *v <= limit) {
                for right in edges.into_iter().filter(|v| *v <= limit) {
                    for constant in [false, true] {
                        let mut a = Fact::unknown(width);
                        a.max = left;
                        let mut b = Fact::unknown(width);
                        b.max = right;
                        if constant {
                            b = Fact::constant(right, width);
                        }
                        let fact = product_fact(width, a, b);
                        let maximum = u64::from(left) * u64::from(right);
                        assert_eq!(
                            fact.max,
                            if maximum <= u64::from(limit) {
                                maximum as u32
                            } else {
                                limit
                            }
                        );
                        for x in [0, left / 2, left] {
                            for y in [0, right / 2, right] {
                                if constant && y != right {
                                    continue;
                                }
                                let value = (u64::from(x) * u64::from(y)) as u32 & limit;
                                assert!(value <= fact.max);
                                assert_eq!(value & fact.zero, 0);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn unbounded_leaf_invalidates_its_whole_chain_in_either_function_order() {
        let mut source = String::from(
            "#include <stdint.h>\nuint8_t output[4];\n\
             static void leaf(uint8_t *p) { *p = 23u; }\n\
             static void store(uint8_t i) { output[i] = 42u; }\n",
        );
        let mut prior = String::from("leaf");
        for i in 0..40 {
            source.push_str(&format!(
                "static void hop{i}(uint8_t *p) {{ {prior}(p); }}\n"
            ));
            prior = format!("hop{i}");
        }
        source.push_str(&format!(
            "void entry(uint8_t *p) {{ {prior}(p); }}\nvoid bounded(void) {{ store(3u); }}"
        ));
        let mut program =
            super::super::compile(&source, &[], &["entry".into(), "bounded".into()], false)
                .unwrap();
        for _ in 0..2 {
            let mut cache = ProofCache::default();
            let bounded = cache.bounded_writes(&program);
            assert!(bounded.contains("bounded") && bounded.contains("store"));
            assert_eq!(bounded.len(), 2);
            assert!(!cache
                .selection_facts(&program, None)
                .operand_maxima
                .contains_key("entry"));
            program.functions.reverse();
        }
    }

    #[test]
    fn field_addresses_keep_only_unrelated_parameters_immutable() {
        let p = super::super::compile(
            r#"
            #include <stdint.h>
            typedef struct { uint8_t lo, hi; } pair;
            uint8_t output[4];
            static void move(uint8_t i, pair p) {
                p.hi += 1u;
                output[i] = p.hi;
            }
            void entry(pair p) { move(3u, p); }
        "#,
            &[],
            &["entry".into()],
            false,
        )
        .unwrap();
        let f = p.functions.iter().find(|f| f.name == "move").unwrap();
        let (definitions, escaped) = metadata(f);
        let facts = local_accesses(f, &definitions, &escaped).unwrap();
        assert!(facts.fields && facts.immutable[f.params[0]] && !facts.immutable[f.params[1]]);
        assert!(isolated_locals(f) && !direct_locals(f));
        assert!(ProofCache::default().bounded_writes(&p).contains("move"));
        let (at, address) = f
            .instructions
            .windows(3)
            .enumerate()
            .find_map(|(at, group)| {
                if let [Inst::Address {
                    address: Address::Local(l),
                    ..
                }, Inst::Const { value: 1, .. }, Inst::Binary {
                    dst,
                    op: Binary::Add,
                    ..
                }] = group
                {
                    if *l == f.params[1] {
                        return Some((at + 1, *dst));
                    }
                }
                None
            })
            .unwrap();
        for offset in [2, 65535] {
            let mut bad = f.clone();
            let Inst::Const { value, .. } = &mut bad.instructions[at] else {
                unreachable!()
            };
            *value = offset;
            assert!(!isolated_locals(&bad));
        }
        let Inst::Const { dst: word, .. } = f.instructions[at] else {
            unreachable!()
        };
        for use_ in [
            Inst::Call {
                dst: None,
                function: "escape".into(),
                args: vec![address],
            },
            Inst::Store {
                address,
                src: address,
                volatile: false,
            },
            Inst::Const {
                dst: address,
                value: 0,
            },
            Inst::Store {
                address,
                src: word,
                volatile: false,
            },
        ] {
            let mut bad = f.clone();
            bad.instructions.push(use_);
            assert!(!isolated_locals(&bad));
        }
    }

    #[test]
    fn private_arguments_follow_results_that_change_in_later_rounds() {
        // Entry's inputs never change. Its first callee supplies a bound,
        // then the second inherits it as a parameter and returns it. Only
        // a later visit to entry can forward that return to publish.
        for (len, bounded) in [(8, true), (7, false)] {
            let src = format!(
                "#include <stdint.h>\nuint8_t input, out[{len}];
                 static uint8_t limit(void) {{ return input & 7u; }}
                 static uint8_t pass(uint8_t x) {{ return x; }}
                 static void publish(uint8_t i) {{ out[i] = 1u; }}
                 void entry(void) {{ publish(pass(limit())); }}"
            );
            // Keep the call graph intact for this analysis test.
            let program = crate::c99::compile(&src, &[], &["entry".into()], false).unwrap();
            let entry = program
                .functions
                .iter()
                .find(|f| f.name == "entry")
                .unwrap();
            let calls: Vec<_> = entry
                .instructions
                .iter()
                .filter_map(|inst| match inst {
                    Inst::Call { function, .. } => Some(function.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(calls, ["limit", "pass", "publish"]);
            let safe = ProofCache::default().bounded_writes(&program);
            assert_eq!(safe.contains("publish"), bounded);
            assert_eq!(safe.contains("entry"), bounded);
        }
    }

    #[test]
    fn rejected_callers_cannot_forward_bounds_across_an_unknown_write() {
        for (body, expected) in [
            ("if (i >= 8u) return; fill(p);", false),
            ("if (i >= 8u) return; fill(out);", true),
            ("fill(p); if (i >= 8u) return;", true),
        ] {
            let src = format!(
                "#include <stdint.h>\nuint8_t out[8];
                 void fill(uint8_t *p) {{
                     uint8_t j;
                     for (j=0; j<2u; ++j) p[j]=9u;
                 }}
                 static void publish(uint8_t i) {{ out[i]=1u; }}
                 void entry(uint8_t *p, uint8_t i) {{ {body} publish(i); }}"
            );
            let p = crate::c99::compile(&src, &[], &["entry".into()], true).unwrap();
            let entry = p.functions.iter().find(|f| f.name == "entry").unwrap();
            for name in ["fill", "publish"] {
                assert!(entry
                    .instructions
                    .iter()
                    .any(|i| matches!(i, Inst::Call { function, .. } if function == name)));
            }
            assert_eq!(
                ProofCache::default().bounded_writes(&p).contains("publish"),
                expected,
                "{body}"
            );
        }
    }

    #[test]
    fn only_a_guard_on_the_actual_word_index_can_bound_an_access() {
        for (body, expected) in [
            ("if (i < 512u) out[i] = 1u;", true),
            ("if (i <= 512u) out[i] = 1u;", false),
            ("if (i < 512u) out[i+1u] = 1u;", false),
            ("if (i < 512u) ++i; out[i] = 1u;", false),
            ("if (i >= 512u) return; out[i] = 1u;", true),
            ("/*@ assume(i < 512u); @*/ out[i] = 1u;", true),
            ("/*@ assume(i < 513u); @*/ out[i] = 1u;", false),
            ("/*@ assume(i < 512u); @*/ out[i+1u] = 1u;", false),
            ("/*@ assume(i < 512u); @*/ ++i; out[i] = 1u;", false),
            ("if (i) { /*@ assume(i < 512u); @*/ } out[i] = 1u;", true),
            ("if (!i) { /*@ assume(i < 512u); @*/ } out[i] = 1u;", false),
        ] {
            let src =
                format!("#include <stdint.h>\nuint8_t out[512]; void entry(uint16_t i) {{{body}}}");
            let p = crate::c99::compile(&src, &[], &["entry".into()], true).unwrap();
            assert_eq!(
                ProofCache::default().bounded_writes(&p).contains("entry"),
                expected,
                "{body}"
            );
        }
    }

    fn product_write_program(source: ValueType, scale: u32, extent: usize) -> Program {
        Program {
            objects: vec![
                Object {
                    placement: Default::default(),
                    name: "index".into(),
                    data: vec![0; usize::from(source.size)],
                    relocations: vec![],
                    read_only: false,
                    alignment: 1,
                },
                Object {
                    placement: Default::default(),
                    name: "buffer".into(),
                    data: vec![0; extent],
                    relocations: vec![],
                    read_only: false,
                    alignment: 1,
                },
            ],
            roots: vec!["entry".into()],
            functions: vec![Function {
                name: "entry".into(),
                params: vec![],
                locals: vec![],
                return_type: None,
                values: vec![
                    ValueType::WORD,
                    source,
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::BYTE,
                    ValueType::WORD,
                    ValueType::WORD,
                ],
                instructions: vec![
                    Inst::Address {
                        dst: 0,
                        address: Address::Global("index".into()),
                    },
                    Inst::Load {
                        dst: 1,
                        address: 0,
                        volatile: false,
                    },
                    Inst::Cast {
                        dst: 2,
                        src: 1,
                        boolean: false,
                    },
                    Inst::Const {
                        dst: 3,
                        value: scale,
                    },
                    Inst::Binary {
                        dst: 4,
                        op: Binary::Mul,
                        lhs: 2,
                        rhs: 3,
                    },
                    Inst::Address {
                        dst: 5,
                        address: Address::Global("buffer".into()),
                    },
                    Inst::Binary {
                        dst: 6,
                        op: Binary::Add,
                        lhs: 5,
                        rhs: 4,
                    },
                    Inst::Const { dst: 7, value: 13 },
                    Inst::Store {
                        address: 6,
                        src: 7,
                        volatile: false,
                    },
                    Inst::Const { dst: 8, value: 1 },
                    Inst::Binary {
                        dst: 9,
                        op: Binary::Add,
                        lhs: 6,
                        rhs: 8,
                    },
                    Inst::Store {
                        address: 9,
                        src: 7,
                        volatile: false,
                    },
                    Inst::Return(None),
                ],
            }],
        }
    }

    #[test]
    fn trials_reuse_equal_ir_and_recheck_in_place_rewrites() {
        let mut cache = ProofCache::default();
        let mut program = product_write_program(ValueType::BYTE, 2, 512);
        let original = program.clone();
        optimize(&program, &mut cache);
        forward_plans(&original, &mut cache);
        assert!(cache.bounded_writes(&original).contains("entry"));
        assert_eq!(cache.entries.len(), 1);

        program.objects[1].data.pop();
        assert!(!cache.bounded_writes(&program).contains("entry"));
        program.objects[1].data.push(0);
        for scale in 3..(3 + ProofCache::LIMIT as u32) {
            program.functions[0].instructions[3] = Inst::Const {
                dst: 3,
                value: scale,
            };
            assert!(!cache.bounded_writes(&program).contains("entry"));
        }
        assert_eq!(cache.entries.len(), ProofCache::LIMIT);
        assert!(cache.bounded_writes(&original).contains("entry"));
        assert_eq!(cache.entries.len(), ProofCache::LIMIT);
    }

    #[test]
    fn scaled_byte_write_proofs_keep_signed_casts_extents_and_alias_barriers() {
        let mut cache = ProofCache::default();
        for (source, scale, extent, expected) in [
            (ValueType::BYTE, 2, 512, true),
            (ValueType::BYTE, 2, 511, false),
            (ValueType::BYTE, 0, 2, true),
            (ValueType::BYTE, 1, 257, true),
            (ValueType::BYTE, 256, 512, false),
            (ValueType::WORD, 2, 512, false),
            (
                ValueType {
                    size: 1,
                    signed: true,
                },
                2,
                512,
                false,
            ),
        ] {
            let program = product_write_program(source, scale, extent);
            verify::verify(&program).unwrap();
            assert_eq!(
                cache.bounded_writes(&program).contains("entry"),
                expected,
                "source{source:?},scale{scale},extent{extent}"
            );
            assert_eq!(
                cache
                    .selection_facts(&program, None)
                    .operand_maxima
                    .contains_key("entry"),
                expected,
                "unbounded writes cannot justify preserving local offsets"
            );
        }
        for mode in 0..4 {
            let mut program = product_write_program(ValueType::BYTE, 2, 512);
            let function = &mut program.functions[0];
            let pointer = function.values.len();
            function.values.extend([ValueType::WORD, ValueType::WORD]);
            let mutation = if mode == 0 {
                vec![Inst::Const { dst: 2, value: 300 }]
            } else if mode == 1 {
                vec![
                    Inst::Address {
                        dst: pointer,
                        address: Address::Value(2),
                    },
                    Inst::Const {
                        dst: pointer + 1,
                        value: 300,
                    },
                    Inst::Store {
                        address: pointer,
                        src: pointer + 1,
                        volatile: false,
                    },
                ]
            } else if mode == 2 {
                vec![
                    Inst::Const {
                        dst: pointer,
                        value: 512,
                    },
                    Inst::Const {
                        dst: pointer + 1,
                        value: 300,
                    },
                    Inst::Store {
                        address: pointer,
                        src: pointer + 1,
                        volatile: false,
                    },
                ]
            } else {
                // A control edge may invalidate a mutable captured operand;
                // its initial byte range must not survive the later word def.
                vec![
                    Inst::Jump(10),
                    Inst::Label(10),
                    Inst::Const { dst: 2, value: 300 },
                ]
            };
            function.instructions.splice(3..3, mutation);
            verify::verify(&program).unwrap();
            assert!(
                !cache.bounded_writes(&program).contains("entry"),
                "mutation{mode}"
            );
        }
    }
}
