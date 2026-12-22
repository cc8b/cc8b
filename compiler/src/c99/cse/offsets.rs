//! Express neighboring array subscripts as displacements from a live address.
//!
//! An index such as (uint8_t)(i + k) can wrap *before* becoming a word.
//! Require a non-wrapping byte sum before carrying a displacement through
//! zero extension. Word address differences are exact modulo 65536.
//! Numbers come from the enclosing block's expression table. Its fresh
//! numbers across barriers invalidate both the object and the index.

use super::*;
use crate::c99::{opt, range};

#[derive(Clone, Copy)]
struct Index {
    base: Number,
    offset: u16,
}

struct AddressAt {
    pointer: Number,
    offset: u16,
}

struct Step {
    at: usize,
    dst: ValueId,
    src: ValueId,
    delta: u16,
}

#[derive(Default)]
pub(super) struct Offsets {
    indices: BTreeMap<Number, Index>,
    addresses: BTreeMap<(Number, Number), AddressAt>,
    bounds: Option<Vec<[Option<u32>; 2]>>,
    steps: Vec<Step>,
}

impl Offsets {
    fn index(&self, state: &State<'_>, id: ValueId) -> Option<Index> {
        let base = state.values[id]?;
        Some(
            self.indices
                .get(&base)
                .copied()
                .unwrap_or(Index { base, offset: 0 }),
        )
    }

    fn derive(&mut self, p: &Program, state: &State<'_>, at: usize, inst: &Inst) -> Option<Index> {
        let f = state.function;
        match *inst {
            Inst::Cast {
                dst,
                src,
                boolean: false,
            } if f.values[src] == ValueType::BYTE && f.values[dst] == ValueType::WORD => {
                self.index(state, src)
            }
            Inst::Binary { dst, op, lhs, rhs } => {
                let (index, delta) = match (state.property(lhs), state.property(rhs)) {
                    (None, Some(Property::Constant(n))) => (lhs, n),
                    (Some(Property::Constant(n)), None) => (rhs, n),
                    _ => return None,
                };
                let mut index = self.index(state, index)?;
                match op {
                    // Scaling by the size of a byte is an identity.
                    Binary::Mul if delta == 1 => return Some(index),
                    Binary::Add if f.values[dst] == ValueType::WORD => {}
                    Binary::Add if f.values[dst] == ValueType::BYTE => {
                        let bounds = self.bounds.get_or_insert_with(|| {
                            range::unsigned_operand_maxima(f, p).unwrap_or_default()
                        });
                        let [Some(a), Some(b)] = *bounds.get(at)? else {
                            return None;
                        };
                        if a.checked_add(b)? > 255 {
                            return None;
                        }
                    }
                    _ => return None,
                }
                index.offset = index.offset.wrapping_add(delta as u16);
                Some(index)
            }
            _ => None,
        }
    }

    /// Called after numbering this definition. An in-place update no longer
    /// has the input identity, so leave it to ordinary expression reuse.
    pub(super) fn record(&mut self, p: &Program, state: &State<'_>, at: usize, inst: &Inst) {
        let dst = match *inst {
            Inst::Cast { dst, src, .. } if src != dst => dst,
            Inst::Binary {
                dst,
                op: Binary::Add | Binary::Mul,
                lhs,
                rhs,
            } if lhs != dst && rhs != dst => dst,
            _ => return,
        };
        let Some(number) = state.values[dst] else {
            return;
        };
        let ty = state.function.values[dst];
        if !matches!(ty, ValueType::BYTE | ValueType::WORD) || state.property(dst).is_some() {
            return;
        }
        if let Some(index) = self.derive(p, state, at, inst) {
            self.indices.insert(number, index);
            return;
        }
        let Inst::Binary {
            op: Binary::Add,
            lhs,
            rhs,
            ..
        } = *inst
        else {
            return;
        };
        if ty != ValueType::WORD {
            return;
        }
        let (base, index) = match (state.property(lhs), state.property(rhs)) {
            (Some(Property::Address(..)), None) => (lhs, rhs),
            (None, Some(Property::Address(..))) => (rhs, lhs),
            _ => return,
        };
        let (Some(object), Some(index)) = (state.values[base], self.index(state, index)) else {
            return;
        };
        let current = AddressAt {
            pointer: number,
            offset: index.offset,
        };
        let Some(prior) = self.addresses.insert((object, index.base), current) else {
            return;
        };
        let delta = index.offset.wrapping_sub(prior.offset);
        if delta == 0 {
            return;
        }
        // A copy can share the number yet have a different signedness.
        if let Some(&src) = state.available.get(&prior.pointer).and_then(|ids| {
            ids.iter()
                .rev()
                .find(|&&id| state.function.values[id] == ValueType::WORD)
        }) {
            self.steps.push(Step {
                at,
                dst,
                src,
                delta,
            });
        }
    }

    pub(super) fn apply(self, f: &mut Function) {
        if self.steps.is_empty() {
            return;
        }
        let mut trial = f.clone();
        let mut steps = self.steps.into_iter().peekable();
        let mut output = Vec::with_capacity(trial.instructions.len() + steps.len());
        for (at, inst) in trial.instructions.into_iter().enumerate() {
            if let Some(step) = steps.next_if(|step| step.at == at) {
                let rhs = trial.values.len();
                trial.values.push(ValueType::WORD);
                output.push(Inst::Const {
                    dst: rhs,
                    value: u32::from(step.delta),
                });
                output.push(Inst::Binary {
                    dst: step.dst,
                    op: Binary::Add,
                    lhs: step.src,
                    rhs,
                });
            } else {
                output.push(inst);
            }
        }
        trial.instructions = output;
        if opt::prune_values(&mut trial).is_ok() {
            *f = trial;
        }
    }
}
