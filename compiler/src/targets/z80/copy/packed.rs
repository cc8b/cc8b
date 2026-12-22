//! Fuse a little-endian byte pack, packed decimal addition, and unpack.
//!
//! The selected operation reads and writes each digit pair before moving to
//! the next. This is equivalent to the original snapshot only for distinct,
//! nonvolatile bytes in one proved mutable object. The RHS is still evaluated
//! completely before the first write. No property of its digits is assumed.

use super::*;

#[derive(Clone, Copy, Debug)]
pub(in crate::targets::z80) struct Update {
    pub address: ValueId,
    pub rhs: ValueId,
    pub bytes: u8,
}

struct Block<'a> {
    f: &'a Function,
    defs: Vec<Option<usize>>,
    uses: Vec<usize>,
}

impl Block<'_> {
    fn definition(&self, id: ValueId) -> Option<&Inst> {
        self.f.instructions.get(self.defs[id]?)
    }

    fn literal(&self, id: ValueId) -> Option<u32> {
        match self.definition(id)? {
            Inst::Const { value, .. } => Some(*value),
            _ => None,
        }
    }

    // Keep pointer identity explicit. Equal numeric offsets on different
    // snapshots (including reloads of the same pointer) do not suffice.
    fn address(&self, id: ValueId) -> Option<(ValueId, u32)> {
        let Inst::Binary {
            op: Binary::Add,
            lhs,
            rhs,
            ..
        } = *self.definition(id)?
        else {
            return None;
        };
        (self.f.values[id] == ValueType::WORD && self.f.values[lhs] == ValueType::WORD)
            .then_some((lhs, self.literal(rhs)?))
    }

    /// Walk the expression backwards. Each set bit in the result denotes one
    /// fully populated byte lane. Overlap, truncation and sign extension fail.
    fn lanes(
        &self,
        id: ValueId,
        lane: u32,
        base: &mut Option<ValueId>,
        reads: &mut Vec<usize>,
    ) -> Option<u32> {
        let ty = self.f.values[id];
        if self.uses[id] != 1 || ty.signed || lane >= 4 {
            return None;
        }
        let mask = match *self.definition(id)? {
            Inst::Load {
                address,
                volatile: false,
                ..
            } if ty == ValueType::BYTE => {
                let (pointer, offset) = self.address(address)?;
                if offset != lane || *base.get_or_insert(pointer) != pointer {
                    return None;
                }
                reads.push(self.defs[id]?);
                1 << lane
            }
            Inst::Cast {
                src,
                boolean: false,
                ..
            } => self.lanes(src, lane, base, reads)?,
            Inst::Binary {
                op: Binary::Shl,
                lhs,
                rhs,
                ..
            } => {
                let shift = self.literal(rhs)?;
                if shift % 8 != 0 || shift >= u32::from(ty.size) * 8 {
                    return None;
                }
                self.lanes(lhs, lane + shift / 8, base, reads)?
            }
            Inst::Binary {
                op: Binary::Or,
                lhs,
                rhs,
                ..
            } => {
                let left = self.lanes(lhs, lane, base, reads)?;
                let right = self.lanes(rhs, lane, base, reads)?;
                if left & right != 0 {
                    return None;
                }
                left | right
            }
            _ => return None,
        };
        (mask >> (lane + u32::from(ty.size)) == 0).then_some(mask)
    }

    fn extracted(&self, id: ValueId, result: ValueId, lane: u32) -> bool {
        let Some(&Inst::Cast {
            src,
            boolean: false,
            ..
        }) = self.definition(id)
        else {
            return false;
        };
        self.f.values[id] == ValueType::BYTE
            && self.uses[id] == 1
            && if lane == 0 {
                src == result
            } else {
                self.uses[src] == 1
                    && matches!(self.definition(src),
                    Some(&Inst::Binary { op: Binary::Shr, lhs, rhs, .. })
                    if lhs == result && self.literal(rhs) == Some(8 * lane))
            }
    }

    fn recognize(
        &self,
        at: usize,
        analysis: &Analysis<'_>,
        objects: &BTreeMap<&str, &Object>,
    ) -> Option<(Update, Vec<usize>)> {
        let Inst::BcdAdd {
            dst,
            lhs,
            rhs,
            bytes,
        } = self.f.instructions[at]
        else {
            return None;
        };
        if bytes < 2 || self.uses[dst] != usize::from(bytes) || self.defs[dst] != Some(at) {
            return None;
        }
        let mut base = None;
        let mut skip = Vec::new();
        if self.lanes(lhs, 0, &mut base, &mut skip)? != (1 << bytes) - 1 {
            return None;
        }
        let address = base?;
        if self.defs[address]? >= *skip.iter().min()?
            || !valid_object(&analysis.values[address], bytes.into(), objects, false)
        {
            return None;
        }
        let first = *skip.iter().min()?;
        // Delay only ordinary loads across pure computations and other
        // ordinary reads. In particular a guard or control edge is a barrier.
        if !self.f.instructions[first..at].iter().all(|i| {
            matches!(
                i,
                Inst::Const { .. }
                    | Inst::Address { .. }
                    | Inst::Cast { .. }
                    | Inst::Binary { .. }
                    | Inst::Load {
                        volatile: false,
                        ..
                    }
            )
        }) {
            return None;
        }
        let mut lane = 0;
        for (i, inst) in self.f.instructions.iter().enumerate().skip(at + 1) {
            match *inst {
                Inst::Const { .. }
                | Inst::Cast { .. }
                | Inst::Binary {
                    op: Binary::Add | Binary::Shr,
                    ..
                } => continue,
                Inst::Store {
                    address: to,
                    src,
                    volatile: false,
                } if self.address(to)? == (address, lane) && self.extracted(src, dst, lane) => {
                    skip.push(i);
                    lane += 1;
                    if lane == u32::from(bytes) {
                        skip.push(at);
                        return Some((
                            Update {
                                address,
                                rhs,
                                bytes,
                            },
                            skip,
                        ));
                    }
                }
                _ => return None,
            }
        }
        None
    }
}

pub(super) fn plan(
    f: &Function,
    facts: &[Fact],
    program: &Program,
    objects: &BTreeMap<&str, &Object>,
    plan: &mut Plan,
) {
    if !f
        .instructions
        .iter()
        .any(|i| matches!(i, Inst::BcdAdd { bytes: 2..=4, .. }))
    {
        return;
    }
    let (counts, escaped) = metadata(f);
    if !escaped.is_empty() {
        return;
    }
    let mut block = Block {
        f,
        defs: vec![None; f.values.len()],
        uses: vec![0; f.values.len()],
    };
    for (i, inst) in f.instructions.iter().enumerate() {
        if let Some(dst) = verify::destination(inst).filter(|&dst| counts[dst] == 1) {
            block.defs[dst] = Some(i);
        }
        for v in verify::uses(inst) {
            block.uses[v] += 1;
        }
    }
    let maxima = crate::c99::range::unsigned_operand_maxima(f, program).unwrap_or_default();
    let mut analysis = Analysis::new(f, facts);
    analysis.operand_maxima = &maxima;
    for (at, inst) in f.instructions.iter().enumerate() {
        if let Some((update, removed)) = block.recognize(at, &analysis, objects) {
            if removed.iter().all(|i| !plan.skip.contains(i)) {
                plan.updates.insert(at, update);
                plan.skip.extend(removed);
            }
        }
        analysis.step(at, inst);
    }
}
