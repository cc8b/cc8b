//! A true first test allows loop rotation. Replacing the test with a
//! countdown also requires a comparison against a loop-invariant limit.
//! For example, both i < 10 and i < 10 - i are true at i = 0.

use super::{eval_binary, eval_cast, mask, sign_extend};
use crate::c99::{ir::*, verify};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Invariant,
    Counter,
    Derived,
}

#[derive(Clone, Copy)]
struct Sample {
    first: u32,
    origin: Origin,
}

pub(super) struct Entry {
    /// Exclusive upper limit for a direct unsigned byte counter comparison.
    /// The caller must still prove the step, reachability and absence of wrap.
    pub bound: Option<(Binary, u32)>,
}

/// The caller has proved that all loads here read the same nonvolatile
/// counter. Only constants that survive the back edge may seed the analysis.
pub(super) fn evaluate(
    f: &Function,
    instructions: &[Inst],
    constants: impl Iterator<Item = (ValueId, u32)>,
    initial: u32,
    condition: ValueId,
) -> Option<Entry> {
    use Origin::*;
    let mut values: BTreeMap<_, _> = constants
        .map(|(id, first)| {
            (
                id,
                Sample {
                    first,
                    origin: Invariant,
                },
            )
        })
        .collect();
    let mut bound = None;
    for inst in instructions {
        // IDs are mutable. Only the final definition feeds the branch.
        if verify::destination(inst) == Some(condition) {
            bound = None;
        }
        let (dst, first, origin) = match *inst {
            Inst::Address { dst, .. } => {
                values.remove(&dst);
                continue;
            }
            Inst::Const { dst, value } => (dst, value & mask(f.values[dst].size), Invariant),
            Inst::Load {
                dst,
                volatile: false,
                ..
            } => (dst, initial & mask(f.values[dst].size), Counter),
            Inst::Copy { dst, src } => {
                let sample = *values.get(&src)?;
                if f.values[dst] != f.values[src] {
                    return None;
                }
                (dst, sample.first, sample.origin)
            }
            Inst::Refine { value, lo, hi } => {
                let raw = values.get(&value)?.first;
                let ty = f.values[value];
                let actual = if ty.signed {
                    sign_extend(raw, ty.size)
                } else {
                    i64::from(raw)
                };
                if !(lo..=hi).contains(&actual) {
                    return None;
                }
                continue;
            }
            Inst::Cast { dst, src, boolean } => {
                let sample = *values.get(&src)?;
                let (from, to) = (f.values[src], f.values[dst]);
                let first = eval_cast(sample.first, from, to, boolean)?;
                let origin = match sample.origin {
                    Invariant => Invariant,
                    Counter if !boolean && !from.signed && to.size >= from.size => Counter,
                    _ => Derived,
                };
                (dst, first, origin)
            }
            Inst::Binary { dst, op, lhs, rhs } => {
                let a = *values.get(&lhs)?;
                let b = *values.get(&rhs)?;
                let ty = f.values[lhs];
                let first = eval_binary(op, a.first, b.first, ty, f.values[dst])?;
                if dst == condition && !ty.signed && a.origin == Counter && b.origin == Invariant {
                    let limit = b.first & mask(ty.size);
                    bound = match op {
                        Binary::Lt | Binary::Ne if initial < limit && limit <= 255 => {
                            Some((op, limit))
                        }
                        Binary::Le if initial <= limit && limit < 255 => Some((op, limit + 1)),
                        _ => None,
                    };
                }
                let origin = if a.origin == Invariant && b.origin == Invariant {
                    Invariant
                } else {
                    Derived
                };
                (dst, first, origin)
            }
            _ => return None,
        };
        values.insert(dst, Sample { first, origin });
    }
    (values.get(&condition)?.first != 0).then_some(Entry { bound })
}
