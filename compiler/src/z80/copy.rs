//! Coalesce repeated scalar copies without changing the shared C IR or 6502.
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
use crate::c99::{ir::*, verify};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Bounds {
    /// Inclusive byte offsets within each possible global object.
    objects: BTreeMap<String, (u32, u32)>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fact {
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
impl Fact {
    fn unknown(size: u16) -> Self {
        Self {
            max: mask(size),
            zero: 0,
            constant: None,
            bounds: None,
        }
    }
    fn constant(value: u32, size: u16) -> Self {
        let value = value & mask(size);
        Self {
            max: value,
            zero: !value & mask(size),
            constant: Some(value),
            bounds: None,
        }
    }
    fn join(&mut self, other: &Self) {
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

/// A parameter's initial value is reliable only if none of its addresses can
/// escape or be written. Counting definitions also rejects mutable IR aliases.
fn immutable_parameter(
    f: &Function,
    local: usize,
    definitions: &[usize],
    escaped: &BTreeSet<usize>,
) -> bool {
    if f.locals[local].volatile {
        return false;
    }
    f.instructions.iter().filter_map(|i| match i {
        Inst::Address { dst, address: Address::Local(id) } if *id == local => Some(*dst), _ => None,
    }).all(|address| {
        definitions[address] == 1 && !escaped.contains(&address) && f.instructions.iter().all(|i| {
            !verify::uses(i).contains(&address) || matches!(i, Inst::Load { dst, address: a, volatile: false } if *a == address && f.values[*dst].size == f.locals[local].size)
        })
    })
}

/// A neighboring local can reach a parameter through an overwide store or a
/// published pointer even when the parameter's own address is read-only. This
/// deliberately narrow proof accepts only immutable direct local addresses and
/// accesses wholly inside that object. Derived addresses and pointer escapes
/// lose caller facts for every parameter; ordinary address analysis continues.
fn bounded_local_accesses(f: &Function, definitions: &[usize], escaped: &BTreeSet<usize>) -> bool {
    f.instructions
        .iter()
        .filter_map(|instruction| match instruction {
            Inst::Address {
                dst,
                address: Address::Local(local),
            } => Some((*dst, *local)),
            _ => None,
        })
        .all(|(address, local)| {
            definitions[address] == 1
                && !escaped.contains(&address)
                && f.instructions.iter().all(|instruction| {
                    if !verify::uses(instruction).contains(&address) {
                        return true;
                    }
                    match instruction {
                        Inst::Load {
                            dst,
                            address: pointer,
                            ..
                        } if *pointer == address => f.values[*dst].size <= f.locals[local].size,
                        Inst::Store {
                            address: pointer,
                            src,
                            ..
                        } if *pointer == address && *src != address => {
                            f.values[*src].size <= f.locals[local].size
                        }
                        _ => false,
                    }
                })
        })
}
fn private(program: &Program, f: &Function) -> bool {
    !program.roots.contains(&f.name)
        && !program.objects.iter().any(|o| o.relocations.iter().any(|r| r.symbol == f.name))
        && !program.functions.iter().any(|caller| caller.instructions.iter().any(|i| matches!(i, Inst::Address { address: Address::Global(name), .. } if name == &f.name)))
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

/// Definite definitions are intersected over reachable predecessors. The
/// verifier already checks uses, but this independent boundary keeps a proof
/// recipe from becoming live at a label reached before its unique definition.
fn must_defined(f: &Function) -> Vec<Vec<u64>> {
    let count = f.instructions.len();
    let words = f.values.len().div_ceil(64);
    let empty = vec![vec![0; words]; count];
    let Ok(edges) = verify::successors(f) else {
        return empty;
    };
    if count == 0 {
        return empty;
    }
    let reached = verify::reachable_indices(&edges);
    let mut predecessors = vec![Vec::new(); count];
    for (from, successors) in edges.iter().enumerate() {
        if reached[from] {
            for &to in successors {
                predecessors[to].push(from);
            }
        }
    }
    let mut before = vec![vec![u64::MAX; words]; count];
    before[0].fill(0);
    for _ in 0..=count {
        let mut changed = false;
        for at in 0..count {
            if !reached[at] {
                before[at].fill(0);
                continue;
            }
            let mut incoming = vec![if at == 0 { 0 } else { u64::MAX }; words];
            for &previous in &predecessors[at] {
                let mut outgoing = before[previous].clone();
                if let Some(value) = verify::destination(&f.instructions[previous]) {
                    outgoing[value / 64] |= 1u64 << (value % 64);
                }
                for (word, predecessor) in incoming.iter_mut().zip(outgoing) {
                    *word &= predecessor;
                }
            }
            if incoming != before[at] {
                before[at] = incoming;
                changed = true;
            }
        }
        if !changed {
            return before;
        }
    }
    empty
}

struct Analysis<'a> {
    f: &'a Function,
    values: Vec<Value>,
    parameters: BTreeMap<usize, Fact>,
    escaped_values: bool,
    stable_values: BTreeSet<usize>,
    invariant_values: BTreeSet<usize>,
    defined: Vec<Vec<u64>>,
}
impl<'a> Analysis<'a> {
    fn new(f: &'a Function, parameters: &[Fact]) -> Self {
        let (definitions, escaped) = metadata(f);
        let locals_bounded = bounded_local_accesses(f, &definitions, &escaped);
        Self {
            f,
            escaped_values: !escaped.is_empty(),
            invariant_values: BTreeSet::new(),
            defined: must_defined(f),
            stable_values: definitions
                .iter()
                .enumerate()
                .filter_map(|(v, &n)| (n == 1 && !escaped.contains(&v)).then_some(v))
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
                    locals_bounded && immutable_parameter(f, *l, &definitions, &escaped)
                })
                .map(|(l, fact)| (l, fact.clone()))
                .collect(),
        }
    }
    fn reset(&mut self, at: usize) {
        self.invariant_values.clear();
        let count = self.values.len();
        for (n, value) in self.values.iter_mut().enumerate() {
            *value = Value::unknown(self.f.values[n].size, (at + 1) * (count + 1) + n);
        }
    }
    fn step_with_calls(&mut self, at: usize, inst: &Inst, safe_calls: &BTreeSet<String>) {
        let control = matches!(inst, Inst::Label(_) | Inst::Jump(_) | Inst::Branch { .. });
        if control || matches!(inst, Inst::Call { function, .. } if safe_calls.contains(function)) {
            let saved = self.values.clone();
            let invariant = self.invariant_values.clone();
            self.step(at, inst);
            let destination = verify::destination(inst);
            // Across CFG edges retain only invariant address/constant recipes,
            // never an arbitrary loop snapshot. A bounded call cannot change
            // any existing unescaped snapshot in its disjoint caller frame.
            let keep = if control {
                &invariant
            } else {
                &self.stable_values
            };
            for &value in keep {
                if Some(value) != destination
                    && self.defined[at][value / 64] & (1u64 << (value % 64)) != 0
                {
                    self.values[value] = saved[value].clone();
                    if invariant.contains(&value) {
                        self.invariant_values.insert(value);
                    }
                }
            }
        } else {
            self.step(at, inst);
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
        let Some(dst) = verify::destination(inst) else {
            return;
        };
        let invariant = self.stable_values.contains(&dst)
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
                } => self.invariant_values.contains(src),
                Inst::Binary { lhs, rhs, .. } => {
                    self.invariant_values.contains(lhs) && self.invariant_values.contains(rhs)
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
        self.invariant_values.remove(&dst);
        if invariant {
            self.invariant_values.insert(dst);
        }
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
                            result.fact.max = u64::from(a.fact.max)
                                .checked_add(u64::from(b.fact.max))
                                .filter(|n| *n <= u64::from(limit))
                                .map_or(limit, |n| n as u32)
                                & !result.fact.zero;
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
                            result.fact.zero =
                                ((a.fact.zero << shift) | ((1u32 << shift) - 1)) & limit;
                            result.fact.max = if u64::from(a.fact.max) << shift <= u64::from(limit)
                            {
                                a.fact.max << shift
                            } else {
                                limit & !result.fact.zero
                            };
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
                            result.fact.max = u64::from(a.fact.max)
                                .checked_mul(u64::from(b.fact.max))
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
                        let offset = i64::from(constant.fact.constant.unwrap())
                            * if subtract { -1 } else { 1 };
                        let linear = if base.fact.bounds.is_some() {
                            size == 2 && !subtract
                        } else {
                            !subtract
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
                                        Some((
                                            name.clone(),
                                            (
                                                lo.checked_add(offset as u32)?,
                                                hi.checked_add(offset as u32)?,
                                            ),
                                        ))
                                    })
                                    .collect::<Option<BTreeMap<_, _>>>()
                                    .map(|objects| Bounds { objects });
                            }
                        }
                    } else if *op == Binary::Add && size == 2 {
                        let (pointer, index) = if matches!(a.affine.base, Base::Global(_))
                            && a.affine.index.is_none()
                        {
                            (a, b)
                        } else if matches!(b.affine.base, Base::Global(_))
                            && b.affine.index.is_none()
                        {
                            (b, a)
                        } else {
                            self.values[dst] = result;
                            return;
                        };
                        if let Base::Token(token) = index.affine.base {
                            result.affine = pointer.affine.clone();
                            result.affine.index = Some(token);
                            result.affine.offset += index.affine.offset;
                            result.fact.bounds = pointer.fact.bounds.as_ref().and_then(|bounds| {
                                bounds
                                    .objects
                                    .iter()
                                    .map(|(name, &(lo, hi))| {
                                        Some((name.clone(), (lo, hi.checked_add(index.fact.max)?)))
                                    })
                                    .collect::<Option<BTreeMap<_, _>>>()
                                    .map(|objects| Bounds { objects })
                            });
                        }
                    }
                }
            }
            _ => {}
        }
        self.values[dst] = result;
    }
}

