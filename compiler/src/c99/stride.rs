//! Strength reduction for a counted walk through a global record array.
//!
//! Recognize the typed recurrence `i = 0; i < n; ++i` with a private
//! pointer assigned `base + i * stride` at the start of every iteration.
//! Reuse that pointer's existing storage. The preheader holds base - stride
//! modulo 65536, which is never dereferenced. The original store then writes
//! exactly the same pointer on each iteration, including the final one.
//! No extra live temporary, register convention or RAM allocation is needed.

use super::{ir::*, layout::Layout, verify};
use std::collections::BTreeSet;

/// The multiply and the following address addition can be replaced by
/// advancing the pointer. The store immediately after them publishes it.
pub(crate) struct Walk {
    pub head: usize,
    pub body: Label,
    pub count: u8,
    pub multiply: usize,
    pub slot: LocalId,
    pub object: usize,
    pub initial: i16,
    pub stride: u8,
    pub result: ValueId,
}

struct Loop<'a> {
    f: &'a Function,
    program: &'a Program,
    frame: &'a dyn Layout,
    private: &'a BTreeSet<LocalId>,
    edges: &'a [Vec<usize>],
    head: usize,
    latch: usize,
}

impl Loop<'_> {
    fn local(&self, value: ValueId, size: u16) -> Option<LocalId> {
        let (name, 0) = self.frame.address(value)? else {
            return None;
        };
        self.private
            .iter()
            .copied()
            .find(|&id| self.f.locals[id].size == size && name == self.frame.local_name(self.f, id))
    }

    fn constant(&self, v: ValueId) -> Option<u8> {
        u8::try_from(self.frame.constant(v)?).ok()
    }

    // Single entry through the initialization and a single back edge.
    // In particular no continue can skip the update or repeat the multiply.
    fn closed(&self) -> bool {
        self.edges.iter().enumerate().all(|(from, next)| {
            next.iter().all(|&to| {
                if !(self.head..=self.latch).contains(&to) {
                    return true;
                }
                if to == self.head {
                    return from + 1 == self.head || from == self.latch;
                }
                from >= self.head && from < to && (to != self.head + 6 || from == self.head + 5)
            })
        })
    }

    /// Read a private byte and combine it with a freshly defined literal.
    /// Match the exact IDs as well as the types. Mutable IR permits a
    /// definition between a load and a use to reuse the load's ID.
    fn byte_op(&self, at: usize, op: Binary) -> Option<(LocalId, u8, ValueId)> {
        let code = &self.f.instructions;
        let Inst::Load {
            dst: byte,
            address,
            volatile: false,
        } = code[at]
        else {
            return None;
        };
        let Inst::Const { dst: literal, .. } = code[at + 1] else {
            return None;
        };
        let (result, lhs, rhs) = match code[at + 2] {
            Inst::Binary {
                op: actual,
                dst,
                lhs,
                rhs,
            } if actual == op && op != Binary::Mul => (dst, lhs, rhs),
            Inst::WideningMul { dst, lhs, rhs } if op == Binary::Mul => (dst, lhs, rhs),
            _ => return None,
        };
        if byte == literal
            || byte != lhs
            || rhs != literal
            || self.f.values[byte] != ValueType::BYTE
        {
            return None;
        }
        Some((self.local(address, 1)?, self.constant(literal)?, result))
    }

    fn counter(&self) -> Option<(LocalId, Label, u8)> {
        let code = &self.f.instructions;
        let (head, latch) = (self.head, self.latch);
        let Inst::Store {
            address: start,
            src: zero,
            volatile: false,
        } = code[head - 1]
        else {
            return None;
        };
        let (counter, limit, predicate) = self.byte_op(head + 2, Binary::Lt)?;
        let Inst::Branch { condition, yes, no } = code[head + 5] else {
            return None;
        };
        if !matches!(code[head + 1], Inst::Address { .. })
            || self.local(start, 1)? != counter
            || self.constant(zero)? != 0
            || limit == 0
            || predicate != condition
            || code[head + 6] != Inst::Label(yes)
            || code.get(latch + 1) != Some(&Inst::Label(no))
        {
            return None;
        }
        let (updated, step, next) = self.byte_op(latch - 4, Binary::Add)?;
        let Inst::Store {
            address,
            src,
            volatile: false,
        } = code[latch - 1]
        else {
            return None;
        };
        (updated == counter
            && step == 1
            && self.local(address, 1)? == counter
            && next == src
            && self.f.values[next] == ValueType::BYTE)
            .then_some((counter, yes, limit))
    }

    fn recognize(&self) -> Option<Walk> {
        let code = &self.f.instructions;
        let (head, latch) = (self.head, self.latch);
        if head == 0 || latch < head + 16 {
            return None;
        }
        let (counter, body, count) = self.counter()?;
        // Before the first element assignment allow only rematerialized
        // addresses/constants and a direct read of the same byte counter.
        let start = head + 7;
        let read = start
            + code[start..latch - 4].iter().position(|i| {
                !matches!(
                    i,
                    Inst::Address { .. }
                        | Inst::Const { .. }
                        | Inst::Binary {
                            op: Binary::Add,
                            ..
                        }
                )
            })?;
        let (index, stride, product) = self.byte_op(read, Binary::Mul)?;
        let Inst::Binary {
            dst: result,
            op: Binary::Add,
            lhs: base,
            rhs: addend,
        } = code[read + 3]
        else {
            return None;
        };
        let Inst::Store {
            address: pointer,
            src,
            volatile: false,
        } = code[read + 4]
        else {
            return None;
        };
        let slot = self.local(pointer, 2)?;
        let (global, offset) = self.frame.address(base)?;
        let object = self
            .program
            .objects
            .iter()
            .position(|object| self.frame.global_name(self.program, &object.name) == global)?;
        if stride < 2
            || stride.is_power_of_two()
            || index != counter
            || addend != product
            || result != src
            || self.f.values[result] != ValueType::WORD
            || self
                .f
                .instructions
                .iter()
                .flat_map(verify::uses)
                .filter(|&v| v == product)
                .count()
                != 1
            || !self.closed()
        {
            return None;
        }

        // The caller proved frame isolation, including all callees. Explicit
        // writes to either local (even a partial alias) are the only remaining
        // way to break the recurrence.
        let index_name = self.frame.local_name(self.f, counter);
        let pointer_name = self.frame.local_name(self.f, slot);
        for (at, inst) in code.iter().enumerate().take(latch).skip(head) {
            if let Inst::Store { address, .. } = inst {
                if let Some((name, _)) = self.frame.address(*address) {
                    if (name == index_name && at != latch - 1)
                        || (name == pointer_name && at != read + 4)
                    {
                        return None;
                    }
                }
            }
        }
        Some(Walk {
            head,
            body,
            count,
            multiply: read + 2,
            slot,
            object,
            initial: i16::try_from(offset).ok()?.checked_sub(i16::from(stride))?,
            stride,
            result,
        })
    }
}

/// The caller must still prove that indirect writes and calls cannot
/// change either local. Do not use these plans on an unproved frame.
pub(crate) fn walks(program: &Program, f: &Function, frame: &dyn Layout) -> Vec<Walk> {
    let mut result = Vec::new();
    if !f
        .instructions
        .iter()
        .any(|i| matches!(i, Inst::WideningMul { .. }))
    {
        return result;
    }
    let Ok(edges) = verify::successors(f) else {
        return result;
    };
    let private = frame.private_locals(f);
    for (latch, inst) in f.instructions.iter().enumerate() {
        if matches!(inst, Inst::Jump(_)) {
            let walk = Loop {
                f,
                frame,
                program,
                private: &private,
                edges: &edges,
                head: edges[latch][0],
                latch,
            };
            if let Some(plan) = walk.recognize() {
                result.push(plan);
            }
        }
    }
    result
}
