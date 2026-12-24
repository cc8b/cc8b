//! Prove a byte dispatch on the original IR, before target-specific cleanup.
//! A ladder tests one captured selector. Every failed test must enter the next
//! test directly, and no other edge may enter the replaced region.
use super::{ir::*, verify};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct Plan {
    pub end: usize,
    pub omitted: BTreeSet<usize>,
    pub selector: ValueId,
    pub minimum: u8,
    pub targets: Vec<Label>,
    pub default: Label,
}

/// Only target layout, deferred loads, and the price of dispatch differ.
pub(crate) trait Target {
    fn constant(&self, value: ValueId) -> Option<u32>;
    fn profitable(&self, cases: usize, minimum: u8, span: usize) -> bool;

    /// A backend deferring a load must also check its backing storage.
    fn preserves_selector(
        &self,
        _inst: &Inst,
        _selector: ValueId,
        _definitions: &[Option<usize>],
    ) -> bool {
        false
    }
}

struct Case {
    selector: ValueId,
    key: u8,
    matched: Label,
    otherwise: Label,
    next: usize,
}

struct Facts<'a, T> {
    function: &'a Function,
    target: T,
    uses: &'a [usize],
    definitions: Vec<Option<usize>>,
    counts: Vec<usize>,
    escaped: BTreeSet<ValueId>,
    incoming: BTreeMap<Label, usize>,
}

