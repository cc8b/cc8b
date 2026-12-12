//! Bounded scalar contracts describe unsigned bit patterns, including signed
//! values. Disjoint intervals preserve a signed range that crosses zero.
use crate::ir::Type;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueConstraint {
    pub intervals: Vec<(u16, u16)>,
    pub known_zero: u16,
    pub known_one: u16,
}
impl ValueConstraint {
    pub fn full(ty: Type) -> Self {
        Self {
            intervals: vec![(0, ty.mask())],
            known_zero: !ty.mask(),
            known_one: 0,
        }
    }
    pub fn singleton(value: u16, ty: Type) -> Self {
        let value = value & ty.mask();
        Self {
            intervals: vec![(value, value)],
            known_zero: !value,
            known_one: value,
        }
    }
    pub fn contains(&self, value: u16) -> bool {
        self.known_zero & value == 0
            && self.known_one & value == self.known_one
            && self
                .intervals
                .iter()
                .any(|&(lo, hi)| lo <= value && value <= hi)
    }
    pub fn max_bound(&self) -> u16 {
        self.intervals
            .last()
            .map_or(0, |&(_, hi)| hi)
            .min(!self.known_zero)
    }
    pub fn min_bound(&self) -> u16 {
        self.intervals
            .first()
            .map_or(0, |&(lo, _)| lo)
            .max(self.known_one)
    }
    pub fn intersect(&self, other: &Self) -> Self {
        let known_zero = self.known_zero | other.known_zero;
        let known_one = self.known_one | other.known_one;
        let mut intervals = Vec::new();
        if known_zero & known_one == 0 {
            for &(a, b) in &self.intervals {
                for &(c, d) in &other.intervals {
                    let lo = a.max(c);
                    let hi = b.min(d);
                    if lo <= hi {
                        intervals.push((lo, hi));
                    }
                }
            }
        }
        intervals.sort_unstable();
        intervals.dedup();
        Self {
            intervals,
            known_zero,
            known_one,
        }
    }
    pub fn valid_for(&self, ty: Type) -> bool {
        ty != Type::BytePtr
            && self.intervals.len() <= 64
            && self
                .intervals
                .iter()
                .all(|&(lo, hi)| lo <= hi && hi <= ty.mask())
            && self.intervals.windows(2).all(|w| w[0].1 < w[1].0)
            && self.known_one & !ty.mask() == 0
    }
    pub fn exact(&self) -> Option<u16> {
        let lo = self.min_bound();
        let hi = self.max_bound();
        (lo == hi && self.contains(lo)).then_some(lo)
    }
}
