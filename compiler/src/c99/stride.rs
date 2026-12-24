//! Strength reduction for a counted walk through a global record array.
//!
//! Recognize the typed recurrence `i = 0; i < n; ++i` with a private
//! pointer assigned `base + i * stride` at the start of every iteration.
//! Reuse that pointer's existing storage. The preheader holds base - stride
//! modulo 65536, which is never dereferenced. The original store then writes
//! exactly the same pointer on each iteration, including the final one.
//! For direct subscripts with no pointer slot, a bounded displacement can
//! instead use one private byte, advanced alongside the original counter.

use super::{ir::*, layout::Layout, verify};
use std::collections::BTreeSet;
use std::ops::Range;

/// Replace the address calculation by advancing the pointer. The store at
/// `address.end` publishes it, including when narrowing inserted a cast.
pub(crate) struct Walk {
    pub head: usize,
    pub latch: usize,
    pub body: Label,
    pub count: u8,
    pub address: Range<usize>,
    pub slot: LocalId,
    pub object: usize,
    pub initial: i16,
    pub stride: u8,
    pub result: ValueId,
}

/// Byte displacement of an indexed record, bounded on every executed trip.
pub(crate) struct Offset {
    pub head: usize,
    pub update: usize,
    pub at: usize,
    pub product: ValueId,
    pub stride: u8,
    pub maximum: u8,
}

enum Plan {
    Pointer(Walk),
    Offset(Offset),
}