impl<T: Target> Facts<'_, T> {
    /// Trace one captured unsigned byte through copies and integer promotions.
    /// A byte projected from a promoted byte is still the original snapshot.
    /// Otherwise the truncation itself starts a new capture. Small case
    /// constants alone cannot prove that a word selector fits in a byte.
    fn byte_snapshot(&self, value: ValueId, before: usize, depth: usize) -> Option<ValueId> {
        if depth == 8 || self.counts[value] != 1 || self.escaped.contains(&value) {
            return None;
        }
        let at = self.definitions[value]?;
        if at >= before {
            return None;
        }
        let ty = self.function.values[value];
        if ty.size == 1 && ty.signed {
            return None;
        }
        match self.function.instructions[at] {
            Inst::Copy { src, .. } => self.byte_snapshot(src, at, depth + 1),
            Inst::Cast {
                src,
                boolean: false,
                ..
            } if ty == ValueType::BYTE && self.function.values[src].size > 1 => {
                Some(self.byte_snapshot(src, at, depth + 1).unwrap_or(value))
            }
            Inst::Cast {
                src,
                boolean: false,
                ..
            } if self.function.values[src].size <= ty.size => {
                self.byte_snapshot(src, at, depth + 1)
            }
            _ if ty == ValueType::BYTE => Some(value),
            _ => None,
        }
    }

    fn comparison(&self, at: usize) -> Option<Case> {
        let code = &self.function.instructions;
        match *code.get(at)? {
            // After zero-test forwarding, the *false* edge selects case 0.
            Inst::Branch { condition, yes, no } => Some(Case {
                selector: condition,
                key: 0,
                matched: no,
                otherwise: yes,
                next: at + 1,
            }),
            Inst::Binary {
                dst,
                op: Binary::Eq,
                lhs,
                rhs,
            } => {
                let Inst::Branch { condition, yes, no } = *code.get(at + 1)? else {
                    return None;
                };
                if condition != dst
                    || self.uses[dst] != 1
                    || self.counts[dst] != 1
                    || self.escaped.contains(&dst)
                {
                    return None;
                }
                let (selector, key) = if let Some(value) = self.target.constant(rhs) {
                    (lhs, value)
                } else {
                    (rhs, self.target.constant(lhs)?)
                };
                Some(Case {
                    selector,
                    key: u8::try_from(key).ok()?,
                    matched: yes,
                    otherwise: no,
                    next: at + 2,
                })
            }
            _ => None,
        }
    }

    fn dispatch_input(
        &self,
        mut selector: ValueId,
        snapshot: ValueId,
        start: usize,
        end: usize,
    ) -> (ValueId, BTreeSet<usize>) {
        // At dispatch the original operand is live. An earlier byte may
        // already occupy a reused physical slot. Only walk the operand
        // back through a contiguous run of removed captures and constants
        // that require no storage. That leaves the source live at the
        // last emitted instruction, even with the original allocation.
        let code = &self.function.instructions;
        let mut adjacent = true;
        // Count the uses that survive this plan. Each omitted capture
        // releases its one use of its source without rescanning the CFG.
        let mut remaining = self.uses.to_vec();
        for inst in &code[start..=end] {
            for value in verify::uses(inst) {
                remaining[value] -= 1;
            }
        }
        let mut omitted = BTreeSet::new();
        for at in (0..start).rev() {
            let (dst, src) = match code[at] {
                Inst::Const { dst, .. } if self.target.constant(dst).is_some() => continue,
                Inst::Copy { dst, src }
                | Inst::Cast {
                    dst,
                    src,
                    boolean: false,
                } => (dst, src),
                _ => {
                    adjacent = false;
                    continue;
                }
            };
            // A truncation of an arbitrary word starts a fresh snapshot,
            // so the source itself must have the same byte provenance.
            if (dst == selector && !adjacent)
                || self.byte_snapshot(dst, start, 0) != Some(snapshot)
                || self.byte_snapshot(src, at, 0) != Some(snapshot)
                || remaining[dst] != 0
            {
                adjacent = false;
                continue;
            }
            if dst == selector {
                selector = src;
            }
            remaining[src] -= 1;
            omitted.insert(at);
        }
        (selector, omitted)
    }

    fn plan(&self, start: usize) -> Option<Plan> {
        let first = self.comparison(start)?;
        let selector = first.selector;
        let snapshot = self.byte_snapshot(selector, start, 0)?;
        // All selector captures must belong to this execution of the source
        // byte. The prefix may initialize a proven separate local, but no
        // control edge or unknown write may make a prior widening copy stand
        // in for the current byte. Check deferred backing storage as well as
        // explicit temporary aliases before allowing a bounded local store.
        let definition = self.definitions[snapshot]?;
        if self.function.instructions[definition + 1..start]
            .iter()
            .any(|inst| {
                !matches!(
                    inst,
                    Inst::Const { .. }
                        | Inst::Address { .. }
                        | Inst::Copy { .. }
                        | Inst::Cast { .. }
                        | Inst::Unary { .. }
                        | Inst::Binary { .. }
                        | Inst::Rotate { .. }
                        | Inst::WideningMul { .. }
                        | Inst::BcdAdd { .. }
                ) && !self
                    .target
                    .preserves_selector(inst, selector, &self.definitions)
            })
        {
            return None;
        }
        let mut cases = BTreeMap::new();
        let mut interior = BTreeSet::new();
        let mut case = first;
        let code = &self.function.instructions;
        let (end, default) = loop {
            if cases.insert(case.key, case.matched).is_some()
                || self.incoming.get(&case.otherwise) != Some(&1)
                || !matches!(code.get(case.next), Some(Inst::Label(label)) if *label == case.otherwise)
            {
                return None;
            }
            interior.insert(case.otherwise);
            let mut at = case.next + 1;
            if let Inst::Jump(default) = code.get(at)? {
                break (at, *default);
            }
            // Narrowing may introduce a fresh conversion of the same
            // captured selector in each arm. Only consume a conversion
            // used by this test alone. byte_snapshot checks the widths,
            // definitions and address escapes along the complete chain.
            let converted = match code.get(at)? {
                Inst::Cast {
                    dst,
                    boolean: false,
                    ..
                }
                | Inst::Copy { dst, .. }
                    if self.uses[*dst] == 1 =>
                {
                    at += 1;
                    Some(*dst)
                }
                _ => None,
            };
            match code.get(at)? {
                // A direct zero branch has no constant after dead-code removal.
                Inst::Branch { .. } => {}
                Inst::Const { dst, .. } => {
                    self.target.constant(*dst)?;
                    at += 1;
                }
                _ => return None,
            }
            case = self.comparison(at)?;
            if converted.is_some_and(|dst| dst != case.selector)
                || self.byte_snapshot(case.selector, at, 0)? != snapshot
            {
                return None;
            }
        };
        if cases.len() < 6
            || interior.contains(&default)
            || cases.values().any(|target| interior.contains(target))
        {
            return None;
        }
        let minimum = *cases.keys().next()?;
        let maximum = *cases.keys().next_back()?;
        let span = usize::from(maximum) - usize::from(minimum) + 1;
        if cases.len() * 2 < span || !self.target.profitable(cases.len(), minimum, span) {
            return None;
        }
        let targets = (minimum..=maximum)
            .map(|value| cases.get(&value).copied().unwrap_or(default))
            .collect();
        let (selector, omitted) = self.dispatch_input(selector, snapshot, start, end);
        Some(Plan {
            end,
            omitted,
            selector,
            minimum,
            targets,
            default,
        })
    }
}

pub(crate) fn plans(f: &Function, target: impl Target, uses: &[usize]) -> BTreeMap<usize, Plan> {
    let mut facts = Facts {
        function: f,
        target,
        uses,
        definitions: vec![None; f.values.len()],
        counts: vec![0; f.values.len()],
        escaped: BTreeSet::new(),
        incoming: BTreeMap::new(),
    };
    for (at, inst) in f.instructions.iter().enumerate() {
        if let Some(dst) = verify::destination(inst) {
            facts.definitions[dst] = Some(at);
            facts.counts[dst] += 1;
        }
        match inst {
            Inst::Address {
                address: Address::Value(value),
                ..
            } => {
                facts.escaped.insert(*value);
            }
            Inst::Jump(label) => *facts.incoming.entry(*label).or_default() += 1,
            Inst::Branch { yes, no, .. } => {
                *facts.incoming.entry(*yes).or_default() += 1;
                *facts.incoming.entry(*no).or_default() += 1;
            }
            _ => {}
        }
    }
    let mut result = BTreeMap::new();
    let mut at = 0;
    while at < f.instructions.len() {
        if let Some(plan) = facts.plan(at) {
            let next = plan.end + 1;
            result.insert(at, plan);
            at = next;
        } else {
            at += 1;
        }
    }
    result
}
