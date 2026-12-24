//! Reuse of pure expressions within a basic block.
//!
//! Numbers identify captured bit patterns, not IR variable names. Every opaque
//! definition receives a fresh number, and redefining a variable removes that
//! variable from its old equivalence class. Thus mutable IR destinations and
//! repeated execution of a loop body cannot accidentally reuse an old result.
//! Blocks start with no available expressions; extending this to CFG joins
//! requires a separate availability/dominance proof, not matching static IDs.
//!
//! No loads or stores are removed here. Proven bounded object/local writes are
//! disjoint from unescaped snapshots. Calls, volatile accesses and every other
//! write forget all equalities, including copy aliases. Address-taken values
//! never participate, since an indirect write can change them independently.
use crate::c99::{ir::*, verify};
use std::collections::{BTreeMap, BTreeSet, HashMap};

mod offsets;

type Number = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Type(u16, bool);
impl From<ValueType> for Type {
    fn from(value: ValueType) -> Self {
        Self(value.size, value.signed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Operand(Number, Type);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum AddressKey {
    Global(String),
    Local(LocalId),
    Value(ValueId),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Operation {
    Const(u32),
    Address(AddressKey),
    Unary(u8, Operand),
    Binary(u8, Operand, Operand),
    Cast(bool, Operand),
    Rotate(u8, Operand),
    WideningMul(Operand, Operand),
    BcdAdd(u8, Operand, Operand),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Expression(Type, Operation);

#[derive(Clone, Copy, Debug)]
enum Property {
    Constant(u32),
    /// A declared object/local base, its byte size, and a 16-bit offset.
    Address(usize, u16),
}

fn mask(width: u16) -> u32 {
    if width == 4 {
        u32::MAX
    } else {
        (1u32 << (width * 8)) - 1
    }
}

struct State<'a> {
    function: &'a Function,
    objects: HashMap<&'a str, usize>,
    eligible: Vec<bool>,
    base: Number,
    values: Vec<Number>,
    available: BTreeMap<Number, BTreeSet<ValueId>>,
    expressions: BTreeMap<Expression, Number>,
    properties: BTreeMap<Number, Property>,
    next: Number,
}

impl<'a> State<'a> {
    fn new(program: &'a Program, function: &'a Function) -> Self {
        let escaped = verify::escaped_values(function);
        let eligible = function
            .values
            .iter()
            .enumerate()
            .map(|(id, ty)| matches!(ty.size, 1 | 2 | 4) && !escaped.contains(&id))
            .collect();
        let mut state = Self {
            function,
            objects: program
                .objects
                .iter()
                .map(|object| (object.name.as_str(), object.data.len()))
                .collect(),
            eligible,
            base: 0,
            values: vec![0; function.values.len()],
            available: BTreeMap::new(),
            expressions: BTreeMap::new(),
            properties: BTreeMap::new(),
            next: 1,
        };
        state.reset();
        state
    }

    fn fresh(&mut self) -> Number {
        let number = self.next;
        self.next += 1;
        number
    }

    fn assign(&mut self, dst: ValueId, number: Number) {
        if let Some(values) = self.available.get_mut(&self.values[dst]) {
            values.remove(&dst);
        }
        self.values[dst] = number;
        self.available.entry(number).or_default().insert(dst);
    }

    fn reset(&mut self) {
        self.expressions.clear();
        self.available.clear();
        self.properties.clear();
        // Reserve distinct identities for live-ins without constructing
        // singleton sets for every variable at every label or side effect.
        // Available expressions only refer to assignments made in this
        // block. Offsets retain numbers across blocks, so never recycle them.
        self.base = self.next;
        self.next += self.values.len() as Number;
    }

    fn number(&self, id: ValueId) -> Option<Number> {
        self.eligible[id].then(|| {
            let n = self.values[id];
            if n < self.base {
                self.base + id as Number
            } else {
                n
            }
        })
    }

    fn operand(&self, value: ValueId) -> Option<Operand> {
        Some(Operand(
            self.number(value)?,
            self.function.values[value].into(),
        ))
    }

    fn property(&self, value: ValueId) -> Option<Property> {
        self.properties.get(&self.number(value)?).copied()
    }

    fn bounded(&self, address: ValueId, width: usize) -> bool {
        matches!(self.property(address), Some(Property::Address(size, offset))
            if usize::from(offset).checked_add(width).is_some_and(|end| end <= size))
    }

    fn barrier(&self, inst: &Inst) -> bool {
        match inst {
            Inst::FarLoad { .. }
            | Inst::FarStore { .. }
            | Inst::Vram { .. }
            | Inst::Load { volatile: true, .. }
            | Inst::Store { volatile: true, .. }
            | Inst::Call { .. } => true,
            Inst::Store { address, src, .. } => {
                !self.bounded(*address, usize::from(self.function.values[*src].size))
            }
            Inst::Fill { address, count, .. } => match self.property(*count) {
                Some(Property::Constant(0)) => false,
                Some(Property::Constant(n)) if n <= 65535 => !self.bounded(*address, n as usize),
                _ => true,
            },
            _ => false,
        }
    }

    fn expression(&self, inst: &Inst, dst: ValueId) -> Option<Expression> {
        let ty = self.function.values[dst];
        let ordered = |mut lhs: Operand, mut rhs: Operand| {
            if lhs > rhs {
                std::mem::swap(&mut lhs, &mut rhs);
            }
            (lhs, rhs)
        };
        let op = match inst {
            Inst::Const { value, .. } => Operation::Const(*value & mask(ty.size)),
            Inst::Address { address, .. } => Operation::Address(match address {
                Address::Global(name) => AddressKey::Global(name.clone()),
                Address::Local(id) => AddressKey::Local(*id),
                Address::Value(id) => AddressKey::Value(*id),
            }),
            Inst::Unary { op, src, .. } => Operation::Unary(*op as u8, self.operand(*src)?),
            Inst::Binary { op, lhs, rhs, .. } => {
                let (lhs, rhs) = (self.operand(*lhs)?, self.operand(*rhs)?);
                let (lhs, rhs) = if matches!(
                    op,
                    Binary::Add
                        | Binary::Mul
                        | Binary::And
                        | Binary::Or
                        | Binary::Xor
                        | Binary::Eq
                        | Binary::Ne
                ) {
                    ordered(lhs, rhs)
                } else {
                    (lhs, rhs)
                };
                Operation::Binary(*op as u8, lhs, rhs)
            }
            Inst::Cast { src, boolean, .. } => Operation::Cast(*boolean, self.operand(*src)?),
            Inst::Rotate { src, left, .. } => Operation::Rotate(*left, self.operand(*src)?),
            Inst::WideningMul { lhs, rhs, .. } => {
                let (lhs, rhs) = ordered(self.operand(*lhs)?, self.operand(*rhs)?);
                Operation::WideningMul(lhs, rhs)
            }
            Inst::BcdAdd {
                lhs, rhs, bytes, ..
            } => Operation::BcdAdd(*bytes, self.operand(*lhs)?, self.operand(*rhs)?),
            _ => return None,
        };
        Some(Expression(ty.into(), op))
    }

    fn result_property(&self, inst: &Inst, dst: ValueId) -> Option<Property> {
        let width = self.function.values[dst].size;
        match inst {
            Inst::Const { value, .. } => Some(Property::Constant(*value & mask(width))),
            Inst::Address { address, .. } => match address {
                Address::Global(name) => self
                    .objects
                    .get(name.as_str())
                    .map(|&size| Property::Address(size, 0)),
                Address::Local(id) => Some(Property::Address(
                    usize::from(self.function.locals[*id].size),
                    0,
                )),
                Address::Value(_) => None,
            },
            Inst::Copy { src, .. } => self.property(*src),
            Inst::Cast { src, boolean, .. } => match self.property(*src) {
                Some(Property::Constant(mut value)) => {
                    let from = self.function.values[*src];
                    if *boolean {
                        value = u32::from(value != 0);
                    } else if from.signed
                        && from.size < 4
                        && value & (1 << (from.size * 8 - 1)) != 0
                    {
                        value |= !mask(from.size);
                    }
                    Some(Property::Constant(value & mask(width)))
                }
                Some(address @ Property::Address(..))
                    if !boolean && self.function.values[*src].size == width =>
                {
                    Some(address)
                }
                _ => None,
            },
            Inst::Binary {
                op: Binary::Add | Binary::Sub,
                lhs,
                rhs,
                ..
            } => {
                let add = matches!(
                    inst,
                    Inst::Binary {
                        op: Binary::Add,
                        ..
                    }
                );
                match (self.property(*lhs), self.property(*rhs)) {
                    (Some(Property::Constant(a)), Some(Property::Constant(b))) => {
                        Some(Property::Constant(
                            if add {
                                a.wrapping_add(b)
                            } else {
                                a.wrapping_sub(b)
                            } & mask(width),
                        ))
                    }
                    (Some(Property::Address(size, offset)), Some(Property::Constant(n)))
                        if width == 2 =>
                    {
                        Some(Property::Address(
                            size,
                            if add {
                                offset.wrapping_add(n as u16)
                            } else {
                                offset.wrapping_sub(n as u16)
                            },
                        ))
                    }
                    (Some(Property::Constant(n)), Some(Property::Address(size, offset)))
                        if width == 2 && add =>
                    {
                        Some(Property::Address(size, offset.wrapping_add(n as u16)))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn step(&mut self, inst: &Inst) -> Option<Inst> {
        if matches!(
            inst,
            Inst::Label(_)
                | Inst::Jump(_)
                | Inst::Branch { .. }
                | Inst::Return(_)
                | Inst::Trap { .. }
                | Inst::Guard { .. }
        ) || self.barrier(inst)
        {
            self.reset();
        }
        let dst = verify::destination(inst)?;
        if !self.eligible[dst] {
            return None;
        }
        let property = self.result_property(inst, dst);
        let mut replacement = None;
        let number = if let Inst::Copy { src, .. } = inst {
            self.number(*src).unwrap_or_else(|| self.fresh())
        } else if let Some(expression) = self.expression(inst, dst) {
            if let Some(&number) = self.expressions.get(&expression) {
                if let Some(&src) = self.available.get(&number).and_then(|set| set.last()) {
                    replacement = Some(Inst::Copy { dst, src });
                }
                number
            } else {
                let number = self.fresh();
                self.expressions.insert(expression, number);
                number
            }
        } else {
            self.fresh()
        };
        self.assign(dst, number);
        if let Some(property) = property {
            self.properties.insert(number, property);
        }
        replacement
    }
}

pub(crate) fn optimize(program: &Program) -> Program {
    let mut result = program.clone();
    for (original, output) in program.functions.iter().zip(&mut result.functions) {
        let mut state = State::new(program, original);
        let mut offsets = offsets::Offsets::default();
        for (at, (inst, next)) in original
            .instructions
            .iter()
            .zip(&mut output.instructions)
            .enumerate()
        {
            if let Some(replacement) = state.step(inst) {
                *next = replacement;
            }
            offsets.record(program, &state, at, inst);
        }
        offsets.apply(output);
    }
    result
}

/// Capture a scaled subscript once for multiple fields of the same record.
/// Only replace products. Each effective address remains independently
/// eligible for base-plus-index folding at its original use.
/// Only bypass a store when its complete access window is known to be
/// disjoint from private snapshots. Other effects retain the normal CSE
/// barriers, even if a later portion of this function is fully bounded.
pub(crate) fn reuse_products(
    program: &Program,
    f: &mut Function,
    disjoint: impl Fn(usize) -> bool,
) -> bool {
    let mut state = State::new(program, f);
    let mut replacements = Vec::new();
    for (at, inst) in f.instructions.iter().enumerate() {
        if matches!(
            inst,
            Inst::Store {
                volatile: false,
                ..
            }
        ) && disjoint(at)
        {
            continue;
        }
        if let Some(copy) = state.step(inst) {
            if matches!(inst, Inst::WideningMul { .. }) {
                replacements.push((at, copy));
            }
        }
    }
    if replacements.is_empty() {
        return false;
    }
    for (at, copy) in replacements {
        f.instructions[at] = copy;
    }
    super::opt::forward_copies(f);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_live_ins_keep_separate_identities_across_copies_and_barriers() {
        let p = crate::c99::compile(
            "#include <stdint.h>\nuint8_t probe(uint8_t x) { return x; }",
            &[],
            &["probe".into()],
            true,
        )
        .unwrap();
        let mut f = p.functions[0].clone();
        f.values = vec![ValueType::BYTE; 5];
        f.values.push(ValueType::WORD);
        f.instructions = vec![Inst::Address {
            dst: 5,
            address: Address::Value(4),
        }];
        let mut s = State::new(&p, &f);
        let a = s.number(0).unwrap();
        let b = s.number(1).unwrap();
        assert_ne!(a, b);
        assert_eq!(s.number(4), None);
        assert!(s.available.is_empty());
        s.step(&Inst::Copy { dst: 1, src: 0 });
        assert_eq!(s.number(1), Some(a));
        let add = |dst| Inst::Binary {
            dst,
            op: Binary::Add,
            lhs: 0,
            rhs: 1,
        };
        assert_eq!(s.step(&add(2)), None);
        assert_eq!(s.step(&add(3)), Some(Inst::Copy { dst: 3, src: 2 }));
        let prior: BTreeSet<_> = (0..6).filter_map(|i| s.number(i)).collect();
        s.step(&Inst::Label(3));
        assert!(s.available.is_empty());
        let after: BTreeSet<_> = (0..6).filter_map(|i| s.number(i)).collect();
        assert_eq!(after.len(), 5);
        assert!(after.is_disjoint(&prior));
        assert_eq!(s.number(4), None);
        assert_eq!(s.step(&add(3)), None);
        s.step(&Inst::Const { dst: 3, value: 7 });
        assert_eq!(s.step(&add(2)), None);
    }

    #[test]
    fn reuse_a_product_only_across_the_exact_proved_store() {
        let p = crate::c99::compile(
            "#include <stdint.h>\nuint16_t probe(uint8_t n, uint8_t *p) { *p = n; return n; }",
            &[],
            &["probe".into()],
            true,
        )
        .unwrap();
        let mut f = p.functions[0].clone();
        let (b, w) = (ValueType::BYTE, ValueType::WORD);
        f.values = vec![w, b, w, w, b, w, b, w, w];
        f.instructions = vec![
            Inst::Address {
                dst: 0,
                address: Address::Local(f.params[0]),
            },
            Inst::Load {
                dst: 1,
                address: 0,
                volatile: false,
            },
            Inst::Address {
                dst: 2,
                address: Address::Local(f.params[1]),
            },
            Inst::Load {
                dst: 3,
                address: 2,
                volatile: false,
            },
            Inst::Const { dst: 4, value: 13 },
            Inst::WideningMul {
                dst: 5,
                lhs: 1,
                rhs: 4,
            },
            Inst::Store {
                address: 3,
                src: 1,
                volatile: false,
            },
            Inst::Const { dst: 6, value: 13 },
            Inst::WideningMul {
                dst: 7,
                lhs: 6,
                rhs: 1,
            },
            Inst::Binary {
                dst: 8,
                op: Binary::Add,
                lhs: 5,
                rhs: 7,
            },
            Inst::Return(Some(8)),
        ];
        let mut trial = f.clone();
        assert!(reuse_products(&p, &mut trial, |at| at == 6));
        assert_eq!(
            trial
                .instructions
                .iter()
                .filter(|i| matches!(i, Inst::WideningMul { .. }))
                .count(),
            1
        );
        assert!(!reuse_products(&p, &mut f.clone(), |at| at == 7));
        for effect in [
            Inst::Const { dst: 1, value: 44 },
            Inst::Store {
                address: 3,
                src: 1,
                volatile: true,
            },
            Inst::Store {
                address: 3,
                src: 1,
                volatile: false,
            },
            Inst::Label(31),
        ] {
            let mut trial = f.clone();
            trial.instructions.insert(7, effect);
            assert!(!reuse_products(&p, &mut trial, |at| at == 6));
        }
    }
}
