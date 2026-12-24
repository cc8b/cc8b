//! Coalesce a single-use aggregate snapshot and its immediate store when
//! both ranges are bounded and disjoint. A mutable source is safe too:
//! no write in the forward copy can affect any source byte. Keep the
//! snapshot for volatile accesses, escapes, possible overlap and unknowns.
use super::{ir::*, layout::Layout, verify::destination};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_SET: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Fact {
    Numbers(Vec<u16>),
    Global(usize, Vec<u16>),
    Local(usize, u16),
}

fn set(mut numbers: Vec<u16>) -> Option<Vec<u16>> {
    numbers.sort_unstable();
    numbers.dedup();
    (numbers.len() <= MAX_SET).then_some(numbers)
}

impl Fact {
    fn join(&self, other: &Self) -> Option<Self> {
        match (self, other) {
            (Self::Numbers(a), Self::Numbers(b)) => {
                Some(Self::Numbers(set(a.iter().chain(b).copied().collect())?))
            }
            (Self::Global(a, x), Self::Global(b, y)) if a == b => {
                Some(Self::Global(*a, set(x.iter().chain(y).copied().collect())?))
            }
            (Self::Local(a, x), Self::Local(b, y)) if a == b && x == y => Some(self.clone()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Cell {
    fact: Fact,
    /// A still-current value with the same complete local contents. Redefining
    /// that value detaches the relation before any later branch refinement.
    source: Option<ValueId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct State {
    values: Vec<Option<Fact>>,
    locals: Vec<Option<Cell>>,
}

impl State {
    fn clear(&mut self) {
        self.values.fill(None);
        self.locals.fill(None);
    }

    fn join(&mut self, other: &Self) -> bool {
        let old = self.clone();
        for (ours, theirs) in self.values.iter_mut().zip(&other.values) {
            *ours = ours
                .as_ref()
                .zip(theirs.as_ref())
                .and_then(|(a, b)| a.join(b));
        }
        for (ours, theirs) in self.locals.iter_mut().zip(&other.locals) {
            *ours = ours.as_ref().zip(theirs.as_ref()).and_then(|(a, b)| {
                Some(Cell {
                    fact: a.fact.join(&b.fact)?,
                    source: a.source.filter(|source| b.source == Some(*source)),
                })
            });
        }
        *self != old
    }

    fn define(&mut self, value: ValueId, fact: Option<Fact>) {
        for local in self.locals.iter_mut().flatten() {
            if local.source == Some(value) {
                local.source = None;
            }
        }
        self.values[value] = fact;
    }

    fn refine(&mut self, value: ValueId, fact: Fact) {
        self.values[value] = Some(fact.clone());
        for local in self.locals.iter_mut().flatten() {
            if local.source == Some(value) {
                local.fact = fact.clone();
            }
        }
    }
}

struct Context<'a> {
    program: &'a Program,
    function: &'a Function,
    frame: &'a dyn Layout,
}

impl Context<'_> {
    fn known(&self, value: ValueId) -> Option<Fact> {
        if let Some(n) = self.frame.constant(value) {
            return Some(Fact::Numbers(vec![(n as u16) & self.mask(value)?]));
        }
        let (name, offset) = self.frame.address(value)?;
        let offset = u16::try_from(offset).ok()?;
        self.program
            .objects
            .iter()
            .position(|o| name == self.frame.global_name(self.program, &o.name))
            .map(|id| Fact::Global(id, vec![offset]))
            .or_else(|| {
                self.function
                    .locals
                    .iter()
                    .enumerate()
                    .find(|(id, local)| {
                        !local.volatile && name == self.frame.local_name(self.function, *id)
                    })
                    .map(|(id, _)| Fact::Local(id, offset))
            })
    }

    fn mask(&self, value: ValueId) -> Option<u16> {
        let ty = self.function.values[value];
        if ty.signed {
            return None;
        }
        match ty.size {
            1 => Some(255),
            2 => Some(65535),
            _ => None,
        }
    }

    fn value(&self, state: &State, value: ValueId) -> Option<Fact> {
        state.values[value]
            .clone()
            .or_else(|| self.known(value))
            .or_else(|| {
                (self.function.values[value] == ValueType::BYTE)
                    .then(|| Fact::Numbers((0..256).collect()))
            })
    }

    fn binary(
        &self,
        state: &State,
        dst: ValueId,
        op: Binary,
        lhs: ValueId,
        rhs: ValueId,
    ) -> Option<Fact> {
        let a = self.value(state, lhs)?;
        let b = self.value(state, rhs)?;
        let mask = self.mask(dst)?;
        if let (Fact::Global(object, offsets), Fact::Numbers(numbers)) = (&a, &b) {
            if matches!(op, Binary::Add | Binary::Sub) && mask == 65535 {
                let mut result = Vec::new();
                for offset in offsets {
                    for number in numbers {
                        result.push(if op == Binary::Add {
                            offset.checked_add(*number)?
                        } else {
                            offset.checked_sub(*number)?
                        });
                    }
                }
                return Some(Fact::Global(*object, set(result)?));
            }
        }
        if let (Fact::Numbers(_), Fact::Global(_, _)) = (&a, &b) {
            if op == Binary::Add {
                return self.binary(state, dst, op, rhs, lhs);
            }
        }
        if let (Fact::Local(local, offset), Fact::Numbers(numbers)) = (&a, &b) {
            if numbers.len() == 1 && matches!(op, Binary::Add | Binary::Sub) && mask == 65535 {
                return Some(Fact::Local(
                    *local,
                    if op == Binary::Add {
                        offset.checked_add(numbers[0])?
                    } else {
                        offset.checked_sub(numbers[0])?
                    },
                ));
            }
        }
        let (Fact::Numbers(a), Fact::Numbers(b)) = (a, b) else {
            return None;
        };
        let mut result = BTreeSet::new();
        for a in a {
            for &b in &b {
                let value = match op {
                    Binary::Add => a.wrapping_add(b),
                    Binary::Sub => a.wrapping_sub(b),
                    Binary::Mul => a.wrapping_mul(b),
                    Binary::And => a & b,
                    Binary::Or => a | b,
                    Binary::Xor => a ^ b,
                    Binary::Shl if b < self.function.values[lhs].size * 8 => {
                        a.wrapping_shl(u32::from(b))
                    }
                    Binary::Shr if b < self.function.values[lhs].size * 8 => a >> b,
                    _ => return None,
                } & mask;
                result.insert(value);
                if result.len() > MAX_SET {
                    return None;
                }
            }
        }
        Some(Fact::Numbers(result.into_iter().collect()))
    }

    fn readonly_load(&self, address: Fact, width: u16) -> Option<Fact> {
        if !matches!(width, 1 | 2) {
            return None;
        }
        let Fact::Global(object, offsets) = address else {
            return None;
        };
        let object = &self.program.objects[object];
        if !object.read_only || !object.relocations.is_empty() {
            return None;
        }
        let mut values = Vec::new();
        for offset in offsets {
            let at = usize::from(offset);
            let bytes = object.data.get(at..at.checked_add(usize::from(width))?)?;
            values.push(
                u16::from(bytes[0])
                    | if width == 2 {
                        u16::from(bytes[1]) << 8
                    } else {
                        0
                    },
            );
        }
        Some(Fact::Numbers(set(values)?))
    }

    fn transfer(&self, state: &mut State, inst: &Inst, bounds: Option<(u32, u32)>) {
        let mut loaded_local = None;
        let result = match inst {
            Inst::Const { dst, value } => self
                .mask(*dst)
                .map(|mask| Fact::Numbers(vec![*value as u16 & mask])),
            Inst::Address { dst, .. } => self.known(*dst),
            Inst::Copy { src, .. } => self.value(state, *src),
            Inst::Cast {
                dst,
                src,
                boolean: false,
            } => match self.value(state, *src) {
                Some(Fact::Numbers(values)) => self.mask(*dst).and_then(|mask| {
                    Some(Fact::Numbers(set(values
                        .into_iter()
                        .map(|n| n & mask)
                        .collect())?))
                }),
                fact if self.function.values[*dst].size == self.function.values[*src].size => fact,
                _ => None,
            },
            Inst::Binary { dst, op, lhs, rhs } => self.binary(state, *dst, *op, *lhs, *rhs),
            Inst::WideningMul { dst, lhs, rhs } => {
                self.binary(state, *dst, Binary::Mul, *lhs, *rhs)
            }
            Inst::Load {
                dst,
                address,
                volatile: false,
            } => {
                let width = self.function.values[*dst].size;
                match self.value(state, *address) {
                    Some(Fact::Local(local, 0))
                        if !self.function.locals[local].volatile
                            && self.function.locals[local].size == width =>
                    {
                        loaded_local = Some(local);
                        state.locals[local]
                            .as_ref()
                            .map(|cell| cell.fact.clone())
                            .or_else(|| {
                                (self.function.values[*dst] == ValueType::BYTE)
                                    .then(|| Fact::Numbers((0..256).collect()))
                            })
                    }
                    Some(address) if self.mask(*dst).is_some() => {
                        self.readonly_load(address, width)
                    }
                    _ => None,
                }
            }
            Inst::Store {
                address,
                src,
                volatile: false,
            } => {
                let width = self.function.values[*src].size;
                match self.value(state, *address) {
                    Some(Fact::Local(local, offset))
                        if !self.function.locals[local].volatile
                            && usize::from(offset) + usize::from(width)
                                <= usize::from(self.function.locals[local].size) =>
                    {
                        state.locals[local] =
                            if offset == 0 && self.function.locals[local].size == width {
                                self.value(state, *src).map(|fact| Cell {
                                    fact,
                                    source: Some(*src),
                                })
                            } else {
                                None
                            };
                    }
                    Some(Fact::Global(object, offsets))
                        if !self.program.objects[object].read_only
                            && offsets.iter().all(|offset| {
                                usize::from(*offset) + usize::from(width)
                                    <= self.program.objects[object].data.len()
                            }) => {}
                    _ => state.clear(),
                }
                None
            }
            Inst::Call { .. }
            | Inst::Vram { .. }
            | Inst::FarLoad { .. }
            | Inst::FarStore { .. }
            | Inst::Fill { .. }
            | Inst::Load { volatile: true, .. }
            | Inst::Store { volatile: true, .. } => {
                state.clear();
                None
            }
            _ => None,
        };
        if let Some(dst) = destination(inst) {
            // Intersect the exact set with the interval proved at this
            // definition. This preserves strides, and permits checked
            // bounds on a selector to limit the resulting byte offset.
            let result = match (result, bounds) {
                (Some(Fact::Numbers(mut values)), Some((lo, hi))) => {
                    values.retain(|&v| (lo..=hi).contains(&u32::from(v)));
                    (!values.is_empty()).then_some(Fact::Numbers(values))
                }
                (other, _) => other,
            };
            let local_fact = result.clone();
            state.define(dst, result);
            if let Some(local) = loaded_local {
                state.locals[local] = local_fact.map(|fact| Cell {
                    fact,
                    source: Some(dst),
                });
            }
        }
    }

    /// Only an immediately preceding comparison is used. Nothing can redefine
    /// its operands between that comparison and the branch, including on loops.
    fn edge(&self, state: &mut State, at: usize, yes: bool) -> bool {
        let Inst::Branch { condition, .. } = self.function.instructions[at] else {
            return true;
        };
        let Some(Inst::Binary { dst, op, lhs, rhs }) = at
            .checked_sub(1)
            .and_then(|at| self.function.instructions.get(at))
        else {
            return true;
        };
        if *dst != condition || self.mask(*lhs).is_none() || self.mask(*rhs).is_none() {
            return true;
        }
        let (Some(Fact::Numbers(a)), Some(Fact::Numbers(b))) =
            (self.value(state, *lhs), self.value(state, *rhs))
        else {
            return true;
        };
        let compare = |a: u16, b: u16| match op {
            Binary::Eq => Some(a == b),
            Binary::Ne => Some(a != b),
            Binary::Lt => Some(a < b),
            Binary::Le => Some(a <= b),
            Binary::Gt => Some(a > b),
            Binary::Ge => Some(a >= b),
            _ => None,
        };
        if compare(0, 0).is_none() {
            return true;
        }
        let left: Vec<_> = a
            .iter()
            .copied()
            .filter(|a| b.iter().any(|b| compare(*a, *b) == Some(yes)))
            .collect();
        let right: Vec<_> = b
            .iter()
            .copied()
            .filter(|b| a.iter().any(|a| compare(*a, *b) == Some(yes)))
            .collect();
        if left.is_empty() || right.is_empty() {
            return false;
        }
        state.refine(*lhs, Fact::Numbers(left));
        state.refine(*rhs, Fact::Numbers(right));
        true
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Plan {
    pub source: ValueId,
    pub output: ValueId,
    pub size: u16,
    fixed: Option<[(usize, u16); 2]>,
}

impl Plan {
    /// Interleave equal-sized copies only for fixed spans. Two reads may
    /// overlap, but no destination may reach any other source or destination.
    pub(crate) fn independent(&self, other: &Self) -> bool {
        let (Some([a, b]), Some([x, y])) = (self.fixed, other.fixed) else {
            return false;
        };
        let apart =
            |(i, lo): (usize, u16), (j, hi): (usize, u16)| i != j || lo.abs_diff(hi) >= self.size;
        self.size == other.size && apart(b, x) && apart(a, y) && apart(b, y)
    }
}

pub(crate) fn plans(
    program: &Program,
    function: &Function,
    frame: &dyn Layout,
    uses: &[usize],
) -> BTreeMap<usize, Plan> {
    let mut candidates = BTreeSet::new();
    let mut definitions = vec![0; function.values.len()];
    let mut taken = vec![false; function.values.len()];
    for inst in &function.instructions {
        if let Some(dst) = destination(inst) {
            definitions[dst] += 1;
        }
        if let Inst::Address {
            address: Address::Value(value),
            ..
        } = inst
        {
            taken[*value] = true;
        }
    }
    for (at, pair) in function.instructions.windows(2).enumerate() {
        if let [Inst::Load {
            dst,
            address: source,
            volatile: false,
        }, Inst::Store {
            address,
            src,
            volatile: false,
        }] = pair
        {
            let size = function.values[*dst].size;
            if size > 4
                && dst == src
                && uses[*dst] == 1
                && !taken[*dst]
                && definitions[*dst] == 1
                && definitions[*source] == 1
                && definitions[*address] == 1
                && !taken[*source]
                && !taken[*address]
            {
                candidates.insert(at);
            }
        }
    }
    if candidates.is_empty() {
        return BTreeMap::new();
    }
    let Ok(edges) = crate::c99::verify::successors(function) else {
        return BTreeMap::new();
    };
    let bounds = super::range::unsigned_bounds(function, program).unwrap_or_default();
    let context = Context {
        program,
        function,
        frame,
    };
    let n = function.instructions.len();
    let mut entries = vec![None; n];
    entries[0] = Some(State {
        values: vec![None; function.values.len()],
        locals: vec![None; function.locals.len()],
    });
    let mut pending = VecDeque::from([0]);
    let mut queued = vec![false; n];
    queued[0] = true;
    let mut steps = 0;
    while let Some(at) = pending.pop_front() {
        queued[at] = false;
        steps += 1;
        if steps > n.saturating_mul(128) {
            return BTreeMap::new();
        }
        let mut state = entries[at].as_ref().unwrap().clone();
        context.transfer(
            &mut state,
            &function.instructions[at],
            bounds.results.get(at).copied().flatten(),
        );
        for (edge, &next) in edges[at].iter().enumerate() {
            let mut incoming = state.clone();
            if !context.edge(&mut incoming, at, edge == 0) {
                continue;
            }
            let changed = if let Some(entry) = &mut entries[next] {
                entry.join(&incoming)
            } else {
                entries[next] = Some(incoming);
                true
            };
            if changed && !queued[next] {
                pending.push_back(next);
                queued[next] = true;
            }
        }
    }
    let mut plans = BTreeMap::new();
    for at in candidates {
        let Some(state) = &entries[at] else { continue };
        let Inst::Load {
            dst,
            address: source,
            ..
        } = function.instructions[at]
        else {
            unreachable!()
        };
        let Inst::Store { address, .. } = function.instructions[at + 1] else {
            unreachable!()
        };
        let size = function.values[dst].size;
        let (Some(Fact::Global(input, offsets)), Some(Fact::Global(output, target))) =
            (context.value(state, source), context.value(state, address))
        else {
            continue;
        };
        let source_object = &program.objects[input];
        let target_object = &program.objects[output];
        let within = |starts: &[u16], object: &Object| {
            !starts.is_empty()
                && starts
                    .iter()
                    .all(|&offset| usize::from(offset) + usize::from(size) <= object.data.len())
        };
        if target_object.read_only
            || !within(&offsets, source_object)
            || !within(&target, target_object)
            || input == output
                && offsets
                    .iter()
                    .any(|&src| target.iter().any(|&dst| src.abs_diff(dst) < size))
        {
            continue;
        }
        plans.insert(
            at,
            Plan {
                source,
                output: address,
                size,
                fixed: match (offsets.as_slice(), target.as_slice()) {
                    (&[src], &[dst]) => Some([(input, src), (output, dst)]),
                    _ => None,
                },
            },
        );
    }
    plans
}