struct Loop<'a> {
    f: &'a Function,
    program: &'a Program,
    frame: &'a dyn Layout,
    private: &'a BTreeSet<LocalId>,
    single_use: &'a [bool],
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

    // The outer loop must enter through the initialization and return
    // through the complete counter update. Inner loops can branch freely
    // *between* the cursor assignment and the update, but can neither
    // execute the assignment twice nor jump into the middle of the update.
    fn closed(&self, store: usize) -> bool {
        let body = store + 1..=self.latch - 4;
        self.edges.iter().enumerate().all(|(from, next)| {
            next.iter().all(|&to| {
                if !(self.head..=self.latch).contains(&to) {
                    return true;
                }
                if to == self.head {
                    return from + 1 == self.head || from == self.latch;
                }
                (self.head..self.latch).contains(&from)
                    && (from + 1 == to || (body.contains(&from) && body.contains(&to)))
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
            } if actual == op => (dst, lhs, rhs),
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

    /// Narrowing may have turned the widening multiply into a byte product
    /// followed by zero extension. Advancing a word cursor is equivalent
    /// only if the product cannot wrap on any executed iteration.
    fn byte_product(&self, at: usize, count: u8) -> Option<(LocalId, u8, ValueId, usize)> {
        let (index, stride, product) = self.byte_op(at, Binary::Mul)?;
        if !self.single_use[product] {
            return None;
        }
        let code = &self.f.instructions;
        if matches!(code[at + 2], Inst::WideningMul { .. }) {
            return Some((index, stride, product, at + 3));
        }
        let Inst::Cast {
            dst,
            src,
            boolean: false,
        } = code[at + 3]
        else {
            return None;
        };
        if src != product
            || self.f.values[product] != ValueType::BYTE
            || self.f.values[dst] != ValueType::WORD
            || !self.single_use[dst]
            || (count - 1).checked_mul(stride).is_none()
        {
            return None;
        }
        Some((index, stride, dst, at + 4))
    }

    /// An explicitly widened byte can scale past the first page. A word
    /// shift by k and multiplication by 2^k describe the same stride.
    fn word_product(&self, at: usize) -> Option<(LocalId, u8, ValueId, usize)> {
        let [Inst::Load {
            dst: byte,
            address,
            volatile: false,
        }, Inst::Cast {
            dst: wide,
            src,
            boolean: false,
        }, Inst::Const { dst: literal, .. }, Inst::Binary { dst, op, lhs, rhs }, ..] =
            self.f.instructions.get(at..)?
        else {
            return None;
        };
        if src != byte
            || lhs != wide
            || rhs != literal
            || self.f.values[*byte] != ValueType::BYTE
            || [*wide, *literal, *dst]
                .iter()
                .any(|&v| self.f.values[v] != ValueType::WORD || !self.single_use[v])
        {
            return None;
        }
        let scale = self.constant(*literal)?;
        let stride = match op {
            Binary::Mul => scale,
            Binary::Shl => 1u8.checked_shl(u32::from(scale))?,
            _ => return None,
        };
        Some((self.local(*address, 1)?, stride, *dst, at + 4))
    }

    fn product(&self, at: usize, count: u8) -> Option<(LocalId, u8, ValueId, usize)> {
        let (index, stride, product, add) = self
            .word_product(at)
            .or_else(|| self.byte_product(at, count))?;
        // Byte-pointer addition can still carry an explicit scale by the
        // element size. Discard only an unshared identity operation.
        let [Inst::Const { dst: size, .. }, Inst::Binary {
            dst,
            op: Binary::Mul,
            lhs,
            rhs,
        }, ..] = self.f.instructions.get(add..)?
        else {
            return Some((index, stride, product, add));
        };
        if *lhs != product
            || rhs != size
            || self.constant(*size)? != 1
            || [*size, *dst]
                .iter()
                .any(|&v| self.f.values[v] != ValueType::WORD || !self.single_use[v])
        {
            return None;
        }
        Some((index, stride, *dst, add + 2))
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

    /// A new displacement can advance at the latch only if each iteration
    /// sees the original counter and executes the entire update once.
    fn straight_line(&self, globals: &[bool]) -> bool {
        let code = &self.f.instructions;
        let update = self.latch - 4;
        globals.len() == code.len()
            && (self.head + 7..update).all(|at| match &code[at] {
                Inst::Store {
                    volatile: false, ..
                } => globals[at],
                Inst::Label(_) => true,
                other => super::opt::pure(other),
            })
            && self.closed(update)
    }

    fn recognize(&self, globals: &[bool]) -> Option<Plan> {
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
        let (index, stride, product, add) = self.product(read, count)?;
        let store = add + 1;
        if store >= latch - 4 {
            return None;
        }
        let Inst::Binary {
            dst: result,
            op: Binary::Add,
            lhs: base,
            rhs: addend,
        } = code[add]
        else {
            return None;
        };
        let (object, offset) = self.frame.object_address(self.program, base)?;
        if stride < 2
            || index != counter
            || addend != product
            || self.f.values[result] != ValueType::WORD
        {
            return None;
        }
        let slot = match code[store] {
            Inst::Store {
                address,
                src,
                volatile: false,
            } if src == result => self.local(address, 2)?,
            _ => {
                let maximum = (count - 1).checked_mul(stride)?;
                if count < 2 || !self.straight_line(globals) {
                    return None;
                }
                return Some(Plan::Offset(Offset {
                    head,
                    update: latch - 4,
                    at: add - 1,
                    product,
                    stride,
                    maximum,
                }));
            }
        };
        if !self.closed(store) {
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
                        || (name == pointer_name && at != store)
                    {
                        return None;
                    }
                }
            }
        }
        Some(Plan::Pointer(Walk {
            head,
            latch,
            body,
            count,
            address: read + 2..store,
            slot,
            object,
            initial: i16::try_from(offset).ok()?.checked_sub(i16::from(stride))?,
            stride,
            result,
        }))
    }
}

pub(crate) fn is_product(inst: &Inst) -> bool {
    matches!(
        inst,
        Inst::WideningMul { .. }
            | Inst::Binary {
                op: Binary::Mul | Binary::Shl,
                ..
            }
    )
}

/// The caller must still prove that indirect writes and calls cannot
/// change either local. Do not use these plans on an unproved frame.
pub(crate) fn walks(program: &Program, f: &Function, frame: &dyn Layout) -> Vec<Walk> {
    plans(program, f, frame, &[]).0
}

pub(crate) fn plans(
    program: &Program,
    f: &Function,
    frame: &dyn Layout,
    globals: &[bool],
) -> (Vec<Walk>, Vec<Offset>) {
    let mut result = Vec::new();
    let mut offsets = Vec::new();
    if !f.instructions.iter().any(is_product) {
        return (result, offsets);
    }
    let Ok(edges) = verify::successors(f) else {
        return (result, offsets);
    };
    let private = frame.private_locals(f);
    let single_use = verify::single_use_values(f);
    for (latch, inst) in f.instructions.iter().enumerate() {
        if matches!(inst, Inst::Jump(_)) {
            let walk = Loop {
                f,
                frame,
                program,
                private: &private,
                single_use: &single_use,
                edges: &edges,
                head: edges[latch][0],
                latch,
            };
            match walk.recognize(globals) {
                Some(Plan::Pointer(p)) => result.push(p),
                Some(Plan::Offset(p)) => offsets.push(p),
                None => {}
            }
        }
    }
    (result, offsets)
}