fn parameter_facts_given_calls(program: &Program, safe_calls: &BTreeSet<String>) -> Vec<Vec<Fact>> {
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
    let mut facts = unknown.clone();
    // Each round can propagate only facts already proved in the preceding
    // round. Stopping early therefore loses optimizations, never correctness.
    for _ in 0..program.functions.len().min(16) {
        let mut incoming: Vec<Option<Vec<Fact>>> = vec![None; program.functions.len()];
        for (f, params) in program.functions.iter().zip(&facts) {
            // An unsafe write/call can precede a textual earlier instruction
            // through a backedge. Never reapply entry facts in that function.
            let unknown_parameters: Vec<_> = f
                .params
                .iter()
                .map(|&local| Fact::unknown(f.locals[local].size))
                .collect();
            let params = if safe_calls.contains(&f.name) {
                params
            } else {
                &unknown_parameters
            };
            let mut analysis = Analysis::new(f, params);
            for (at, inst) in f.instructions.iter().enumerate() {
                if let Inst::Call { function, args, .. } = inst {
                    if let Some(&callee) = names.get(function.as_str()) {
                        let values: Vec<_> = args
                            .iter()
                            .map(|&v| analysis.values[v].fact.clone())
                            .collect();
                        if let Some(prior) = &mut incoming[callee] {
                            for (a, b) in prior.iter_mut().zip(&values) {
                                a.join(b);
                            }
                        } else {
                            incoming[callee] = Some(values);
                        }
                    }
                }
                invalidate_unbounded(&mut analysis, at, inst, &objects, safe_calls);
                analysis.step_with_calls(at, inst, safe_calls);
            }
        }
        let next: Vec<_> = program
            .functions
            .iter()
            .enumerate()
            .map(|(i, f)| {
                if private(program, f) {
                    incoming[i].take().unwrap_or_else(|| unknown[i].clone())
                } else {
                    unknown[i].clone()
                }
            })
            .collect();
        if next == facts {
            break;
        }
        facts = next;
    }
    facts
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
pub(super) fn optimize(program: &Program, cache: &mut ProofCache) -> Program {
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
pub(super) struct ForwardCopy {
    pub source: ValueId,
    pub destination: ValueId,
    pub bytes: u16,
}
#[derive(Clone, Debug, Default)]
pub(super) struct Plan {
    pub copies: BTreeMap<usize, ForwardCopy>,
    pub skip: BTreeSet<usize>,
}
/// Plans refer to this exact program's instruction indexes. Build them after
/// preprocessing and consume them without changing the IR again.
pub(super) fn forward_plans(program: &Program, cache: &mut ProofCache) -> BTreeMap<String, Plan> {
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
        if plan.copies.is_empty() {
            continue;
        }
        let escaped = verify::escaped_values(f);
        // Layout still sees original snapshots, conservatively preserving all
        // source/destination lifetimes. Emission drops only computations made
        // dead by this exact plan, never unrelated memory accesses or guards.
        loop {
            let mut live = vec![false; f.values.len()];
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

/// A write that remains in a declared object cannot alter an unrelated frame.
/// Absolute numeric addresses and wrapped/out-of-object provenance do not pass.
fn write_bounded(
    analysis: &Analysis<'_>,
    instruction: &Inst,
    objects: &BTreeMap<&str, &Object>,
) -> bool {
    let (address, width) = match instruction {
        Inst::Store { address, src, .. } => (*address, u32::from(analysis.f.values[*src].size)),
        Inst::Fill { address, count, .. } => (*address, analysis.values[*count].fact.max),
        _ => return true,
    };
    if width == 0 {
        return true;
    }
    let pointer = &analysis.values[address];
    let global = pointer.fact.bounds.as_ref().is_some_and(|bounds| {
        !bounds.objects.is_empty()
            && bounds.objects.iter().all(|(name, &(low, high))| {
                objects.get(name.as_str()).is_some_and(|object| {
                    !object.read_only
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
fn invalidate_unbounded(
    analysis: &mut Analysis<'_>,
    at: usize,
    instruction: &Inst,
    objects: &BTreeMap<&str, &Object>,
    safe_calls: &BTreeSet<String>,
) {
    let unsafe_call =
        matches!(instruction, Inst::Call { function, .. } if !safe_calls.contains(function));
    if unsafe_call || !write_bounded(analysis, instruction, objects) {
        // An unbounded write can reach formal storage or an address-taken IR
        // snapshot through numeric target addresses, even without AddressLocal.
        analysis.parameters.clear();
        analysis.reset(at);
    }
}

/// Candidates begin optimistic but are only removed. Each removal invalidates
/// all callsite facts after an unsafe call/store before the next proof round.
/// The final set proves transitive writes as well as direct writes; callers may
/// therefore keep immutable formal facts only across members of this set.
fn write_proof(program: &Program) -> (Vec<Vec<Fact>>, BTreeSet<String>) {
    let objects = program
        .objects
        .iter()
        .map(|o| (o.name.as_str(), o))
        .collect();
    let mut safe: BTreeSet<_> = program.functions.iter().map(|f| f.name.clone()).collect();
    loop {
        let facts = parameter_facts_given_calls(program, &safe);
        let mut next = BTreeSet::new();
        for (f, parameters) in program.functions.iter().zip(&facts) {
            if !safe.contains(&f.name) {
                continue;
            }
            let mut analysis = Analysis::new(f, parameters);
            let mut bounded = true;
            for (at, instruction) in f.instructions.iter().enumerate() {
                let unsafe_call =
                    matches!(instruction, Inst::Call { function, .. } if !safe.contains(function));
                if unsafe_call || !write_bounded(&analysis, instruction, &objects) {
                    bounded = false;
                    break;
                }
                analysis.step_with_calls(at, instruction, &safe);
            }
            if bounded {
                next.insert(f.name.clone());
            }
        }
        if next == safe {
            return (facts, safe);
        }
        safe = next;
    }
}

struct Proof {
    parameters: Vec<Vec<Fact>>,
    bounded: BTreeSet<String>,
}

fn prove(program: &Program) -> Proof {
    let (mut facts, safe) = write_proof(program);
    // Copy recognition uses a simple block walk. For a function containing any
    // unsafe write/call, discard imported facts altogether rather than letting
    // an initial formal value leak across a later unknown-memory mutation.
    for (function, parameters) in program.functions.iter().zip(&mut facts) {
        if !safe.contains(&function.name) {
            *parameters = function
                .params
                .iter()
                .map(|&local| Fact::unknown(function.locals[local].size))
                .collect();
        }
    }
    Proof {
        parameters: facts,
        bounded: safe,
    }
}

/// ABI, frame and switch trials revisit the same IR. Global load reuse, CSE
/// and copy coalescing can each change it, including by reverting a subset
/// of functions in place. Compare the complete IR structurally before reusing
/// a proof. Keep at most two snapshots per candidate in a normal trial
/// (before and after copy coalescing), scoped to one compilation.
#[derive(Default)]
pub(super) struct ProofCache {
    entries: std::collections::VecDeque<(Program, Proof)>,
}

impl ProofCache {
    // One baseline plus three attempts each for globals and CSE.
    const LIMIT: usize = 2 * (1 + 3 + 3);

    fn get(&mut self, program: &Program) -> &Proof {
        if let Some(i) = self.entries.iter().position(|(key, _)| key == program) {
            return &self.entries[i].1;
        }
        if self.entries.len() == Self::LIMIT {
            self.entries.pop_front();
        }
        self.entries.push_back((program.clone(), prove(program)));
        &self.entries.back().unwrap().1
    }

    /// Direct and transitive writes must stay inside declared mutable
    /// objects. Numeric and private-frame aliases, unknown pointer writes
    /// and wrapping readonly addresses fail closed, even across calls.
    pub(super) fn bounded_writes(&mut self, program: &Program) -> BTreeSet<String> {
        self.get(program).bounded.clone()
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
