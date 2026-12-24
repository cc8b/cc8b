//! Flow-sensitive scalar facts for the native, memory-aware IR.
//!
//! Values are mutable, so facts belong to a program point. Predicate recipes
//! are invalidated whenever an operand is overwritten; memory refinements are
//! attached only to still-current loads and stores. Checks always see the state
//! before their own refinement. Loop joins widen instead of trusting the first trip.
use super::call_graph::CallGraph;
use super::ir::*;
use super::verify::{destination, escaped_values};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

fn scalar(ty: ValueType) -> bool {
    matches!(ty.size, 1 | 2 | 4)
}
fn mask(ty: ValueType) -> u32 {
    match ty.size {
        1 => 255,
        2 => 65535,
        _ => u32::MAX,
    }
}
pub(super) fn limits(ty: ValueType) -> (i64, i64) {
    if ty.signed && scalar(ty) {
        let sign = 1i64 << (ty.size * 8 - 1);
        (-sign, sign - 1)
    } else {
        (0, i64::from(mask(ty)))
    }
}
fn numeric(bits: u32, ty: ValueType) -> i64 {
    let value = i64::from(bits & mask(ty));
    if ty.signed && value & (1i64 << (ty.size * 8 - 1)) != 0 {
        value - (1i64 << (ty.size * 8))
    } else {
        value
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fact {
    lo: i64,
    hi: i64,
    /// The endpoints and every possible value agree modulo this positive
    /// stride. A stride of one gives an ordinary inclusive interval.
    stride: i64,
    zero: u32,
    one: u32,
}

fn gcd(mut a: i64, mut b: i64) -> i64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

impl Fact {
    fn full(ty: ValueType) -> Self {
        let (lo, hi) = limits(ty);
        Self {
            lo,
            hi,
            stride: 1,
            zero: 0,
            one: 0,
        }
    }
    fn bounded(lo: i64, hi: i64, ty: ValueType) -> Self {
        let (min, max) = limits(ty);
        if lo < min || hi > max || lo > hi {
            return Self::full(ty);
        }
        let mut result = Self {
            lo,
            hi,
            stride: 1,
            zero: 0,
            one: 0,
        };
        // Numeric ordering and bit-pattern ordering agree except across zero
        // for signed integers. A common prefix gives additional known bits.
        if lo >= 0 || hi < 0 {
            let a = lo as u32 & mask(ty);
            let b = hi as u32 & mask(ty);
            let low = through_high_bit(a ^ b);
            result.one = a & !low;
            result.zero = !a & !low & mask(ty);
        }
        result
    }
    fn exact(bits: u32, ty: ValueType) -> Self {
        let value = numeric(bits, ty);
        Self::bounded(value, value, ty)
    }
    fn constant(self) -> Option<i64> {
        (self.lo == self.hi).then_some(self.lo)
    }
    /// A constant imposes no restriction on the common spacing. For
    /// example, joining 0 with 3 starts a stride-three induction variable.
    fn spacing(self) -> i64 {
        if self.lo == self.hi {
            0
        } else {
            self.stride
        }
    }

    fn common_spacing(self, other: Self) -> i64 {
        let a = self.spacing();
        let b = other.spacing();
        if a == 1 || b == 1 {
            1
        } else {
            gcd(a, b)
        }
    }

    /// Clip to members of the progression, including when the interval
    /// extends below the starting point during descending-loop widening.
    fn align(lo: i64, hi: i64, origin: i64, stride: i64) -> (i64, i64) {
        if stride == 1 {
            return (lo, hi);
        }
        (
            lo + (origin - lo).rem_euclid(stride),
            hi - (hi - origin).rem_euclid(stride),
        )
    }
    /// For every bit of the operation at least one operand must be zero.
    /// This also holds for noncontiguous masks, in either operand order.
    fn disjoint_bits(self, other: Self, ty: ValueType) -> bool {
        (self.zero | other.zero) & mask(ty) == mask(ty)
    }
    fn truth(self) -> Option<bool> {
        if self.lo == 0 && self.hi == 0 {
            Some(false)
        } else if self.lo > 0 || self.hi < 0 || self.one != 0 {
            Some(true)
        } else {
            None
        }
    }
    fn from_bits(zero: u32, one: u32, ty: ValueType) -> Self {
        let zero = zero & mask(ty);
        let one = one & mask(ty);
        let sign = 1u32 << (ty.size.min(4) * 8 - 1);
        let (lo, hi) = if !ty.signed || zero & sign != 0 {
            (i64::from(one), i64::from(mask(ty) & !zero))
        } else if one & sign != 0 {
            (numeric(one, ty), numeric(mask(ty) & !zero, ty))
        } else {
            limits(ty)
        };
        Self {
            lo,
            hi,
            stride: 1,
            zero,
            one,
        }
    }
    fn intersect(self, other: Self, ty: ValueType) -> Option<Self> {
        let zero = self.zero | other.zero;
        let one = self.one | other.one;
        if zero & one != 0 {
            return None;
        }
        let bits = Self::from_bits(zero, one, ty);
        let lo = self.lo.max(other.lo).max(bits.lo);
        let hi = self.hi.min(other.hi).min(bits.hi);
        // Either progression contains every possible intersection. Keep
        // just the sparser one when both operands carry nontrivial strides.
        let source = if self.stride >= other.stride {
            self
        } else {
            other
        };
        let (lo, hi) = Self::align(lo, hi, source.lo, source.stride);
        if lo > hi {
            return None;
        }
        let bounds = Self::bounded(lo, hi, ty);
        Some(Self {
            lo,
            hi,
            stride: if lo == hi { 1 } else { source.stride },
            zero: zero | bounds.zero,
            one: one | bounds.one,
        })
    }
    fn join(self, other: Self, ty: ValueType, widen: bool) -> Self {
        if self == other {
            return self;
        }
        let (min, max) = limits(ty);
        // The union may have a finer spacing than either incoming edge.
        // Include the distance between origins so a second starting residue
        // or a wraparound can weaken the proof on any backedge.
        let spacing = self.common_spacing(other);
        let stride = if spacing == 1 {
            1
        } else {
            gcd(spacing, (self.lo - other.lo).abs()).max(1)
        };
        let lo = if widen && other.lo < self.lo {
            min
        } else {
            self.lo.min(other.lo)
        };
        let hi = if widen && other.hi > self.hi {
            max
        } else {
            self.hi.max(other.hi)
        };
        let (lo, hi) = Self::align(lo, hi, self.lo, stride);
        Self {
            lo,
            hi,
            stride,
            zero: self.zero & other.zero,
            one: self.one & other.one,
        }
    }
}

fn cast(value: Fact, from: ValueType, to: ValueType, boolean: bool) -> Fact {
    if boolean {
        return value
            .truth()
            .map_or(Fact::bounded(0, 1, to), |v| Fact::exact(u32::from(v), to));
    }
    if let Some(value) = value.constant() {
        return Fact::exact(value as u32, to);
    }
    let modulus = 1i64 << (to.size * 8);
    let mut result = Fact::full(to);
    // A cast is a numeric identity if its entire source range fits. Otherwise
    // retain an interval only when modular truncation has a single segment.
    let (min, max) = limits(to);
    if value.lo >= min && value.hi <= max {
        result = Fact::bounded(value.lo, value.hi, to);
        result.stride = value.stride;
    } else if value.lo.div_euclid(modulus) == value.hi.div_euclid(modulus) {
        let lo = numeric(value.lo as u32, to);
        let hi = numeric(value.hi as u32, to);
        if lo <= hi {
            result = Fact::bounded(lo, hi, to);
        }
    }
    let retained = mask(from) & mask(to);
    let mut zero = value.zero & retained;
    let mut one = value.one & retained;
    if to.size > from.size {
        if !from.signed || value.lo >= 0 {
            zero |= mask(to) & !mask(from);
        } else if value.hi < 0 {
            one |= mask(to) & !mask(from);
        }
    }
    result
        .intersect(Fact::from_bits(zero, one, to), to)
        .unwrap_or(Fact::full(to))
}

fn comparison(op: Binary, a: Fact, b: Fact) -> Option<bool> {
    use Binary::*;
    let unequal = a.hi < b.lo || b.hi < a.lo || a.one & b.zero != 0 || b.one & a.zero != 0;
    match op {
        Eq if unequal => Some(false),
        Ne if unequal => Some(true),
        Eq if a.constant().is_some() && a.constant() == b.constant() => Some(true),
        Ne if a.constant().is_some() && a.constant() == b.constant() => Some(false),
        Lt if a.hi < b.lo => Some(true),
        Lt if a.lo >= b.hi => Some(false),
        Le if a.hi <= b.lo => Some(true),
        Le if a.lo > b.hi => Some(false),
        Gt => comparison(Lt, b, a),
        Ge => comparison(Le, b, a),
        _ => None,
    }
}
pub(super) fn is_comparison(op: Binary) -> bool {
    matches!(
        op,
        Binary::Eq | Binary::Ne | Binary::Lt | Binary::Le | Binary::Gt | Binary::Ge
    )
}
/// Saturate every bit through the highest set bit, including that bit.
fn through_high_bit(bits: u32) -> u32 {
    u32::MAX.checked_shr(bits.leading_zeros()).unwrap_or(0)
}

/// The greatest OR of two nonnegative integers bounded by a and b.
/// Above the highest shared one, clearing any set bit of the bounds loses
/// the corresponding bit of the result. At that shared bit one operand can
/// drop its bit and fill every lower bit. XOR has the same upper bound.
fn maximum_or(a: u32, b: u32) -> u32 {
    a | b | through_high_bit(a & b)
}

fn low_zero_prefix(zero: u32) -> u32 {
    let tz = zero.trailing_ones();
    if tz >= 32 {
        u32::MAX
    } else {
        (1u32 << tz) - 1
    }
}
fn binary(op: Binary, a: Fact, b: Fact, ty: ValueType, result: ValueType) -> Fact {
    use Binary::*;
    if is_comparison(op) {
        return comparison(op, a, b).map_or(Fact::bounded(0, 1, result), |v| {
            Fact::exact(u32::from(v), result)
        });
    }
    let bounded = |lo: i128, hi: i128| {
        let (min, max) = limits(ty);
        if lo >= i128::from(min) && hi <= i128::from(max) {
            Fact::bounded(lo as i64, hi as i64, ty)
        } else {
            Fact::full(ty)
        }
    };
    let modular_bounded = |lo: i128, hi: i128| {
        // Sums, differences and products of congruent inputs stay
        // congruent. Subtracting the same modulus from every result also
        // preserves the spacing. A split at a wrap loses that guarantee.
        let segment = |lo: i64, hi: i64| {
            let mut base = Fact::bounded(lo, hi, ty);
            base.stride = a.common_spacing(b).max(1);
            base
        };
        let (min, max) = limits(ty);
        if lo >= i128::from(min) && hi <= i128::from(max) {
            return segment(lo as i64, hi as i64);
        }
        if !ty.signed && scalar(ty) && lo <= hi {
            let modulus = 1i128 << (u32::from(ty.size) * 8);
            if lo.div_euclid(modulus) == hi.div_euclid(modulus) {
                return segment(lo.rem_euclid(modulus) as i64, hi.rem_euclid(modulus) as i64);
            }
        }
        Fact::full(ty)
    };
    let with_bits = |base: Fact, zero: u32, one: u32| {
        base.intersect(Fact::from_bits(zero, one, ty), ty)
            .unwrap_or(base)
    };
    let sum = || {
        modular_bounded(
            i128::from(a.lo) + i128::from(b.lo),
            i128::from(a.hi) + i128::from(b.hi),
        )
    };
    let nonnegative = a.lo >= 0 && b.lo >= 0;
    let or_limit = || i64::from(maximum_or(a.hi as u32, b.hi as u32));
    match op {
        // When no bit can generate a carry, all three operations have
        // the same result. Keep interval bounds as well as known bits so
        // selecting an OR cannot weaken a subsequent range proof.
        Add | Or | Xor if a.disjoint_bits(b, ty) => {
            // An interval endpoint need not satisfy the mask. In that
            // case adding the two upper bounds can overestimate the OR.
            let base = if nonnegative {
                Fact::bounded(a.lo + b.lo, or_limit(), ty)
            } else {
                sum()
            };
            with_bits(base, a.zero & b.zero, a.one | b.one)
        }
        Add => {
            let ma = low_zero_prefix(a.zero);
            let mb = low_zero_prefix(b.zero);
            with_bits(
                sum(),
                (a.zero & mb) | (b.zero & ma),
                (a.one & mb) | (b.one & ma),
            )
        }
        Sub => {
            let base = modular_bounded(
                i128::from(a.lo) - i128::from(b.hi),
                i128::from(a.hi) - i128::from(b.lo),
            );
            let mb = low_zero_prefix(b.zero);
            with_bits(base, a.zero & mb, a.one & mb)
        }
        Mul => {
            let products = [
                i128::from(a.lo) * i128::from(b.lo),
                i128::from(a.lo) * i128::from(b.hi),
                i128::from(a.hi) * i128::from(b.lo),
                i128::from(a.hi) * i128::from(b.hi),
            ];
            let base = modular_bounded(
                *products.iter().min().unwrap(),
                *products.iter().max().unwrap(),
            );
            let tz = (a.zero.trailing_ones() + b.zero.trailing_ones()).min(32);
            let low_zeros = if tz >= 32 { u32::MAX } else { (1u32 << tz) - 1 };
            with_bits(base, low_zeros, 0)
        }
        And if nonnegative => with_bits(
            Fact::bounded(0, a.hi.min(b.hi), ty),
            a.zero | b.zero,
            a.one & b.one,
        ),
        Or if nonnegative => with_bits(
            Fact::bounded(a.lo.max(b.lo), or_limit(), ty),
            a.zero & b.zero,
            a.one | b.one,
        ),
        Xor if nonnegative => with_bits(
            Fact::bounded(0, or_limit(), ty),
            (a.zero & b.zero) | (a.one & b.one),
            (a.zero & b.one) | (a.one & b.zero),
        ),
        And => Fact::from_bits(a.zero | b.zero, a.one & b.one, ty),
        Or => Fact::from_bits(a.zero & b.zero, a.one | b.one, ty),
        Xor => Fact::from_bits(
            (a.zero & b.zero) | (a.one & b.one),
            (a.zero & b.one) | (a.one & b.zero),
            ty,
        ),
        Div if b.lo > 0 || b.hi < 0 => {
            let quotients = [a.lo / b.lo, a.lo / b.hi, a.hi / b.lo, a.hi / b.hi];
            bounded(
                i128::from(*quotients.iter().min().unwrap()),
                i128::from(*quotients.iter().max().unwrap()),
            )
        }
        Mod if b.lo > 0 || b.hi < 0 => {
            if let (Some(a), Some(b)) = (a.constant(), b.constant()) {
                return Fact::exact((a % b) as u32, ty);
            }
            let maximum = b.lo.abs().max(b.hi.abs()) - 1;
            Fact::bounded(
                if a.lo >= 0 { 0 } else { a.lo.max(-maximum) },
                if a.hi <= 0 { 0 } else { a.hi.min(maximum) },
                ty,
            )
        }
        Shl if b.lo >= 0 && b.hi < i64::from(ty.size * 8) => {
            let base = if a.lo >= 0 {
                bounded(i128::from(a.lo) << b.lo, i128::from(a.hi) << b.hi)
            } else {
                Fact::full(ty)
            };
            let shift_lo = b.lo as u32;
            let mut zero = if shift_lo >= 32 {
                u32::MAX
            } else {
                (1u32 << shift_lo) - 1
            };
            let mut one = 0;
            if b.lo == b.hi {
                zero |= a.zero.wrapping_shl(shift_lo);
                one |= a.one.wrapping_shl(shift_lo);
            }
            with_bits(base, zero, one)
        }
        Shr if b.lo >= 0 && b.hi < i64::from(ty.size * 8) => {
            let values = [a.lo >> b.lo, a.lo >> b.hi, a.hi >> b.lo, a.hi >> b.hi];
            Fact::bounded(
                *values.iter().min().unwrap(),
                *values.iter().max().unwrap(),
                ty,
            )
        }
        _ => Fact::full(ty),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Object {
    Local(LocalId),
    Global(String),
    Value(ValueId),
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Pointer {
    object: Object,
    // Inclusive offsets in the same object. A range can invalidate facts
    // about a write, but only a singleton can identify a stored value.
    first: u16,
    last: u16,
}
impl Pointer {
    fn base(object: Object) -> Self {
        Self {
            object,
            first: 0,
            last: 0,
        }
    }

    /// Different trips through a conditional can reach the join with
    /// different offsets into the same object. Keep their union so a store
    /// invalidates the entire possible span. Context::cell still checks
    /// the width and extent, and only singletons can supply a value.
    fn join(&self, incoming: &Self, widen: bool) -> Option<Self> {
        if self.object != incoming.object {
            return None;
        }
        let first = self.first.min(incoming.first);
        let last = self.last.max(incoming.last);
        // A loop-carried pointer can grow on every trip. Give up the
        // object proof on expansion at a widening edge.
        if widen && (first != self.first || last != self.last) {
            return None;
        }
        Some(Self {
            object: self.object.clone(),
            first,
            last,
        })
    }

    fn shifted(&self, offset: Fact, subtract: bool) -> Option<Self> {
        let (lo, hi) = if subtract {
            (-offset.hi, -offset.lo)
        } else {
            (offset.lo, offset.hi)
        };
        // Do not turn wrapped or negative offsets into a disjointness proof.
        Some(Self {
            object: self.object.clone(),
            first: u16::try_from(i64::from(self.first) + lo).ok()?,
            last: u16::try_from(i64::from(self.last) + hi).ok()?,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Cell {
    pointer: Pointer,
    size: u16,
    signed: bool,
}
impl Cell {
    fn exact(&self) -> bool {
        self.pointer.first == self.pointer.last
    }

    fn ty(&self) -> ValueType {
        ValueType {
            size: self.size,
            signed: self.signed,
        }
    }
    fn overlaps(&self, other: &Self) -> bool {
        self.pointer.object == other.pointer.object
            && u32::from(self.pointer.first) < u32::from(other.pointer.last) + u32::from(other.size)
            && u32::from(other.pointer.first) < u32::from(self.pointer.last) + u32::from(self.size)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Expr {
    Alias(ValueId),
    Cast(ValueId),
    Truth(ValueId),
    Not(ValueId),
    Mask(ValueId, u32),
    Compare(Binary, ValueId, ValueId),
}
impl Expr {
    fn reads(&self, value: ValueId) -> bool {
        match self {
            Self::Compare(_, a, b) => *a == value || *b == value,
            Self::Alias(v) | Self::Cast(v) | Self::Truth(v) | Self::Not(v) | Self::Mask(v, _) => {
                *v == value
            }
        }
    }
}
// Most control-flow edges change a small subset of the current values.
// Keep untouched pages shared across the work list and the final replay.
// Sharing only skips identical values, never a join or a widening decision.
const PAGE: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Values<T>(Vec<Rc<[T]>>);

impl<T> Values<T> {
    fn new(n: usize, init: impl Fn(usize) -> T) -> Self {
        Self(
            (0..n)
                .step_by(PAGE)
                .map(|i| (i..n.min(i + PAGE)).map(&init).collect())
                .collect(),
        )
    }

    fn iter(&self) -> impl Iterator<Item = &T> {
        self.0.iter().flat_map(|page| page.iter())
    }
}

impl<T> std::ops::Index<ValueId> for Values<T> {
    type Output = T;
    fn index(&self, i: ValueId) -> &T {
        &self.0[i / PAGE][i % PAGE]
    }
}

impl<T: Clone> std::ops::IndexMut<ValueId> for Values<T> {
    fn index_mut(&mut self, i: ValueId) -> &mut T {
        &mut Rc::make_mut(&mut self.0[i / PAGE])[i % PAGE]
    }
}

impl<T: Clone + Eq> Values<T> {
    fn join(&mut self, other: &Self, merge: impl Fn(usize, &T, &T) -> T) -> bool {
        let mut changed = false;
        for (page, (old, new)) in self.0.iter_mut().zip(&other.0).enumerate() {
            if Rc::ptr_eq(old, new) {
                continue;
            }
            for (i, item) in new.iter().enumerate() {
                if old[i] != *item {
                    let next = merge(page * PAGE + i, &old[i], item);
                    if next != old[i] {
                        Rc::make_mut(old)[i] = next;
                        changed = true;
                    }
                }
            }
        }
        changed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct State {
    facts: Values<Fact>,
    expressions: Values<Option<Expr>>,
    pointers: Values<Option<Pointer>>,
    // Only exact, still-current loads have an origin. Most stores discard
    // most of these, irrespective of how many values a function declares.
    loads: HashMap<ValueId, Cell>,
    cells: HashMap<Cell, Fact>,
    // A cell still contains this value's current bits. Keep this separately
    // from load origins: one computed value may have been stored in many cells.
    stored_values: HashMap<Cell, ValueId>,
    alive: bool,
}
impl State {
    fn full(f: &Function) -> Self {
        let n = f.values.len();
        Self {
            facts: Values::new(n, |v| Fact::full(f.values[v])),
            expressions: Values::new(n, |_| None),
            pointers: Values::new(n, |_| None),
            loads: HashMap::new(),
            cells: HashMap::new(),
            stored_values: HashMap::new(),
            alive: true,
        }
    }
    fn join(&mut self, other: &Self, f: &Function, widen: bool) -> bool {
        // Track changes in place. Joining an entry need not make a full
        // extra copy of it just to decide whether to enqueue its block.
        let previous = self.cells.len() + self.stored_values.len() + self.loads.len();
        let mut changed = self
            .facts
            .join(&other.facts, |v, a, b| a.join(*b, f.values[v], widen));
        changed |= self.expressions.join(&other.expressions, |_, _, _| None);
        changed |= self.pointers.join(&other.pointers, |_, a, b| {
            a.as_ref()
                .zip(b.as_ref())
                .and_then(|(old, incoming)| old.join(incoming, widen))
        });
        self.loads
            .retain(|v, cell| other.loads.get(v) == Some(cell));
        self.cells.retain(|cell, fact| {
            if let Some(other) = other.cells.get(cell) {
                let joined = fact.join(*other, cell.ty(), widen);
                changed |= *fact != joined;
                *fact = joined;
                true
            } else {
                false
            }
        });
        self.stored_values
            .retain(|cell, value| other.stored_values.get(cell) == Some(value));
        changed || previous != self.cells.len() + self.stored_values.len() + self.loads.len()
    }
    fn overwrite(
        &mut self,
        context: &Context<'_>,
        value: ValueId,
        fact: Fact,
        expression: Option<Expr>,
        pointer: Option<Pointer>,
        load: Option<Cell>,
    ) {
        // Keep old scalar snapshots, but forget recipes that refer to a value
        // whose current contents have changed (also through an alias chain).
        // A recipe can only refer to the operands of the instruction
        // defining it. The static index is a superset for mutable values.
        // Check the current recipe and clear it when enqueued, so even a
        // diamond of aliases visits each invalidated recipe just once.
        self.expressions[value] = None;
        let mut stale = Vec::new();
        let mut source = value;
        loop {
            for &id in &context.users[source] {
                if self.expressions[id]
                    .as_ref()
                    .is_some_and(|e| e.reads(source))
                {
                    self.expressions[id] = None;
                    stale.push(id);
                }
            }
            let Some(next) = stale.pop() else { break };
            source = next;
        }
        self.stored_values.retain(|_, source| *source != value);
        self.facts[value] = fact;
        self.expressions[value] = expression.filter(|e| !e.reads(value));
        self.pointers[value] = pointer;
        if let Some(cell) = load {
            self.loads.insert(value, cell);
        } else {
            self.loads.remove(&value);
        }
    }
    fn clobber(&mut self, cell: Option<&Cell>, context: &Context<'_>) {
        if let Some(cell) = cell {
            self.cells.retain(|other, _| !cell.overlaps(other));
            self.stored_values.retain(|other, _| !cell.overlaps(other));
            self.loads.retain(|_, other| !cell.overlaps(other));
        } else {
            self.cells.clear();
            self.stored_values.clear();
            self.loads.clear();
        }
        // A pointer may designate temporary backing storage. Initial support
        // deliberately gives up all addressed-temp facts on a memory write.
        self.forget_escaped(context);
    }
    fn clobber_preserving_locals(&mut self, context: &Context<'_>) {
        let keep = |cell: &Cell| matches!(cell.pointer.object, Object::Local(id) if !context.function.locals[id].volatile);
        self.cells.retain(|cell, _| keep(cell));
        self.stored_values
            .retain(|cell, value| !context.escaped.contains(value) && keep(cell));
        self.loads.retain(|_, cell| keep(cell));
        self.forget_escaped(context);
    }
    fn forget_escaped(&mut self, context: &Context<'_>) {
        for &value in &context.escaped {
            self.overwrite(
                context,
                value,
                Fact::full(context.function.values[value]),
                None,
                None,
                None,
            );
        }
    }
    fn truth(&self, value: ValueId) -> Option<bool> {
        if let Some(Expr::Compare(op, a, b)) = &self.expressions[value] {
            comparison(*op, self.facts[*a], self.facts[*b]).or_else(|| self.facts[value].truth())
        } else {
            self.facts[value].truth()
        }
    }
}

/// Which calls and fills are unable to modify unescaped, direct local slots.
/// Independent of global memory, whose facts are invalidated in every case.
#[derive(Clone, Copy, Default)]
pub(crate) enum LocalIsolation<'a> {
    #[default]
    Unknown,
    /// Only these callees have a transitive bounded-write proof.
    Callees(&'a BTreeSet<String>),
    /// The proof covers the caller itself, including its fills.
    All,
}

impl<'a> LocalIsolation<'a> {
    /// Use only the write proof here. A callee may still read a local, so
    /// this is insufficient to remove the slot or defer a store to it.
    pub(crate) fn for_function(f: &Function, bounded: &'a BTreeSet<String>) -> Self {
        let has_barrier = f.instructions.iter().any(|inst| {
            matches!(
                inst,
                Inst::Call { .. } | Inst::Fill { .. } | Inst::Load { volatile: true, .. }
            )
        });
        if !has_barrier || !super::copy::isolated_locals(f) {
            Self::Unknown
        } else if bounded.contains(&f.name) {
            Self::All
        } else {
            // An unbounded write on another path does not make a bounded
            // helper capable of clobbering the caller's local slots.
            Self::Callees(bounded)
        }
    }

    fn preserves(self, inst: &Inst) -> bool {
        match (self, inst) {
            (Self::All, Inst::Call { .. } | Inst::Fill { .. }) => true,
            (Self::Callees(names), Inst::Call { function, .. }) => names.contains(function),
            _ => false,
        }
    }
}

struct Context<'a> {
    function: &'a Function,
    users: Vec<Vec<ValueId>>,
    objects: &'a HashMap<String, u16>,
    escaped: HashSet<ValueId>,
    isolation: LocalIsolation<'a>,
    returns: Option<&'a HashMap<String, Fact>>,
    /// Only native index selection can use the direct-local proof across
    /// a volatile read. Source contracts still see a full memory barrier.
    private_indices: bool,
}
impl Context<'_> {
    fn cell(&self, state: &State, address: ValueId, ty: ValueType) -> Option<Cell> {
        if !scalar(ty) {
            return None;
        }
        let pointer = state.pointers[address].clone()?;
        let size = match &pointer.object {
            Object::Local(id) => self.function.locals[*id].size,
            Object::Global(name) => *self.objects.get(name)?,
            Object::Value(_) => return None,
        };
        (u32::from(pointer.last) + u32::from(ty.size) <= u32::from(size)).then_some(Cell {
            pointer,
            size: ty.size,
            signed: ty.signed,
        })
    }
    fn refine_value(&self, state: &mut State, value: ValueId, fact: Fact, depth: usize) {
        if !state.alive || depth > 32 {
            return;
        }
        let ty = self.function.values[value];
        let Some(fact) = state.facts[value].intersect(fact, ty) else {
            state.alive = false;
            return;
        };
        if state.facts[value] != fact {
            state.facts[value] = fact;
            self.refine_copies(state, value);
        }
        if let Some(cell) = state.loads.get(&value).cloned() {
            state.cells.insert(cell, fact);
        }
        for (cell, &source) in &state.stored_values {
            if source == value {
                state.cells.insert(cell.clone(), fact);
            }
        }
        match state.expressions[value].clone() {
            Some(Expr::Alias(source)) => {
                let from = self.function.values[source];
                self.refine_value(state, source, cast(fact, ty, from, false), depth + 1);
            }
            Some(Expr::Cast(source)) => {
                let original = state.facts[source];
                let (min, max) = limits(ty);
                // Only invert a cast that is known to preserve numeric values.
                if original.lo >= min && original.hi <= max {
                    self.refine_value(
                        state,
                        source,
                        Fact::bounded(fact.lo, fact.hi, self.function.values[source]),
                        depth + 1,
                    );
                }
            }
            Some(Expr::Mask(source, mask)) if fact.constant().is_some() => {
                let bits = fact.lo as u32;
                if bits & !mask != 0 {
                    state.alive = false;
                    return;
                }
                let constraint =
                    Fact::from_bits(mask & !bits, mask & bits, self.function.values[source]);
                self.refine_value(state, source, constraint, depth + 1);
            }
            _ => {}
        }
    }
    /// A guard can follow a snapshot of its operand. Carry the new bound
    /// forward through still-current, type-preserving copies. Overwrite and
    /// join already detach any recipe that may refer to a different value.
    fn refine_copies(&self, state: &mut State, source: ValueId) {
        let ty = self.function.values[source];
        let mut pending = vec![source];
        while let Some(value) = pending.pop() {
            for &copy in &self.users[value] {
                if !matches!(state.expressions[copy], Some(Expr::Alias(id)) if id == value)
                    || self.function.values[copy] != ty
                {
                    continue;
                }
                let Some(narrow) = state.facts[copy].intersect(state.facts[value], ty) else {
                    state.alive = false;
                    return;
                };
                if narrow != state.facts[copy] {
                    state.facts[copy] = narrow;
                    pending.push(copy);
                }
            }
        }
    }

    fn refine(&self, state: &mut State, condition: ValueId, truth: bool, depth: usize) {
        if !state.alive || depth > 32 {
            return;
        }
        if state.truth(condition).is_some_and(|value| value != truth) {
            state.alive = false;
            return;
        }
        let recipe = state.expressions[condition].clone();
        match recipe {
            Some(Expr::Not(value)) => self.refine(state, value, !truth, depth + 1),
            Some(Expr::Truth(value)) => self.refine(state, value, truth, depth + 1),
            Some(Expr::Alias(value)) => self.refine(state, value, truth, depth + 1),
            Some(Expr::Compare(mut op, mut lhs, mut rhs)) => {
                use Binary::*;
                if !truth {
                    op = match op {
                        Eq => Ne,
                        Ne => Eq,
                        Lt => Ge,
                        Le => Gt,
                        Gt => Le,
                        Ge => Lt,
                        _ => unreachable!(),
                    };
                }
                if matches!(op, Gt | Ge) {
                    op = if op == Gt { Lt } else { Le };
                    std::mem::swap(&mut lhs, &mut rhs);
                }
                let a = state.facts[lhs];
                let b = state.facts[rhs];
                let aty = self.function.values[lhs];
                let bty = self.function.values[rhs];
                let (amin, amax) = limits(aty);
                let (bmin, bmax) = limits(bty);
                let mut left = None;
                let mut right = None;
                match op {
                    Eq => {
                        left = Some(b);
                        right = Some(a);
                    }
                    Lt => {
                        left = Some(Fact::bounded(amin, b.hi.saturating_sub(1).min(amax), aty));
                        right = Some(Fact::bounded(a.lo.saturating_add(1).max(bmin), bmax, bty));
                    }
                    Le => {
                        left = Some(Fact::bounded(amin, b.hi.min(amax), aty));
                        right = Some(Fact::bounded(a.lo.max(bmin), bmax, bty));
                    }
                    Ne => {
                        if let Some(value) = b.constant() {
                            if a.lo == value {
                                left = Some(Fact::bounded(a.lo + 1, a.hi, aty));
                            } else if a.hi == value {
                                left = Some(Fact::bounded(a.lo, a.hi - 1, aty));
                            }
                            // A single masked bit being nonzero is also exact.
                            if value == 0 {
                                if let Some(Expr::Mask(source, mask)) =
                                    state.expressions[lhs].clone()
                                {
                                    if mask.is_power_of_two() {
                                        self.refine_value(
                                            state,
                                            source,
                                            Fact::from_bits(0, mask, self.function.values[source]),
                                            depth + 1,
                                        );
                                    }
                                }
                            }
                        }
                        if let Some(value) = a.constant() {
                            if b.lo == value {
                                right = Some(Fact::bounded(b.lo + 1, b.hi, bty));
                            } else if b.hi == value {
                                right = Some(Fact::bounded(b.lo, b.hi - 1, bty));
                            }
                        }
                    }
                    _ => {}
                }
                if let Some(fact) = left {
                    self.refine_value(state, lhs, fact, depth + 1);
                }
                if let Some(fact) = right {
                    self.refine_value(state, rhs, fact, depth + 1);
                }
            }
            _ => {
                let ty = self.function.values[condition];
                let value = state.facts[condition];
                if !truth {
                    self.refine_value(state, condition, Fact::exact(0, ty), depth + 1);
                } else if value.lo == 0 {
                    self.refine_value(state, condition, Fact::bounded(1, value.hi, ty), depth + 1);
                } else if value.hi == 0 {
                    self.refine_value(state, condition, Fact::bounded(value.lo, -1, ty), depth + 1);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Observation {
    reachable: bool,
    condition: Option<bool>,
    tested_width: Option<u16>,
    result: Option<Fact>,
    operands: Option<(Fact, Fact)>,
    fill_count: Option<FillCount>,
}

impl Context<'_> {
    fn transfer(&self, state: &mut State, inst: &Inst) -> Observation {
        let mut seen = Observation {
            reachable: state.alive,
            ..Observation::default()
        };
        if !state.alive {
            return seen;
        }
        let types = &self.function.values;
        // Observe the count before the fill invalidates memory facts.
        if let Inst::Fill { count, .. } = inst {
            let fact = state.facts[*count];
            if let (Ok(min), Ok(max)) = (u16::try_from(fact.lo), u16::try_from(fact.hi)) {
                seen.fill_count = Some(FillCount { min, max });
            }
        }
        // A summary constrains only the returned value. Keep the memory
        // barriers below even when the callee always returns a constant.
        let mut fact = match inst {
            Inst::Call { function, .. } => self.returns.and_then(|r| r.get(function)).copied(),
            _ => None,
        };
        let mut expression = None;
        let mut pointer = None;
        let mut load = None;
        match inst {
            Inst::Const { dst, value } if scalar(types[*dst]) => {
                fact = Some(Fact::exact(*value, types[*dst]))
            }
            Inst::Address { address, .. } => {
                pointer = Some(Pointer::base(match address {
                    Address::Global(name) => Object::Global(name.clone()),
                    Address::Local(id) => Object::Local(*id),
                    Address::Value(id) => Object::Value(*id),
                }))
            }
            Inst::Copy { dst, src } if scalar(types[*dst]) => {
                fact = Some(cast(state.facts[*src], types[*src], types[*dst], false));
                expression = Some(Expr::Alias(*src));
                pointer = state.pointers[*src].clone();
            }
            Inst::Cast { dst, src, boolean } => {
                fact = Some(cast(state.facts[*src], types[*src], types[*dst], *boolean));
                expression = Some(if *boolean {
                    Expr::Truth(*src)
                } else if types[*dst] == types[*src] {
                    // Narrowing may leave a cast between identical types.
                    // A later guard also constrains this earlier snapshot.
                    Expr::Alias(*src)
                } else {
                    Expr::Cast(*src)
                });
                if !boolean && types[*dst].size == 2 && types[*src].size == 2 {
                    pointer = state.pointers[*src].clone();
                }
            }
            Inst::Load {
                dst,
                address,
                volatile,
            } => {
                if *volatile {
                    // Reading a declared input may change any global fact.
                    // It cannot change an unescaped, nonvolatile loop slot.
                    // Keep a full barrier for arbitrary addresses, including
                    // integer casts and out-of-object reads.
                    if self.private_indices
                        && self
                            .cell(state, *address, types[*dst])
                            .is_some_and(|cell| matches!(cell.pointer.object, Object::Global(_)))
                    {
                        state.clobber_preserving_locals(self);
                    } else {
                        state.clobber(None, self);
                    }
                } else if let Some(cell) =
                    self.cell(state, *address, types[*dst]).filter(Cell::exact)
                {
                    let value = *state
                        .cells
                        .entry(cell.clone())
                        .or_insert(Fact::full(types[*dst]));
                    fact = Some(value);
                    load = Some(cell);
                }
            }
            Inst::Store {
                address,
                src,
                volatile,
            } => {
                let value = state.facts[*src];
                let cell = if *volatile {
                    None
                } else {
                    self.cell(state, *address, types[*src])
                };
                state.clobber(cell.as_ref(), self);
                if let Some(cell) = cell.filter(Cell::exact) {
                    // clobber may overwrite addressed temporary backing
                    // storage, including src itself. Do not relate that new
                    // value to the snapshot written by this instruction.
                    if !self.escaped.contains(src) {
                        state.stored_values.insert(cell.clone(), *src);
                    }
                    state.cells.insert(cell, value);
                }
            }
            Inst::Unary { dst, op, src } => {
                let value = state.facts[*src];
                fact = Some(match op {
                    Unary::Neg => Fact::bounded(-value.hi, -value.lo, types[*dst]),
                    Unary::Not => Fact::from_bits(value.one, value.zero, types[*dst]),
                    Unary::LogicalNot => {
                        expression = Some(Expr::Not(*src));
                        value.truth().map_or(Fact::bounded(0, 1, types[*dst]), |v| {
                            Fact::exact(u32::from(!v), types[*dst])
                        })
                    }
                });
            }
            Inst::Rotate { dst, src, left } => {
                fact = Some(state.facts[*src].constant().map_or(
                    Fact::full(types[*dst]),
                    |value| {
                        Fact::exact(
                            super::opt::rotate_value(value as u32, types[*src], *left),
                            types[*dst],
                        )
                    },
                ));
            }
            Inst::WideningMul { lhs, rhs, .. } => {
                let a = state.facts[*lhs];
                let b = state.facts[*rhs];
                seen.operands = Some((a, b));
                fact = Some(Fact::bounded(a.lo * b.lo, a.hi * b.hi, ValueType::WORD));
            }
            Inst::BcdAdd {
                dst,
                lhs,
                rhs,
                bytes,
            } => {
                let a = state.facts[*lhs];
                let b = state.facts[*rhs];
                seen.operands = Some((a, b));
                fact = Some(match (a.constant(), b.constant()) {
                    (Some(a), Some(b)) => {
                        Fact::exact(super::opt::bcd_add(a as u32, b as u32, *bytes), types[*dst])
                    }
                    _ => Fact::bounded(
                        0,
                        if *bytes == 3 {
                            0xffffff
                        } else {
                            i64::from(mask(types[*dst]))
                        },
                        types[*dst],
                    ),
                });
            }
            Inst::Binary { dst, op, lhs, rhs } => {
                let a = state.facts[*lhs];
                let b = state.facts[*rhs];
                seen.operands = Some((a, b));
                fact = Some(binary(*op, a, b, types[*lhs], types[*dst]));
                if is_comparison(*op) {
                    expression = Some(Expr::Compare(*op, *lhs, *rhs));
                } else if *op == Binary::And {
                    expression = b
                        .constant()
                        .map(|mask| Expr::Mask(*lhs, mask as u32 & super::range::mask(types[*lhs])))
                        .or_else(|| {
                            a.constant().map(|mask| {
                                Expr::Mask(*rhs, mask as u32 & super::range::mask(types[*rhs]))
                            })
                        });
                }
                if types[*dst].size == 2 && matches!(op, Binary::Add | Binary::Sub) {
                    if let Some(base) = &state.pointers[*lhs] {
                        pointer = base.shifted(b, *op == Binary::Sub);
                    } else if *op == Binary::Add {
                        pointer = state.pointers[*rhs]
                            .as_ref()
                            .and_then(|base| base.shifted(a, false));
                    }
                }
            }
            Inst::Call { .. } | Inst::Fill { .. } if self.isolation.preserves(inst) => {
                state.clobber_preserving_locals(self)
            }
            Inst::Call { .. }
            | Inst::FarLoad { .. }
            | Inst::FarStore { .. }
            | Inst::Vram { .. }
            | Inst::Fill { .. } => state.clobber(None, self),
            Inst::Contract {
                kind, condition, ..
            } => {
                seen.condition = state.truth(*condition);
                // An unproved obligation never supplies the fact needed to
                // discharge itself or a later obligation.
                if *kind != ContractKind::Prove || seen.condition == Some(true) {
                    self.refine(state, *condition, true, 0);
                }
            }
            Inst::Guard { condition, .. } => {
                seen.condition = state.truth(*condition);
                self.refine(state, *condition, true, 0);
            }
            Inst::Refine { value, lo, hi } => {
                let bound = Fact::bounded(*lo, *hi, types[*value]);
                self.refine_value(state, *value, bound, 0);
            }
            Inst::Branch { condition, .. } => {
                seen.condition = state.truth(*condition);
                let tested = state.facts[*condition];
                if tested.lo >= 0 {
                    seen.tested_width = Some(unsigned_width(tested.hi));
                }
            }
            Inst::Trap { .. } => state.alive = false,
            _ => {}
        }
        if let Some(dst) = destination(inst) {
            let fact = fact.unwrap_or(Fact::full(types[dst]));
            seen.result = Some(fact);
            state.overwrite(self, dst, fact, expression, pointer, load);
        }
        seen
    }
}

struct Block {
    start: usize,
    end: usize,
    edges: Vec<(usize, Option<(ValueId, bool)>)>,
}

fn blocks(function: &Function, users: &mut [Vec<ValueId>]) -> Result<Vec<Block>, String> {
    let code = &function.instructions;
    if code.is_empty() {
        return Ok(vec![]);
    }
    let mut starts = vec![0];
    for (index, inst) in code.iter().enumerate() {
        if let Some(dst) = destination(inst) {
            for src in super::verify::uses(inst) {
                users[src].push(dst);
            }
        }
        if matches!(inst, Inst::Label(_)) {
            starts.push(index);
        }
        if index + 1 < code.len()
            && matches!(
                inst,
                Inst::Branch { .. } | Inst::Jump(_) | Inst::Return(_) | Inst::Trap { .. }
            )
        {
            starts.push(index + 1);
        }
    }
    starts.sort_unstable();
    starts.dedup();
    let labels: HashMap<_, _> = starts
        .iter()
        .enumerate()
        .filter_map(|(block, &index)| {
            if let Inst::Label(label) = code[index] {
                Some((label, block))
            } else {
                None
            }
        })
        .collect();
    let target = |label: &Label| {
        labels.get(label).copied().ok_or_else(|| {
            format!(
                "{}: range analysis found missing label {label}",
                function.name
            )
        })
    };
    let mut result = Vec::new();
    for (id, &start) in starts.iter().enumerate() {
        let end = starts.get(id + 1).copied().unwrap_or(code.len());
        let edges = match &code[end - 1] {
            Inst::Jump(label) => vec![(target(label)?, None)],
            Inst::Branch { condition, yes, no } => vec![
                (target(yes)?, Some((*condition, true))),
                (target(no)?, Some((*condition, false))),
            ],
            Inst::Return(_) | Inst::Trap { .. } => vec![],
            _ if id + 1 < starts.len() => vec![(id + 1, None)],
            _ => vec![],
        };
        result.push(Block { start, end, edges });
    }
    Ok(result)
}

/// Optional whole-program facts for instruction selection. The backend supplies
/// an unsigned bound only after visiting every possible caller. A missing
/// proof contributes u32::MAX for every parameter width.
/// Outgoing bounds are keyed by call instruction, never by mutable value ID.
#[derive(Default)]
pub(crate) struct IndexFacts<'a> {
    pub inputs: Vec<u32>,
    pub calls: HashMap<usize, Vec<u32>>,
    /// Instruction, page base and byte index. This describes arithmetic
    /// only. It gives no evidence of object ownership or non-aliasing.
    pub page_reads: Vec<(usize, ValueId, ValueId)>,
    pub isolation: LocalIsolation<'a>,
}

impl IndexFacts<'_> {
    fn observe_page_read(&mut self, f: &Function, at: usize, state: &State) {
        let Inst::Binary {
            dst,
            lhs,
            rhs,
            op: Binary::Add | Binary::Or | Binary::Xor,
        } = f.instructions[at]
        else {
            return;
        };
        if !state.alive
            || f.values[dst].size != 2
            || !matches!(
                f.instructions.get(at + 1),
                Some(Inst::Load { address, dst: result, volatile: false })
                    if *address == dst && f.values[*result].size == 1
            )
        {
            return;
        }
        for (base, index) in [(lhs, rhs), (rhs, lhs)] {
            let offset = state.facts[index];
            // Addition, OR and XOR coincide on these disjoint lanes.
            // Even $ff00 + $ff cannot cross a page or bank.
            if state.facts[base].zero & 255 == 255 && offset.lo >= 0 && offset.hi <= 255 {
                self.page_reads.push((at, base, index));
                return;
            }
        }
    }

    fn seed(&self, f: &Function, entry: &mut State) {
        for (&id, &max) in f.params.iter().zip(&self.inputs) {
            let ty = ValueType {
                size: f.locals[id].size,
                signed: false,
            };
            if !scalar(ty) || max >= mask(ty) || f.locals[id].volatile {
                continue;
            }
            // This is an initial memory fact, not a permanent assumption.
            // All ordinary overlap, alias, call and volatile kills apply.
            let cell = Cell {
                pointer: Pointer::base(Object::Local(id)),
                size: ty.size,
                signed: ty.signed,
            };
            entry
                .cells
                .insert(cell, Fact::bounded(0, i64::from(max), ty));
        }
    }
}

fn analyze(
    function: &Function,
    objects: &HashMap<String, u16>,
) -> Result<Vec<Observation>, String> {
    analyze_with(function, objects, None, None, LocalIsolation::Unknown, None)
}

fn analyze_with(
    function: &Function,
    objects: &HashMap<String, u16>,
    mut indices: Option<&mut IndexFacts<'_>>,
    mut refinements: Option<&mut HashMap<usize, Vec<Inst>>>,
    isolation: LocalIsolation<'_>,
    returns: Option<&mut HashMap<String, Fact>>,
) -> Result<Vec<Observation>, String> {
    let mut users = vec![Vec::new(); function.values.len()];
    let blocks = blocks(function, &mut users)?;
    let mut result = vec![Observation::default(); function.instructions.len()];
    if blocks.is_empty() {
        return Ok(result);
    }
    let context = Context {
        function,
        users,
        objects,
        escaped: escaped_values(function),
        isolation,
        returns: returns.as_deref(),
        private_indices: indices.is_some() && !matches!(isolation, LocalIsolation::Unknown),
    };
    let mut entries = vec![None; blocks.len()];
    let mut entry = State::full(function);
    if let Some(facts) = &indices {
        facts.seed(function, &mut entry);
    }
    entries[0] = Some(entry);
    let mut changes = vec![0usize; blocks.len()];
    // Visit a forward join after its earlier predecessors. A FIFO can
    // repeatedly propagate a partial join through all subsequent blocks.
    // Back edges still requeue the header and use the same widening rule.
    let mut pending = BTreeSet::from([0]);
    let mut steps = 0;
    while let Some(id) = pending.pop_first() {
        steps += 1;
        // A failed budget is a refusal to optimize/prove, never a partially
        // converged loop fact. Widening normally reaches stability much sooner.
        if steps > blocks.len().saturating_mul(512) {
            return Err(format!(
                "{}: scalar range analysis exceeded its bounded effort",
                function.name
            ));
        }
        let block = &blocks[id];
        let mut state = entries[id].as_ref().unwrap().clone();
        for inst in &function.instructions[block.start..block.end] {
            context.transfer(&mut state, inst);
        }
        if !state.alive {
            continue;
        }
        // Only a split needs an independent snapshot. Move the final
        // state along the last edge without changing the edge order.
        let mut outgoing = Some(state);
        for (i, &(target, edge)) in block.edges.iter().enumerate() {
            let mut next = if i + 1 == block.edges.len() {
                outgoing.take().unwrap()
            } else {
                outgoing.as_ref().unwrap().clone()
            };
            if let Some((condition, truth)) = edge {
                context.refine(&mut next, condition, truth, 0);
            }
            if !next.alive {
                continue;
            }
            let changed = if let Some(entry) = &mut entries[target] {
                // Every cycle crosses a backward edge in instruction order.
                // Widen there, never on the forward edge into a guarded
                // loop body: that would discard the header's bound again.
                entry.join(&next, function, target <= id && changes[target] >= 8)
            } else {
                entries[target] = Some(next);
                true
            };
            if changed {
                changes[target] += 1;
                pending.insert(target);
            }
        }
    }
    // Only converged entries authorize transformations and contract decisions.
    let mut returned = None::<Fact>;
    for (block, entry) in blocks.iter().zip(entries) {
        if let Some(mut state) = entry {
            for (index, inst) in function
                .instructions
                .iter()
                .enumerate()
                .take(block.end)
                .skip(block.start)
            {
                if let Inst::Return(Some(value)) = inst {
                    let ty = function.values[*value];
                    if state.alive && scalar(ty) {
                        let value = state.facts[*value];
                        returned = Some(returned.map_or(value, |old| old.join(value, ty, false)));
                    }
                }
                if let (Some(facts), Inst::Binary { .. }) = (indices.as_deref_mut(), inst) {
                    facts.observe_page_read(function, index, &state);
                }
                if let (Some(facts), Inst::Call { args, .. }) = (indices.as_deref_mut(), inst) {
                    let bounds = args
                        .iter()
                        .map(|&v| {
                            let value = state.facts[v];
                            let ty = function.values[v];
                            if state.alive && scalar(ty) && !ty.signed && value.lo >= 0 {
                                u32::try_from(value.hi).unwrap_or(u32::MAX)
                            } else {
                                u32::MAX
                            }
                        })
                        .collect();
                    facts.calls.insert(index, bounds);
                }
                // Only a resolved release assumption loses its predicate.
                // Keep the resulting intervals on the snapshots themselves,
                // including still-current copies, never on future loads.
                let before = (refinements.is_some()
                    && matches!(
                        inst,
                        Inst::Contract {
                            kind: ContractKind::Assume,
                            ..
                        }
                    ))
                .then(|| state.facts.clone());
                result[index] = context.transfer(&mut state, inst);
                if let (Some(old), Some(bounds)) = (before, refinements.as_deref_mut()) {
                    if state.alive && result[index].condition.is_none() {
                        for (value, (was, now)) in old.iter().zip(state.facts.iter()).enumerate() {
                            if (now.lo, now.hi) != (was.lo, was.hi) {
                                bounds.entry(index).or_default().push(Inst::Refine {
                                    value,
                                    lo: now.lo,
                                    hi: now.hi,
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    if let (Some(returns), Some(fact)) = (returns, returned) {
        returns.insert(function.name.clone(), fact);
    }
    Ok(result)
}

/// The low byte alone can count a full page in a decrementing loop when
/// zero cannot also mean an empty transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FillCount {
    pub min: u16,
    pub max: u16,
}

impl FillCount {
    pub fn fits_byte_counter(self) -> bool {
        self.max < 256 || (self.max == 256 && self.min != 0)
    }
}

/// Key each count to the fill instruction, never to a mutable value ID.
/// Unsupported control flow retains the ordinary checked word loop.
pub(crate) fn fill_counts(function: &Function, program: &Program) -> HashMap<usize, FillCount> {
    if !function
        .instructions
        .iter()
        .any(|i| matches!(i, Inst::Fill { .. }))
    {
        return HashMap::new();
    }
    analyze(function, &object_sizes(program))
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .filter_map(|(at, seen)| Some((at, seen.fill_count?)))
        .collect()
}

fn object_sizes(program: &Program) -> HashMap<String, u16> {
    program
        .objects
        .iter()
        .filter_map(|object| Some((object.name.clone(), u16::try_from(object.data.len()).ok()?)))
        .collect()
}

/// Both operands must have nonnegative bounds at this exact multiply.
/// Multiplying in u64 also covers the largest possible u32 bounds.
pub(crate) fn product_maximum(operands: &[[Option<u32>; 2]], at: usize) -> Option<u64> {
    let [lhs, rhs] = *operands.get(at)?;
    Some(u64::from(lhs?) * u64::from(rhs?))
}

pub(crate) fn product_fits_byte(operands: &[[Option<u32>; 2]], at: usize) -> bool {
    product_maximum(operands, at).is_some_and(|n| n <= 255)
}

/// Converged nonnegative operand maxima at each binary instruction. These are
/// program-point facts, not properties of a mutable ValueId: backend clients
/// must keep the captured operand unchanged until its delayed use. Unreachable
/// instructions, negative ranges and analysis failures authorize no narrowing.
pub(crate) fn unsigned_operand_maxima(
    function: &Function,
    program: &Program,
) -> Result<Vec<[Option<u32>; 2]>, String> {
    Ok(unsigned_bounds(function, program)?.operands)
}

/// Supply private call-site bounds only to native instruction selection.
/// An entry point's contracts must hold independently of other callers.
pub(crate) fn index_operand_maxima(
    function: &Function,
    program: &Program,
    facts: &mut IndexFacts<'_>,
) -> Result<Vec<[Option<u32>; 2]>, String> {
    facts.calls.clear();
    facts.page_reads.clear();
    let isolation = facts.isolation;
    Ok(bounds_with(function, program, Some(facts), isolation)?.operands)
}

/// The two maps share a fixed point. A result belongs to its defining
/// instruction, even if the same value slot is assigned again later.
#[derive(Clone, Default)]
pub(crate) struct UnsignedBounds {
    pub operands: Vec<[Option<u32>; 2]>,
    pub results: Vec<Option<(u32, u32)>>,
}

pub(crate) fn unsigned_bounds(
    function: &Function,
    program: &Program,
) -> Result<UnsignedBounds, String> {
    bounds_with(function, program, None, LocalIsolation::Unknown)
}

pub(crate) fn unsigned_bounds_with_isolated_locals(
    function: &Function,
    program: &Program,
) -> Result<UnsignedBounds, String> {
    bounds_with(function, program, None, LocalIsolation::All)
}

fn bounds_with(
    function: &Function,
    program: &Program,
    indices: Option<&mut IndexFacts<'_>>,
    isolation: LocalIsolation<'_>,
) -> Result<UnsignedBounds, String> {
    let objects = object_sizes(program);
    let interval = |fact: Fact| Some((u32::try_from(fact.lo).ok()?, u32::try_from(fact.hi).ok()?));
    let mut bounds = UnsignedBounds::default();
    for observation in analyze_with(function, &objects, indices, None, isolation, None)? {
        bounds.operands.push(match observation.operands {
            Some((left, right)) if observation.reachable => {
                [left, right].map(|fact| interval(fact).map(|(_, hi)| hi))
            }
            _ => [None, None],
        });
        bounds.results.push(
            observation
                .result
                .filter(|_| observation.reachable)
                .and_then(interval),
        );
    }
    Ok(bounds)
}

fn cast_operand(
    function: &mut Function,
    code: &mut Vec<Inst>,
    src: ValueId,
    ty: ValueType,
) -> ValueId {
    if function.values[src] == ty {
        return src;
    }
    let dst = function.values.len();
    function.values.push(ty);
    code.push(Inst::Cast {
        dst,
        src,
        boolean: false,
    });
    dst
}

fn unsigned_width(maximum: i64) -> u16 {
    if maximum <= 255 {
        1
    } else if maximum <= 65535 {
        2
    } else {
        4
    }
}

/// Obtain the transitive write proof from the unmodified input. Its own
/// range queries use `bounds_with` directly and never request this proof.
fn bounded_calls(program: &Program, relevant: impl Fn(&Function) -> bool) -> BTreeSet<String> {
    if program.functions.iter().any(|f| {
        relevant(f)
            && f.instructions
                .iter()
                .any(|inst| matches!(inst, Inst::Call { .. } | Inst::Fill { .. }))
    }) {
        super::copy::ProofCache::default().bounded_writes(program)
    } else {
        BTreeSet::new()
    }
}

/// Include the callees that can supply scalar results to each requested
/// function. Analyze each once with unconstrained arguments, before callers.
/// No assumption about a caller may be used to prove a callee's result.
fn analysis_order(
    program: &Program,
    relevant: impl Fn(&Function) -> bool,
) -> Result<Vec<usize>, String> {
    let mut needed: Vec<_> = program.functions.iter().map(relevant).collect();
    let Some(graph) = CallGraph::acyclic(program)? else {
        // Keep source order for recursive graphs. Calls without a completed
        // summary have the full result range, so no proof can be circular.
        return Ok((0..needed.len()).filter(|&id| needed[id]).collect());
    };
    for &caller in &graph.order {
        if needed[caller] {
            for &callee in &graph.edges[caller] {
                needed[callee] |= program.functions[callee].return_type.is_some_and(scalar);
            }
        }
    }
    Ok(graph
        .order
        .into_iter()
        .rev()
        .filter(|&id| needed[id])
        .collect())
}

/// Optimize using converged facts. Contracts remain present until `resolve`,
/// so debug guards cannot accidentally be discharged by their own refinements.
pub fn optimize(program: &mut Program) -> Result<bool, String> {
    let objects = object_sizes(program);
    let bounded = bounded_calls(program, |_| true);
    let mut returns = HashMap::new();
    let mut changed = false;
    for id in analysis_order(program, |_| true)? {
        let function = &mut program.functions[id];
        let isolation = LocalIsolation::for_function(function, &bounded);
        let observations = analyze_with(
            function,
            &objects,
            None,
            None,
            isolation,
            Some(&mut returns),
        )?;
        let old = std::mem::take(&mut function.instructions);
        let mut code = Vec::with_capacity(old.len());
        for (inst, seen) in old.into_iter().zip(observations) {
            if !seen.reachable {
                code.push(inst);
                continue;
            }
            // These operations are pure; loads, stores and calls retain all of
            // their memory effects even when their scalar range is a singleton.
            if matches!(
                inst,
                Inst::Copy { .. }
                    | Inst::Cast { .. }
                    | Inst::Unary { .. }
                    | Inst::Rotate { .. }
                    | Inst::Binary { .. }
                    | Inst::WideningMul { .. }
                    | Inst::BcdAdd { .. }
            ) {
                if let (Some(dst), Some(value)) =
                    (destination(&inst), seen.result.and_then(Fact::constant))
                {
                    code.push(Inst::Const {
                        dst,
                        value: value as u32 & mask(function.values[dst]),
                    });
                    changed = true;
                    continue;
                }
            }
            if let Inst::Branch { condition, yes, no } = inst {
                if let Some(truth) = seen.condition {
                    code.push(Inst::Jump(if truth { yes } else { no }));
                    changed = true;
                    continue;
                }
                // A truth test after folding a comparison to zero needs
                // the same significant bytes as the original comparison.
                if let Some(size) = seen
                    .tested_width
                    .filter(|&n| n < function.values[condition].size)
                {
                    let ty = ValueType {
                        size,
                        signed: false,
                    };
                    let condition = cast_operand(function, &mut code, condition, ty);
                    code.push(Inst::Branch { condition, yes, no });
                    changed = true;
                    continue;
                }
            }
            if let Inst::Binary { dst, op, lhs, rhs } = inst {
                let (a, b) = seen.operands.unwrap();
                let old_ty = function.values[lhs];
                // Merge a byte into a wider value without touching its high
                // bytes. Leave immediate offsets for address selection and
                // same-width adds for the target's arithmetic instructions.
                let op = if op == Binary::Add
                    && a.lo >= 0
                    && b.lo >= 0
                    && a.hi.min(b.hi) <= i64::from(u8::MAX)
                    && a.hi.max(b.hi) > i64::from(u8::MAX)
                    && a.constant().is_none()
                    && b.constant().is_none()
                    && a.disjoint_bits(b, old_ty)
                {
                    changed = true;
                    Binary::Or
                } else {
                    op
                };
                // Preserve the full product independently of the promoted C
                // operand width. These are facts at this exact instruction,
                // after CFG joins/alias invalidation, not immutable-ID guesses.
                // Existing constant-power lowering is smaller and faster.
                let power = |value: Fact| {
                    value
                        .constant()
                        .is_some_and(|n| n >= 0 && (n == 0 || (n as u64).is_power_of_two()))
                };
                if op == Binary::Mul
                    && old_ty.size >= 2
                    && a.lo >= 0
                    && a.hi <= 255
                    && b.lo >= 0
                    && b.hi <= 255
                    && !power(a)
                    && !power(b)
                {
                    let lhs = cast_operand(function, &mut code, lhs, ValueType::BYTE);
                    let rhs = cast_operand(function, &mut code, rhs, ValueType::BYTE);
                    if function.values[dst] == ValueType::WORD {
                        code.push(Inst::WideningMul { dst, lhs, rhs });
                    } else {
                        let result = function.values.len();
                        function.values.push(ValueType::WORD);
                        code.push(Inst::WideningMul {
                            dst: result,
                            lhs,
                            rhs,
                        });
                        code.push(Inst::Cast {
                            dst,
                            src: result,
                            boolean: false,
                        });
                    }
                    changed = true;
                    continue;
                }

                // Full nonnegative operand bounds justify unsigned byte/word
                // arithmetic. Low-result demand alone cannot justify division
                // or right shift, since the discarded input bytes matter.
                if a.lo >= 0 && b.lo >= 0 {
                    let mut maximum = a.hi.max(b.hi);
                    let allowed = if is_comparison(op) {
                        true
                    } else if matches!(op, Binary::Div | Binary::Mod) {
                        b.lo > 0
                    } else if op == Binary::Shr {
                        b.hi < i64::from(old_ty.size * 8)
                    } else if matches!(
                        op,
                        Binary::Add
                            | Binary::Sub
                            | Binary::Mul
                            | Binary::And
                            | Binary::Or
                            | Binary::Xor
                            | Binary::Shl
                    ) {
                        let result = seen.result.unwrap();
                        maximum = maximum.max(result.hi);
                        result.lo >= 0 && (op != Binary::Shl || b.hi < i64::from(old_ty.size * 8))
                    } else {
                        false
                    };
                    let mut size = unsigned_width(maximum);
                    if matches!(op, Binary::Shl | Binary::Shr) {
                        while size < 4 && b.hi >= i64::from(size * 8) {
                            size *= 2;
                        }
                    }
                    let ty = ValueType {
                        size,
                        signed: false,
                    };
                    if allowed && size <= old_ty.size && ty != old_ty {
                        let lhs = cast_operand(function, &mut code, lhs, ty);
                        let rhs = cast_operand(function, &mut code, rhs, ty);
                        if is_comparison(op) || function.values[dst] == ty {
                            code.push(Inst::Binary { dst, op, lhs, rhs });
                        } else {
                            let result = function.values.len();
                            function.values.push(ty);
                            code.push(Inst::Binary {
                                dst: result,
                                op,
                                lhs,
                                rhs,
                            });
                            code.push(Inst::Cast {
                                dst,
                                src: result,
                                boolean: false,
                            });
                        }
                        changed = true;
                        continue;
                    }
                }
                code.push(Inst::Binary { dst, op, lhs, rhs });
            } else {
                code.push(inst);
            }
        }
        function.instructions = code;
    }
    Ok(changed)
}

/// Resolve proof obligations after all range-dependent transformations. A
/// runtime Assert always checks an unknown predicate; Assume checks only in
/// debug mode. Guards are effects and fail without returning to computation.
pub fn resolve(program: &mut Program, debug_contracts: bool) -> Result<(), String> {
    let has_contract = |function: &Function| {
        function
            .instructions
            .iter()
            .any(|inst| matches!(inst, Inst::Contract { .. }))
    };
    if !program.functions.iter().any(has_contract) {
        return Ok(());
    }
    let objects = object_sizes(program);
    let bounded = bounded_calls(program, has_contract);
    let mut returns = HashMap::new();
    for id in analysis_order(program, has_contract)? {
        let function = &mut program.functions[id];
        let mut refinements = HashMap::new();
        let observations = analyze_with(
            function,
            &objects,
            None,
            (!debug_contracts).then_some(&mut refinements),
            LocalIsolation::for_function(function, &bounded),
            Some(&mut returns),
        )?;
        if !has_contract(function) {
            continue;
        }
        // A load on the far side of a join may be bounded even if every
        // snapshot used in the predicates dies on its incoming edge. In a
        // function losing predicates, retain those converged results too.
        let keep_loads = !refinements.is_empty();
        let mut code = Vec::new();
        for (index, (inst, seen)) in std::mem::take(&mut function.instructions)
            .into_iter()
            .zip(observations)
            .enumerate()
        {
            if let Inst::Contract {
                kind,
                condition,
                site,
            } = inst
            {
                if !seen.reachable {
                    continue;
                }
                match (kind, seen.condition) {
                    (ContractKind::Assume | ContractKind::Prove, Some(false)) => {
                        return Err(format!(
                            "{}: contract site {site} is provably false",
                            function.name
                        ))
                    }
                    (ContractKind::Prove, None) => {
                        return Err(format!(
                            "{}: could not prove contract site {site} within the bounded analysis",
                            function.name
                        ))
                    }
                    (_, Some(true)) => {}
                    (ContractKind::Assert, Some(false)) => code.push(Inst::Trap { site }),
                    (ContractKind::Assert, None) => code.push(Inst::Guard { condition, site }),
                    (ContractKind::Assume, None) if debug_contracts => {
                        code.push(Inst::Guard { condition, site })
                    }
                    (ContractKind::Assume, None) => {
                        if let Some(facts) = refinements.remove(&index) {
                            code.extend(facts);
                        }
                    }
                }
            } else if let (
                true,
                Inst::Load {
                    dst,
                    volatile: false,
                    ..
                },
                Some(fact),
            ) = (keep_loads, &inst, seen.result)
            {
                let value = *dst;
                code.push(inst);
                if (fact.lo, fact.hi) != limits(function.values[value]) {
                    code.push(Inst::Refine {
                        value,
                        lo: fact.lo,
                        hi: fact.hi,
                    });
                }
            } else {
                code.push(inst);
            }
        }
        function.instructions = code;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_ranges_detach_at_page_boundaries_and_merge_only_changes() {
        let original = Values::new(3 * PAGE + 1, |i| i);
        let mut branch = original.clone();
        for i in [PAGE - 1, PAGE, 3 * PAGE] {
            branch[i] += 1;
            assert_eq!(original[i], i);
        }
        assert!(Rc::ptr_eq(&branch.0[2], &original.0[2]));
        let mut join = original.clone();
        assert!(join.join(&branch, |i, a, b| {
            assert_eq!((*a, *b), (i, i + 1));
            *a.max(b)
        }));
        assert_eq!(join, branch);
        assert!(!join.join(&original, |_, a, b| *a.max(b)));
        assert!(Rc::ptr_eq(&join.0[2], &original.0[2]));
        assert!(original.iter().copied().eq(0..=3 * PAGE));
        assert!(!Values::<u8>::new(0, |_| 0).join(&Values::new(0, |_| 0), |_, _, _| unreachable!()));
    }

    #[test]
    fn overwriting_a_source_reaches_only_current_transitive_predicates() {
        let f = Function {
            name: "snapshots".into(),
            params: vec![],
            locals: vec![],
            return_type: None,
            values: vec![ValueType::BYTE; 8],
            instructions: vec![
                Inst::Copy { dst: 1, src: 0 },
                Inst::Copy { dst: 2, src: 0 },
                Inst::Binary {
                    dst: 3,
                    op: Binary::Eq,
                    lhs: 1,
                    rhs: 2,
                },
                Inst::Cast {
                    dst: 4,
                    src: 3,
                    boolean: true,
                },
                Inst::Copy { dst: 5, src: 1 },
                Inst::Copy { dst: 5, src: 6 },
                Inst::Copy { dst: 7, src: 5 },
                Inst::Const { dst: 0, value: 193 },
                Inst::Copy { dst: 7, src: 7 },
            ],
        };
        let mut users = vec![Vec::new(); f.values.len()];
        blocks(&f, &mut users).unwrap();
        let context = Context {
            function: &f,
            users,
            objects: &HashMap::new(),
            escaped: HashSet::new(),
            isolation: LocalIsolation::Unknown,
            returns: None,
            private_indices: false,
        };
        let mut state = State::full(&f);
        for inst in &f.instructions[..7] {
            context.transfer(&mut state, inst);
        }
        assert!((1..=4).all(|i| state.expressions[i].is_some()));
        let mut before = state.clone();
        context.transfer(&mut state, &f.instructions[7]);
        assert!((1..=4).all(|i| state.expressions[i].is_none()));
        assert_eq!(state.expressions[5], Some(Expr::Alias(6)));
        assert_eq!(state.expressions[7], Some(Expr::Alias(5)));
        assert!(before.join(&state, &f, false));
        assert!(!before.join(&state, &f, false));
        context.transfer(&mut state, &f.instructions[8]);
        assert!(state.expressions[7].is_none());
    }

    #[test]
    fn byte_fill_counter_must_distinguish_empty_from_full_page() {
        for (min, max, fits) in [
            (0, 0, true),
            (0, 255, true),
            (0, 256, false),
            (1, 256, true),
            (256, 256, true),
            (1, 257, false),
            (257, u16::MAX, false),
        ] {
            assert_eq!(
                FillCount { min, max }.fits_byte_counter(),
                fits,
                "{min}..={max}"
            );
        }
    }

    fn contains(fact: Fact, value: i64, ty: ValueType) {
        let bits = value as u32 & mask(ty);
        assert!(
            fact.lo <= value
                && value <= fact.hi
                && (value - fact.lo) % fact.stride == 0
                && bits & fact.zero == 0
                && bits & fact.one == fact.one,
            "{value} ({bits:#x}) absent from {fact:?}, type={ty:?}"
        );
    }

    fn oracle(op: Binary, a: i64, b: i64, ty: ValueType) -> Option<i64> {
        use Binary::*;
        let (min, max) = limits(ty);
        let result = match op {
            Eq => return Some(i64::from(a == b)),
            Ne => return Some(i64::from(a != b)),
            Lt => return Some(i64::from(a < b)),
            Le => return Some(i64::from(a <= b)),
            Gt => return Some(i64::from(a > b)),
            Ge => return Some(i64::from(a >= b)),
            Add => i128::from(a) + i128::from(b),
            Sub => i128::from(a) - i128::from(b),
            Mul => i128::from(a) * i128::from(b),
            Div | Mod => {
                if b == 0 || ty.signed && a == min && b == -1 {
                    return None;
                }
                i128::from(if op == Div { a / b } else { a % b })
            }
            And => return Some(numeric(a as u32 & b as u32, ty)),
            Or => return Some(numeric(a as u32 | b as u32, ty)),
            Xor => return Some(numeric(a as u32 ^ b as u32, ty)),
            Shl | Shr => {
                if b < 0 || b >= i64::from(ty.size * 8) || op == Shl && ty.signed && a < 0 {
                    return None;
                }
                if op == Shr {
                    return Some(a >> b);
                }
                i128::from(a) << b
            }
        };
        if ty.signed && (result < i128::from(min) || result > i128::from(max)) {
            None
        } else {
            Some(numeric(result as u32, ty))
        }
    }

    #[test]
    fn bitwise_ranges_cover_every_pair_of_unsigned_byte_upper_bounds() {
        // Prefix maxima over the rectangle 0..=x by 0..=y give an
        // independent oracle without enumerating the rectangle each time.
        let ty = ValueType::BYTE;
        for op in [Binary::And, Binary::Or, Binary::Xor] {
            let mut maxima = [0; 256];
            for x in 0..=255 {
                let a = Fact::bounded(0, x, ty);
                let mut left = 0;
                for (y, above) in maxima.iter_mut().enumerate() {
                    let y = y as i64;
                    let b = Fact::bounded(0, y, ty);
                    let hi = left.max(*above).max(oracle(op, x, y, ty).unwrap());
                    *above = hi;
                    left = hi;
                    let result = binary(op, a, b, ty, ty);
                    assert_eq!((result.lo, result.hi), (0, hi), "{x} {op:?} {y}");
                    contains(result, 0, ty);
                    contains(result, hi, ty);
                }
            }
        }
        assert_eq!(maximum_or(0, 0), 0);
        assert_eq!(maximum_or(0x8000_0000, 0x4000_0000), 0xc000_0000);
        assert_eq!(maximum_or(0x8000_0000, 0x8000_0000), u32::MAX);
    }

    #[test]
    fn every_byte_interval_and_known_prefix_contains_every_member() {
        for signed in [false, true] {
            let ty = ValueType { size: 1, signed };
            let (min, max) = limits(ty);
            for lo in min..=max {
                for hi in lo..=max {
                    let fact = Fact::bounded(lo, hi, ty);
                    for value in lo..=hi {
                        contains(fact, value, ty);
                    }
                }
            }
        }
    }

    #[test]
    fn strided_facts_cover_byte_joins_clipping_casts_and_wrapping_arithmetic() {
        for signed in [false, true] {
            let ty = ValueType { size: 1, signed };
            let (min, max) = limits(ty);
            for start in min..=max {
                let first = Fact::exact(start as u32, ty);
                for end in min..=max {
                    let last = Fact::exact(end as u32, ty);
                    let pair = first.join(last, ty, false);
                    let widened = first.join(last, ty, true);
                    let low = Fact::bounded(min, start, ty);
                    let high = Fact::bounded(start, max, ty);
                    let middle = Fact::exact(((start + end) / 2) as u32, ty);
                    let three = pair.join(middle, ty, false);
                    contains(three, middle.lo, ty);
                    for member in [start, end] {
                        contains(pair, member, ty);
                        contains(widened, member, ty);
                        contains(three, member, ty);
                        let clip = if member <= start { low } else { high };
                        contains(widened.intersect(clip, ty).unwrap(), member, ty);
                        let other = ValueType {
                            size: 1,
                            signed: !signed,
                        };
                        contains(
                            cast(pair, ty, other, false),
                            numeric(member as u32, other),
                            other,
                        );
                        for op in [Binary::Add, Binary::Sub, Binary::Mul] {
                            if let Some(value) = oracle(op, member, start, ty) {
                                contains(binary(op, pair, first, ty, ty), value, ty);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn arithmetic_comparison_and_shift_facts_cover_all_byte_pairs() {
        use Binary::*;
        for signed in [false, true] {
            let ty = ValueType { size: 1, signed };
            let (min, max) = limits(ty);
            for a in min..=max {
                let af = Fact::bounded(a.div_euclid(8) * 8, a.div_euclid(8) * 8 + 7, ty);
                for b in min..=max {
                    let bf = Fact::bounded(b.div_euclid(8) * 8, b.div_euclid(8) * 8 + 7, ty);
                    for op in [
                        Add, Sub, Mul, Div, Mod, And, Or, Xor, Shl, Shr, Eq, Ne, Lt, Le, Gt, Ge,
                    ] {
                        if let Some(expected) = oracle(op, a, b, ty) {
                            let result = if is_comparison(op) {
                                ValueType::BYTE
                            } else {
                                ty
                            };
                            let fact = binary(op, af, bf, ty, result);
                            contains(fact, expected, result);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn casts_masks_and_wide_boundary_arithmetic_remain_conservative() {
        use Binary::*;
        for size in [1, 2, 4] {
            for signed in [false, true] {
                let ty = ValueType { size, signed };
                let (min, max) = limits(ty);
                let mut values = vec![min, min + 1, max - 1, max, 0, 1];
                for center in [
                    127, 128, 255, 256, 32767, 32768, 65535, 65536, 2147483647, 2147483648,
                ] {
                    for value in center - 2..=center + 2 {
                        if (min..=max).contains(&value) {
                            values.push(value);
                        }
                        if (min..=max).contains(&-value) {
                            values.push(-value);
                        }
                    }
                }
                for &a in &values {
                    let fact = Fact::bounded((a - 7).max(min), (a + 7).min(max), ty);
                    for target_size in [1, 2, 4] {
                        for target_signed in [false, true] {
                            let target = ValueType {
                                size: target_size,
                                signed: target_signed,
                            };
                            for value in fact.lo..=fact.hi {
                                contains(
                                    cast(fact, ty, target, false),
                                    numeric(value as u32, target),
                                    target,
                                );
                                contains(
                                    cast(fact, ty, target, true),
                                    i64::from(value != 0),
                                    target,
                                );
                            }
                        }
                    }
                    for &b in &values {
                        let other = Fact::bounded((b - 3).max(min), (b + 3).min(max), ty);
                        for op in [Add, Sub, Mul, Div, Mod, And, Or, Xor, Shl, Shr] {
                            if let Some(expected) = oracle(op, a, b, ty) {
                                contains(binary(op, fact, other, ty, ty), expected, ty);
                            }
                        }
                    }
                }
                // Complementary masks constrain unsigned ranges without
                // incorrectly making a signed value nonnegative.
                for bits in [0, 1, 127, 128, 255, 256, 32768, 65535, u32::MAX] {
                    let bits = bits & mask(ty);
                    let fact = Fact::from_bits(!bits & mask(ty), bits, ty);
                    contains(fact, numeric(bits, ty), ty);
                }
            }
        }
    }

    fn parse(source: &str) -> Program {
        let source = super::super::preprocess::preprocess(source, &[]).unwrap();
        super::super::frontend::parse(&source, &[]).unwrap()
    }

    #[test]
    fn direct_truth_tests_keep_every_potentially_nonzero_byte() {
        for (mask, width) in [(0x00ff, 1), (0x0100, 2), (0xffff, 2)] {
            let mut program = parse(&format!(
                r#"
                #include <stdint.h>
                uint8_t test(uint16_t x) {{
                    if (x & {mask}u) return 7;
                    return 4;
                }}
            "#
            ));
            optimize(&mut program).unwrap();
            let f = &program.functions[0];
            let condition = f
                .instructions
                .iter()
                .find_map(|inst| match inst {
                    Inst::Branch { condition, .. } => Some(*condition),
                    _ => None,
                })
                .unwrap();
            assert_eq!(f.values[condition].size, width, "mask {mask:#x}");
        }
    }

    #[test]
    fn strided_loop_bounds_survive_widening_in_both_directions() {
        let mut program = parse(
            r#"
#include <stdint.h>
uint8_t sample(uint8_t data[128]) {
    uint8_t i, total = 0;
    for (i = 0; i < 120; i += 3) {
        /*@ prove(i <= 117u); @*/
        total += data[i + 2u];
    }
    for (i = 122; i > 4; i -= 5) {
        /*@ prove(i >= 7u); @*/
        total += data[i - 5u];
    }
    return total;
}
"#,
        );
        resolve(&mut program, false).unwrap();
    }

    #[test]
    fn stride_proof_rejects_alternate_origins_steps_and_wraparound() {
        for (start, limit, step, maximum) in [
            ("other ? 1 : 0", 24, "3", 21),
            ("0", 24, "other ? 3 : 11", 21),
            // 249 + 7 wraps to zero. The next lap reaches 252.
            ("4", 255, "7", 249),
        ] {
            let mut program = parse(&format!(
                r#"
#include <stdint.h>
uint8_t scan(uint8_t other) {{
    uint8_t i;
    for (i = {start}; i < {limit}; i += {step}) {{
        /*@ prove(i <= {maximum}u); @*/
    }}
    return i;
}}
"#,
            ));
            assert!(resolve(&mut program, false)
                .unwrap_err()
                .contains("could not prove"));
        }
    }

    #[test]
    fn branch_clamps_and_masks_prove_without_assumptions_even_unoptimized() {
        let mut program = parse(
            r#"
#include <stdint.h>
#include <eightbit_contracts.h>
uint16_t clamp(int16_t value) {
    if (value < 0) value = 0;
    if (value > 255) value = 255;
    EIGHTBIT_PROVE(value >= 0 && value <= 255);
    return (uint16_t)value / 8u;
}
uint16_t masked(uint16_t value) {
    value &= 127u;
    EIGHTBIT_PROVE(value < 128u);
    return value;
}
"#,
        );
        resolve(&mut program, false).unwrap();
        assert!(!program
            .functions
            .iter()
            .flat_map(|f| &f.instructions)
            .any(|inst| matches!(inst, Inst::Guard { .. } | Inst::Contract { .. })));
    }

    #[test]
    fn guard_refines_earlier_copy_chains_only_while_the_source_is_current() {
        let byte = ValueType::BYTE;
        let mut function = Function {
            name: "checked_index".into(),
            params: vec![0],
            return_type: Some(ValueType::WORD),
            locals: vec![Local {
                name: "index".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            }],
            values: vec![
                ValueType::WORD,
                byte,
                byte,
                byte,
                byte,
                byte,
                byte,
                ValueType::WORD,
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
                Inst::Copy { dst: 2, src: 1 },
                Inst::Copy { dst: 3, src: 2 },
                Inst::Const { dst: 4, value: 4 },
                Inst::Binary {
                    dst: 5,
                    op: Binary::Lt,
                    lhs: 1,
                    rhs: 4,
                },
                Inst::Guard {
                    condition: 5,
                    site: 1,
                },
                Inst::Const { dst: 6, value: 7 },
                Inst::WideningMul {
                    dst: 7,
                    lhs: 3,
                    rhs: 6,
                },
                Inst::Return(Some(7)),
            ],
        };
        let maximum = |f: &Function| {
            let seen = analyze(f, &HashMap::new()).unwrap();
            seen[seen.len() - 2].result.unwrap().hi
        };
        assert_eq!(maximum(&function), 3 * 7);
        // Narrowing may express the same snapshot as a cast to its own
        // type. A boolean conversion, in contrast, is a different value.
        function.instructions[3] = Inst::Cast {
            dst: 3,
            src: 2,
            boolean: true,
        };
        assert_eq!(maximum(&function), 7);
        function.instructions[3] = Inst::Cast {
            dst: 3,
            src: 2,
            boolean: false,
        };
        assert_eq!(maximum(&function), 3 * 7);
        function
            .instructions
            .insert(4, Inst::Const { dst: 1, value: 0 });
        assert_eq!(maximum(&function), 255 * 7);
        function.instructions[4] = Inst::Const { dst: 3, value: 99 };
        assert_eq!(maximum(&function), 99 * 7);
    }

    #[test]
    fn a_saved_comparison_does_not_constrain_a_reassigned_mutable_temp() {
        let ty = ValueType::WORD;
        let function = Function {
            name: "mutable".into(),
            params: vec![0],
            return_type: Some(ty),
            locals: vec![Local {
                name: "x".into(),
                size: 2,
                alignment: 1,
                volatile: false,
            }],
            values: vec![ty, ty, ty, ValueType::BYTE, ty],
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
                Inst::Const { dst: 2, value: 8 },
                Inst::Binary {
                    dst: 3,
                    op: Binary::Lt,
                    lhs: 1,
                    rhs: 2,
                },
                Inst::Const { dst: 1, value: 300 },
                Inst::Contract {
                    kind: ContractKind::Assume,
                    condition: 3,
                    site: 1,
                },
                Inst::Binary {
                    dst: 4,
                    op: Binary::Div,
                    lhs: 1,
                    rhs: 2,
                },
                Inst::Return(Some(4)),
            ],
        };
        let seen = analyze(&function, &HashMap::new()).unwrap();
        assert_eq!(seen[5].condition, None);
        assert_eq!(seen[6].result.unwrap().constant(), Some(37));
    }

    #[test]
    fn loop_widening_keeps_the_guard_but_covers_the_last_trip() {
        for (limit, proven) in [(16, true), (15, false)] {
            let mut program = parse(&format!(
                "#include <stdint.h>\n#include <eightbit_contracts.h>\n\
                 void test(void) {{ uint8_t i = 0; while (i < 16u) {{\
                 EIGHTBIT_PROVE(i < {limit}u); ++i; }} }}"
            ));
            assert_eq!(resolve(&mut program, false).is_ok(), proven, "{limit}");
        }
    }

    #[test]
    fn bounded_indexed_stores_preserve_disjoint_cells_on_backedges() {
        let mut program = parse(
            r#"
#include <stdint.h>
#include <eightbit_contracts.h>
uint8_t data[18];
void flush(void) {
    uint8_t n = 17;
    data[17] = 23;
    while (n) {
        --n;
        data[n] = 42;
        uint8_t sentinel = data[17];
        EIGHTBIT_PROVE(n < 17u);
        EIGHTBIT_PROVE(sentinel == 23u);
    }
}
"#,
        );
        resolve(&mut program, false).unwrap();
    }

    #[test]
    fn a_conditional_value_preserves_the_destination_span_across_loop_trips() {
        for (position, proven) in [(0, false), (8, false), (16, false), (17, true)] {
            let mut program = parse(&format!(
                r#"
#include <stdint.h>
#include <eightbit_contracts.h>
uint8_t data[18];
void flush(void) {{
    uint8_t n = 17;
    data[{position}] = 23;
    while (n) {{
        --n;
        data[n] = (data[n] & 128u) ? 7u : 3u;
        EIGHTBIT_PROVE(n < 17u);
    }}
    uint8_t sentinel = data[{position}];
    EIGHTBIT_PROVE(sentinel == 23u);
}}
"#
            ));
            assert_eq!(resolve(&mut program, false).is_ok(), proven, "{position}");
        }
    }

    #[test]
    fn pointer_joins_require_one_object_and_widen_only_on_expansion() {
        let offset = |id, first, last| Pointer {
            object: Object::Local(id),
            first,
            last,
        };
        let a = offset(0, 2, 5);
        let b = offset(0, 7, 9);
        let span = offset(0, 2, 9);
        assert_eq!(a.join(&b, false), Some(span.clone()));
        assert_eq!(b.join(&a, false), Some(span.clone()));
        assert_eq!(a.join(&offset(1, 2, 5), false), None);
        assert_eq!(a.join(&b, true), None);
        assert_eq!(b.join(&a, true), None);
        assert_eq!(span.join(&b, true), Some(span.clone()));
    }

    #[test]
    fn indexed_accesses_cannot_manufacture_exact_values_or_ignore_aliases() {
        for (body, read) in [
            ("data[3] = 1; data[i] = 0;", "data[3]"),
            ("data[i] = 1;", "data[3]"),
            ("data[i] = 1;", "data[j]"),
            ("data[0] = 1; (data + 3)[0 - i] = 0;", "data[0]"),
            ("data[4] = 1; *(uint16_t *)(data + i) = 0;", "data[4]"),
            ("j = 1; data[i + 2u] = 0;", "j"),
            ("j = 1; data[i - 1u] = 0;", "j"),
            ("j = 1; ((volatile uint8_t *)data)[i] = 0;", "j"),
        ] {
            let source = format!(
                "#include <stdint.h>\n#include <eightbit_contracts.h>\n\
                 uint8_t data[5]; void test(uint8_t i, uint8_t j) {{\
                     if (i > 3u || j > 3u) return; {body} \
                     uint8_t snapshot = {read}; EIGHTBIT_PROVE(snapshot == 1); }}"
            );
            let mut program = parse(&source);
            assert!(resolve(&mut program, false).is_err(), "accepted {body}");
        }
    }

    #[test]
    fn return_bounds_join_all_exits_and_follow_calls_in_dependency_order() {
        let source = r#"
            #include <stdint.h>
            #include <eightbit_contracts.h>
            uint8_t select(uint8_t x) {
                if (x < 5u) return x;
                return 7u;
            }
            uint16_t offset(uint8_t x) { return (uint16_t)select(x) * 4u; }
            void test(uint8_t x) {
                uint16_t n = offset(x);
                EIGHTBIT_PROVE(n <= 28u);
            }
        "#;
        for debug in [false, true] {
            let mut p = parse(source);
            p.functions.reverse();
            resolve(&mut p, debug).unwrap();
            let mut wider = parse(&source.replace("return 7u", "return 8u"));
            assert!(resolve(&mut wider, debug).is_err());
        }
    }

    #[test]
    fn callee_assumptions_support_return_bounds_without_erasing_debug_checks() {
        let source = r#"
            #include <stdint.h>
            #include <eightbit_contracts.h>
            uint8_t bucket(uint8_t x) {
                EIGHTBIT_ASSUME(x < 64u);
                return x >> 4;
            }
            void test(uint8_t x) {
                uint8_t n = bucket(x);
                EIGHTBIT_PROVE(n < 4u);
            }
        "#;
        for debug in [false, true] {
            let mut p = parse(source);
            resolve(&mut p, debug).unwrap();
            for f in &p.functions {
                let guards = f
                    .instructions
                    .iter()
                    .filter(|inst| matches!(inst, Inst::Guard { .. }))
                    .count();
                assert_eq!(guards, usize::from(debug && f.name == "bucket"));
            }
            // Neither an unchecked proof request nor the caller's use of
            // the result can establish the callee's precondition.
            let mut unproved = parse(&source.replace("EIGHTBIT_ASSUME", "EIGHTBIT_PROVE"));
            assert!(resolve(&mut unproved, debug).is_err());
        }
    }

    #[test]
    fn a_known_result_does_not_remove_call_effects_or_validate_stale_loads() {
        let source = r#"
            #include <stdint.h>
            #include <eightbit_contracts.h>
            uint8_t shared;
            uint8_t write(void) { shared = 42u; return 1u; }
            uint8_t test(void) {
                shared = 5u;
                uint8_t n = write();
                uint8_t current = shared;
                EIGHTBIT_PROVE(n == 1u);
                if (n) return current;
                return 0u;
            }
        "#;
        let mut p = parse(source);
        optimize(&mut p).unwrap();
        resolve(&mut p, false).unwrap();
        let test = p.functions.iter().find(|f| f.name == "test").unwrap();
        assert!(test
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Call { .. })));
        assert!(!test
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Branch { .. })));
        let mut stale = parse(&source.replace("n == 1u", "current == 5u"));
        assert!(resolve(&mut stale, false).is_err());
    }

    #[test]
    fn local_bounds_survive_transitively_bounded_calls() {
        let source = r#"
            #include <stdint.h>
            #include <eightbit_contracts.h>
            uint16_t output;
            void write_word(uint16_t n) { output = n; }
            void publish(void) { write_word(300u); }
            uint16_t test(uint16_t n, uint16_t *destination) {
                EIGHTBIT_ASSUME(n < 32u);
                publish();
                EIGHTBIT_PROVE(n < 32u);
                *destination = n;
                return n;
            }
        "#;
        for debug in [false, true] {
            let mut p = parse(source);
            // The caller has an unknown store on its exit path. Only the
            // callee's writes are bounded, and the assumption needs a guard.
            resolve(&mut p, debug).unwrap();
            let test = p.functions.iter().find(|f| f.name == "test").unwrap();
            let guards = test
                .instructions
                .iter()
                .filter(|i| matches!(i, Inst::Guard { .. }))
                .count();
            assert_eq!(guards, usize::from(debug));
        }
    }

    #[test]
    fn call_proofs_do_not_preserve_shared_or_exposed_storage() {
        for body in [
            "shared = 1u; publish(); EIGHTBIT_PROVE(shared == 1u);",
            "n = 1u; relay(p); EIGHTBIT_PROVE(n == 1u);",
            "n = 1u; relay(&n); EIGHTBIT_PROVE(n == 1u);",
            "n = 1u; publish(); shared = port; EIGHTBIT_PROVE(n == 1u);",
        ] {
            let source = format!(
                r#"
                #include <stdint.h>
                #include <eightbit_contracts.h>
                uint16_t shared;
                volatile uint8_t port;
                void publish(void) {{ shared = 300u; }}
                void store(uint16_t *ptr) {{ *ptr = 300u; }}
                void relay(uint16_t *ptr) {{ store(ptr); }}
                void test(uint16_t n, uint16_t *p) {{ {body} }}
            "#
            );
            for debug in [false, true] {
                let mut p = parse(&source);
                assert!(
                    resolve(&mut p, debug).is_err(),
                    "accepted stale proof: {body}"
                );
            }
        }
    }

    #[test]
    fn calls_stores_and_loop_backedges_do_not_inherit_stale_contract_facts() {
        for body in [
            "EIGHTBIT_ASSUME(value < 8u); value = 300; EIGHTBIT_PROVE(value < 8u);",
            "uint16_t *p = &value; EIGHTBIT_ASSUME(value < 8u); *p = 300; EIGHTBIT_PROVE(value < 8u);",
            "EIGHTBIT_ASSUME(value < 8u); change(&value); EIGHTBIT_PROVE(value < 8u);",
            "uint16_t i=0; while (i < value) { ++i; } EIGHTBIT_PROVE(i < 8u);",
        ] {
            let source = format!("#include <stdint.h>\n#include <eightbit_contracts.h>\nvoid change(uint16_t *p) {{ *p=300; }} uint16_t test(uint16_t value) {{ {body} return value; }}");
            let mut program = parse(&source);
            assert!(resolve(&mut program, false).is_err(), "accepted stale proof: {body}");
        }
    }

    // The optimizer forwards the first reload into the comparison, but a
    // subsequent block still reloads the local. This is the difficulty-profile
    // shape that used to lose the successful check's 0..20 bound.
    fn stored_profile(before_check: Vec<Inst>, after_check: Vec<Inst>) -> Function {
        let byte = ValueType::BYTE;
        let word = ValueType::WORD;
        let mut instructions = vec![
            Inst::Const { dst: 2, value: 127 },
            Inst::Binary {
                dst: 1,
                op: Binary::And,
                lhs: 0,
                rhs: 2,
            },
            Inst::Address {
                dst: 3,
                address: Address::Local(0),
            },
            Inst::Address {
                dst: 9,
                address: Address::Local(1),
            },
            Inst::Store {
                address: 3,
                src: 1,
                volatile: false,
            },
        ];
        instructions.extend(before_check);
        instructions.extend([
            Inst::Const { dst: 4, value: 21 },
            Inst::Binary {
                dst: 5,
                op: Binary::Lt,
                lhs: 1,
                rhs: 4,
            },
            Inst::Branch {
                condition: 5,
                yes: 0,
                no: 1,
            },
            Inst::Label(0),
        ]);
        instructions.extend(after_check);
        instructions.extend([
            Inst::Load {
                dst: 6,
                address: 3,
                volatile: false,
            },
            Inst::Return(Some(6)),
            Inst::Label(1),
            Inst::Return(Some(0)),
        ]);
        Function {
            name: "stored_profile".into(),
            params: vec![],
            return_type: Some(byte),
            locals: ["profile", "other"]
                .map(|name| Local {
                    name: name.into(),
                    size: 2,
                    alignment: 1,
                    volatile: false,
                })
                .into(),
            // Uninitialized abstract values 0, 7 and 8 stand for arbitrary
            // inputs: a byte, an unknown pointer, and a word respectively.
            values: vec![byte, byte, byte, word, byte, byte, byte, word, word, word],
            instructions,
        }
    }

    fn profile_reload(function: &Function) -> Fact {
        let observations = analyze(function, &HashMap::new()).unwrap();
        let index = function
            .instructions
            .iter()
            .position(|inst| matches!(inst, Inst::Load { dst: 6, .. }))
            .unwrap();
        observations[index].result.unwrap()
    }

    #[test]
    fn checked_stored_values_refine_later_reloads_and_survive_disjoint_writes() {
        for before_check in [
            vec![],
            vec![Inst::Store {
                address: 9,
                src: 0,
                volatile: false,
            }],
            // A second copy must not disconnect the first stored cell.
            vec![Inst::Store {
                address: 9,
                src: 1,
                volatile: false,
            }],
        ] {
            let fact = profile_reload(&stored_profile(before_check, vec![]));
            assert_eq!((fact.lo, fact.hi), (0, 20));
        }
    }

    #[test]
    fn stored_value_relations_do_not_survive_mutation_or_memory_effects() {
        let effects = [
            Inst::Store {
                address: 3,
                src: 0,
                volatile: false,
            },
            // A word write overlaps the byte even though the cells differ.
            Inst::Store {
                address: 3,
                src: 8,
                volatile: false,
            },
            Inst::Store {
                address: 7,
                src: 0,
                volatile: false,
            },
            Inst::Store {
                address: 9,
                src: 0,
                volatile: true,
            },
            Inst::Load {
                dst: 2,
                address: 9,
                volatile: true,
            },
            Inst::Call {
                dst: None,
                function: "unknown".into(),
                args: vec![3],
            },
        ];
        for effect in effects {
            // Exercise both invalidation of the equality before the branch
            // and invalidation of the resulting memory fact after the branch.
            for before in [true, false] {
                let (a, b) = if before {
                    (vec![effect.clone()], vec![])
                } else {
                    (vec![], vec![effect.clone()])
                };
                let fact = profile_reload(&stored_profile(a, b));
                assert_eq!((fact.lo, fact.hi), (0, 255), "{effect:?}, before={before}");
            }
        }
        let function = stored_profile(vec![Inst::Const { dst: 1, value: 0 }], vec![]);
        assert_eq!(
            profile_reload(&function).hi,
            127,
            "checking a replaced temporary cannot refine its old stored snapshot"
        );
    }

    #[test]
    fn stored_value_relations_intersect_at_joins_and_widen_on_backedges() {
        let mut function = stored_profile(vec![], vec![]);
        // One incoming path stores a different value before the checked block.
        // The other still stores value1; the join must drop that equality.
        function.instructions.splice(
            5..5,
            [
                Inst::Branch {
                    condition: 0,
                    yes: 2,
                    no: 3,
                },
                Inst::Label(2),
                Inst::Store {
                    address: 3,
                    src: 0,
                    volatile: false,
                },
                Inst::Jump(3),
                Inst::Label(3),
            ],
        );
        assert_eq!(profile_reload(&function).hi, 255);

        let mut function = stored_profile(vec![], vec![]);
        // A later loop trip may replace the profile before rechecking the
        // original computed value. First-iteration equality is insufficient.
        function.instructions.insert(5, Inst::Label(2));
        let index = function
            .instructions
            .iter()
            .position(|inst| matches!(inst, Inst::Return(Some(6))))
            .unwrap();
        function.instructions.splice(
            index..=index,
            [
                Inst::Store {
                    address: 3,
                    src: 0,
                    volatile: false,
                },
                Inst::Branch {
                    condition: 0,
                    yes: 2,
                    no: 1,
                },
            ],
        );
        assert_eq!(profile_reload(&function).hi, 255);
    }

    #[test]
    fn addressed_source_values_cannot_supply_a_post_store_equality() {
        let mut function = stored_profile(vec![], vec![]);
        function.instructions.insert(
            0,
            Inst::Address {
                dst: 7,
                address: Address::Value(1),
            },
        );
        // Every memory write invalidates addressed-temp facts. In particular,
        // value1 may itself have changed while its old snapshot was stored.
        assert_eq!(profile_reload(&function).hi, 127);
    }

    #[test]
    fn widening_multiply_uses_byte_inputs_without_losing_the_word_product() {
        let source = r#"
#include <stdint.h>
uint16_t product(uint8_t x, uint8_t y) { return (uint16_t)x * y; }
uint16_t square(uint8_t x) { return (uint16_t)x * x; }
uint32_t wide_result(uint8_t x, uint8_t y) { return (uint32_t)x * y; }
uint16_t masked(uint16_t x, uint16_t y) { return (x & 255u) * (y & 255u); }
uint16_t clamped(int16_t x, uint8_t y) {
    if (x < 0) x = 0;
    if (x > 255) x = 255;
    return (uint16_t)x * y;
}
"#;
        let program = super::super::compile(source, &[], &[], true).unwrap();
        for function in &program.functions {
            let products: Vec<_> = function
                .instructions
                .iter()
                .filter_map(|inst| {
                    if let Inst::WideningMul { dst, lhs, rhs } = inst {
                        Some((*dst, *lhs, *rhs))
                    } else {
                        None
                    }
                })
                .collect();
            assert_eq!(
                products.len(),
                1,
                "{}: {:?}",
                function.name,
                function.instructions
            );
            for (dst, lhs, rhs) in products {
                assert_eq!(function.values[dst], ValueType::WORD);
                assert_eq!(function.values[lhs], ValueType::BYTE);
                assert_eq!(function.values[rhs], ValueType::BYTE);
            }
            let seen = analyze(function, &HashMap::new()).unwrap();
            let (index, _) = function
                .instructions
                .iter()
                .enumerate()
                .find(|(_, inst)| matches!(inst, Inst::WideningMul { .. }))
                .unwrap();
            assert_eq!(seen[index].result.unwrap().hi, 65025);
        }
        let raw = super::super::compile(source, &[], &[], false).unwrap();
        assert!(!raw
            .functions
            .iter()
            .flat_map(|f| &f.instructions)
            .any(|inst| matches!(inst, Inst::WideningMul { .. })));
    }

    #[test]
    fn widening_multiply_rejects_unknown_high_bytes_and_signed_negatives() {
        let source = r#"
#include <stdint.h>
uint16_t words(uint16_t x, uint16_t y) { return x * y; }
int16_t signed_bytes(int8_t x, int8_t y) { return x * y; }
uint16_t joined(uint16_t x, uint8_t y, uint8_t choose) {
    if (choose) x &= 255u;
    return x * y;
}
uint16_t carried(uint16_t x, uint8_t y, uint8_t count) {
    x &= 255u;
    while (count) { x += 256u; --count; }
    return x * y;
}
uint16_t power(uint8_t x) { return (uint16_t)x * 8u; }
"#;
        let program = super::super::compile(source, &[], &[], true).unwrap();
        for function in &program.functions {
            assert!(
                !function
                    .instructions
                    .iter()
                    .any(|inst| matches!(inst, Inst::WideningMul { .. })),
                "{}: {:?}",
                function.name,
                function.instructions
            );
        }
    }

    #[test]
    fn widening_product_transfer_covers_every_byte_pair_and_interval() {
        // Feed the actual IR transfer, not a duplicate product-specific rule.
        let function = Function {
            name: "facts".into(),
            params: vec![],
            locals: vec![],
            return_type: Some(ValueType::WORD),
            values: vec![ValueType::BYTE, ValueType::BYTE, ValueType::WORD],
            instructions: vec![Inst::WideningMul {
                dst: 2,
                lhs: 0,
                rhs: 1,
            }],
        };
        let objects = HashMap::new();
        let context = Context {
            function: &function,
            users: vec![Vec::new(); function.values.len()],
            objects: &objects,
            escaped: HashSet::new(),
            isolation: LocalIsolation::Unknown,
            returns: None,
            private_indices: false,
        };
        let mut state = State::full(&function);
        for a in 0..=255 {
            for b in 0..=255 {
                state.facts[0] = Fact::bounded((a - 7).max(0), (a + 7).min(255), ValueType::BYTE);
                state.facts[1] = Fact::bounded((b - 7).max(0), (b + 7).min(255), ValueType::BYTE);
                let seen = context.transfer(&mut state, &function.instructions[0]);
                contains(seen.result.unwrap(), a * b, ValueType::WORD);
            }
        }
    }
}
