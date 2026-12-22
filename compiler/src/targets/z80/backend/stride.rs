//! Strength reduction for a counted walk through a global record array.
//!
//! Recognize the typed recurrence `i = 0; i < n; ++i` with a private
//! pointer assigned `base + i * stride` at the start of every iteration.
//! Reuse that pointer's existing storage. The preheader holds base - stride
//! modulo 65536, which is never dereferenced. The original store then writes
//! exactly the same pointer on each iteration, including the final one.
//! No extra live temporary, register convention or RAM allocation is needed.

use super::*;

pub(super) enum Action {
    Seed {
        slot: String,
        initial: String,
    },
    Advance {
        slot: String,
        stride: u8,
        result: ValueId,
    },
}

type Actions = BTreeMap<usize, Action>;

struct Loop<'a> {
    f: &'a Function,
    frame: &'a Frame,
    edges: &'a [Vec<usize>],
    head: usize,
    latch: usize,
}

impl Loop<'_> {
    fn local(&self, value: ValueId, size: u16) -> Option<&str> {
        let Known::Address(name, 0) = self.frame.known[value].as_ref()? else {
            return None;
        };
        self.f.locals.iter().enumerate().find_map(|(id, l)| {
            (l.size == size
                && !l.volatile
                && !self.f.params.contains(&id)
                && *name == layout::local(self.f, id))
            .then_some(name.as_str())
        })
    }

    fn constant(&self, v: ValueId) -> Option<u8> {
        let Known::Constant(value) = self.frame.known[v].as_ref()? else {
            return None;
        };
        u8::try_from(*value).ok()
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
    fn byte_op(&self, at: usize, op: Binary) -> Option<(&str, u8, ValueId)> {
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

    fn counter(&self) -> Option<&str> {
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
            .then_some(counter)
    }

    fn recognize(&self) -> Option<[(usize, Action); 2]> {
        let code = &self.f.instructions;
        let (head, latch) = (self.head, self.latch);
        if head == 0 || latch < head + 16 {
            return None;
        }
        let counter = self.counter()?;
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
        let Known::Address(global, offset) = self.frame.known[base].as_ref()? else {
            return None;
        };
        if stride < 2
            || stride.is_power_of_two()
            || index != counter
            || addend != product
            || result != src
            || self.f.values[result] != ValueType::WORD
            || !global.starts_with("__eb_obj_")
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
        for (at, inst) in code.iter().enumerate().take(latch).skip(head) {
            if let Inst::Store { address, .. } = inst {
                if let Some(Known::Address(name, _)) = &self.frame.known[*address] {
                    if (name == counter && at != latch - 1) || (name == slot && at != read + 4) {
                        return None;
                    }
                }
            }
        }
        let initial = expression(global, offset.checked_sub(i16::from(stride))?);
        Some([
            (
                head,
                Action::Seed {
                    slot: slot.into(),
                    initial,
                },
            ),
            (
                read + 2,
                Action::Advance {
                    slot: slot.into(),
                    stride,
                    result,
                },
            ),
        ])
    }
}

pub(super) fn plans(f: &Function, frame: &Frame) -> Actions {
    let mut result = Actions::new();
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
    for (latch, inst) in f.instructions.iter().enumerate() {
        if matches!(inst, Inst::Jump(_)) {
            let walk = Loop {
                f,
                frame,
                edges: &edges,
                head: edges[latch][0],
                latch,
            };
            if let Some(actions) = walk.recognize() {
                result.extend(actions);
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count_walks(body: &str) -> usize {
        let source = format!(
            "#include <stdint.h>\n\
            typedef struct {{ uint8_t tag, data[22]; }} Record;\n\
            Record rows[11]; uint8_t limit;\n\
            uint8_t scan(void) {{ uint8_t i, value = 0u; Record *p;\n\
              for (i = 0u; i < 11u; ++i) {{\n\
                p = &rows[i]; if (!p->tag) continue;\n\
                {body}\n\
                value ^= p->data[15];\n\
              }} return value; }}"
        );
        let program = crate::c99::compile(&source, &[], &["scan".into()], true).unwrap();
        let frames = layout::frames(&program).unwrap();
        let f = &program.functions[0];
        let frame = &frames[0];
        if !private::isolated(f, frame) {
            return 0;
        }
        plans(f, frame).len() / 2
    }

    #[test]
    fn one_increment_and_one_record_assignment_are_required_on_every_trip() {
        assert_eq!(count_walks("if (limit) break;"), 1);
        for body in [
            "if (limit) ++i;",
            "if (limit) i=0u;",
            "if (limit) p=&rows[0];",
            "if (limit) ((uint8_t *)&p)[1]=0u;",
            "if (limit) *(volatile uint8_t *)&i=0u;",
        ] {
            assert_eq!(count_walks(body), 0, "{body}");
        }
    }
}
