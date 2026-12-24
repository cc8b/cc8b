//! Consume the outgoing bit in carry, either for a conditional mask on
//! one unsigned object or for a branch after a shift across two bytes.
use super::{ir::*, layout::Layout, rotate_plan, verify};
use std::collections::BTreeMap;

pub(crate) struct Shift {
    pub end: usize,
    pub address: ValueId,
    pub width: u16,
    pub left: bool,
    pub action: Action,
}

pub(crate) enum Action {
    Masks(Vec<Change>),
    Carry {
        input: ValueId,
        yes: Label,
        no: Label,
    },
}

pub(crate) struct Change {
    pub when_set: bool,
    operation: Binary,
    mask: u32,
}

struct Context<'a> {
    frame: &'a dyn Layout,
    f: &'a Function,
    counts: Vec<(usize, usize)>,
    incoming: Vec<usize>,
    // Exactly sized non-volatile locals or allocated mutable objects.
    objects: BTreeMap<String, usize>,
}

impl Context<'_> {
    fn single(&self, v: ValueId) -> bool {
        self.counts[v] == (1, 1)
    }

    // Only skip materializations that the normal emitter omits. The
    // constant/address proof guarantees a unique, immutable definition.
    fn pure(&self, i: usize) -> bool {
        match self.f.instructions[i] {
            // Both emitters discard these facts. Guards still execute.
            Inst::Refine { .. } => true,
            Inst::Const { dst, .. } => self.frame.constant(dst).is_some(),
            Inst::Address {
                dst,
                address: Address::Local(_) | Address::Global(_),
            } => self.frame.address(dst).is_some(),
            _ => false,
        }
    }

    fn previous(&self, at: usize) -> Option<usize> {
        (0..at).rev().find(|&i| !self.pure(i))
    }

    fn take(&self, at: &mut usize) -> Option<&Inst> {
        let i = (*at..self.f.instructions.len()).find(|&i| !self.pure(i))?;
        *at = i + 1;
        self.f.instructions.get(i)
    }

    fn effect(
        &self,
        op: Binary,
        lhs: ValueId,
        rhs: ValueId,
        value: ValueId,
    ) -> Option<(Binary, u32)> {
        if !matches!(op, Binary::And | Binary::Or | Binary::Xor) {
            return None;
        }
        let literal = if lhs == value {
            rhs
        } else if rhs == value {
            lhs
        } else {
            return None;
        };
        Some((op, self.frame.constant(literal)?))
    }

    fn arm(
        &self,
        at: &mut usize,
        label: Label,
        slot: (&str, i32),
        ty: ValueType,
        op: Binary,
    ) -> Option<Option<(Binary, u32)>> {
        if *self.incoming.get(*at)? != 1 || self.f.instructions[*at] != Inst::Label(label) {
            return None;
        }
        *at += 1;
        let Inst::Load {
            dst: old,
            address,
            volatile: false,
        } = *self.take(at)?
        else {
            return None;
        };
        if self.frame.address(address)? != slot || self.f.values[old] != ty || !self.single(old) {
            return None;
        }
        let Inst::Binary {
            dst: shift,
            op: mode,
            lhs,
            rhs,
        } = *self.take(at)?
        else {
            return None;
        };
        if mode != op
            || lhs != old
            || self.frame.constant(rhs) != Some(1)
            || self.f.values[shift] != ty
            || !self.single(shift)
        {
            return None;
        }
        let mut next = self.take(at)?;
        let mut result = shift;
        let mut effect = None;
        if let Inst::Binary { dst, op, lhs, rhs } = *next {
            if !self.single(dst) || self.f.values[dst] != ty {
                return None;
            }
            effect = Some(self.effect(op, lhs, rhs, shift)?);
            result = dst;
            next = self.take(at)?;
        }
        let Inst::Store {
            address,
            src,
            volatile: false,
        } = *next
        else {
            return None;
        };
        (src == result && self.frame.address(address)? == slot).then_some(effect)
    }

    fn diamond(&self, at: usize) -> Option<(usize, Shift)> {
        let code = &self.f.instructions;
        let Inst::Branch { condition, yes, no } = code[at] else {
            return None;
        };
        if !self.single(condition) {
            return None;
        }
        let mut test = self.previous(at)?;
        let mut tested = condition;
        let mut when_set = true;
        if let Inst::Binary {
            dst,
            op: op @ (Binary::Eq | Binary::Ne),
            lhs,
            rhs,
        } = code[test]
        {
            if dst != condition || self.frame.constant(rhs) != Some(0) || !self.single(lhs) {
                return None;
            }
            when_set = op == Binary::Ne;
            test = self.previous(test)?;
            tested = lhs;
        }
        let Inst::Binary {
            dst,
            op: Binary::And,
            lhs,
            rhs,
        } = code[test]
        else {
            return None;
        };
        if dst != tested {
            return None;
        }
        let value = if self.frame.constant(rhs).is_some() {
            lhs
        } else {
            rhs
        };
        let ty = self.f.values[value];
        if ty.signed || !matches!(ty.size, 1 | 2 | 4) || self.f.values[dst] != ty {
            return None;
        }
        let (_, bit) = self.effect(Binary::And, lhs, rhs, value)?;
        let left = bit == 1 << (8 * ty.size - 1);
        if !left && bit != 1 {
            return None;
        }
        let prior = self.previous(test)?;
        let (address, start) = match code[prior] {
            Inst::Load {
                address,
                dst,
                volatile: false,
            } if dst == value && self.single(value) => (address, prior),
            // Keep the preceding store. The identical value is now in
            // the object, with no intervening reads, writes or branches.
            Inst::Store {
                address,
                src,
                volatile: false,
            } if src == value => (address, test),
            _ => return None,
        };
        let slot = self.frame.address(address)?;
        if slot.1 != 0 || *self.objects.get(slot.0)? != usize::from(ty.size) {
            return None;
        }
        let op = if left { Binary::Shl } else { Binary::Shr };
        let mut end = at + 1;
        let first = self.arm(&mut end, yes, slot, ty, op)?;
        let Inst::Jump(join) = *code.get(end)? else {
            return None;
        };
        end += 1;
        let second = self.arm(&mut end, no, slot, ty, op)?;
        if code.get(end) == Some(&Inst::Jump(join)) {
            end += 1;
        }
        if code.get(end) != Some(&Inst::Label(join)) {
            return None;
        }
        let (operation, mask) = match (first, second) {
            (Some(effect), None) => effect,
            (None, Some(effect)) => {
                when_set = !when_set;
                effect
            }
            _ => return None,
        };
        let changes = vec![Change {
            when_set,
            operation,
            mask,
        }];
        Some((
            start,
            Shift {
                end,
                address,
                width: ty.size,
                left,
                action: Action::Masks(changes),
            },
        ))
    }

    // Two ordinary bytes form one shift when one receives the bit
    // shifted out of the other and the final outgoing bit is tested.
    // Follow the value graph, independent of the order of the two stores
    // and the operands of OR. Both snapshots and all intermediate values
    // must be private and consumed entirely by this operation.
    fn pair(&self, at: usize) -> Option<(usize, Shift)> {
        use Binary::{And, Or, Shl, Shr};
        let code = &self.f.instructions;
        let Inst::Branch { condition, yes, no } = code[at] else {
            return None;
        };
        if !matches!(
            code.get(at.checked_sub(1)?),
            Some(Inst::Store {
                volatile: false,
                ..
            })
        ) {
            return None;
        }
        // Two loads, four bit extractions/shifts, one merge and two stores.
        // Nothing else except direct addresses and literals may intervene.
        let mut ops = [0; 9];
        let mut start = at;
        for i in ops.iter_mut().rev() {
            start = self.previous(start)?;
            *i = start;
        }
        let def = |v: ValueId, uses| {
            if self.counts[v] != (1, uses) || self.f.values[v] != ValueType::BYTE {
                return None;
            }
            ops.iter()
                .map(|&i| &code[i])
                .find(|i| verify::destination(i) == Some(v))
        };
        let load = |v| {
            let Inst::Load {
                address,
                volatile: false,
                ..
            } = *def(v, 2)?
            else {
                return None;
            };
            let (name, offset) = self.frame.address(address)?;
            // Parameters also have distinct storage for this straight-line
            // operation. No pointer accesses, calls or volatile effects.
            let byte = self.objects.get(name) == Some(&1)
                || self.f.params.iter().any(|&id| {
                    let local = &self.f.locals[id];
                    !local.volatile && local.size == 1 && self.frame.local_name(self.f, id) == name
                });
            (offset == 0 && byte).then_some((address, name))
        };
        let binary = |v| {
            let Inst::Binary { op, lhs, rhs, .. } = *def(v, 1)? else {
                return None;
            };
            Some((op, lhs, rhs))
        };
        let shift = |v| {
            let (op, src, count) = binary(v)?;
            Some((op, src, self.frame.constant(count)?))
        };
        let stored = |name: &str| {
            ops.iter().find_map(|&i| match code[i] {
                Inst::Store {
                    address,
                    src,
                    volatile: false,
                } if self.frame.address(address) == Some((name, 0)) => Some(src),
                _ => None,
            })
        };
        let (out, left, step, incoming) = match shift(condition)? {
            (Shr, out, 7) | (And, out, 128) => (out, true, Shl, Shr),
            (And, out, 1) => (out, false, Shr, Shl),
            _ => return None,
        };
        let (address, to) = load(out)?;
        let (Or, a, b) = binary(stored(to)?)? else {
            return None;
        };
        let (one, seven) = match (shift(a)?, shift(b)?) {
            (a @ (_, _, 1), b @ (_, _, 7)) | (b @ (_, _, 7), a @ (_, _, 1)) => (a, b),
            _ => return None,
        };
        let other = seven.1;
        let (input, from) = load(other)?;
        if from == to
            || one != (step, out, 1)
            || seven.0 != incoming
            || shift(stored(from)?)? != (step, other, 1)
        {
            return None;
        }
        Some((
            start,
            Shift {
                end: at + 1,
                address,
                width: 1,
                left,
                action: Action::Carry { input, yes, no },
            },
        ))
    }
}

pub(crate) fn plans(
    program: &Program,
    f: &Function,
    frame: &dyn Layout,
    rotations: &rotate_plan::Plan,
) -> BTreeMap<usize, Shift> {
    let mut result: BTreeMap<usize, Shift> = BTreeMap::new();
    if !f.instructions.iter().any(|i| {
        matches!(
            i,
            Inst::Binary {
                op: Binary::And | Binary::Or,
                ..
            }
        )
    }) || !f.instructions.iter().any(|i| {
        matches!(
            i,
            Inst::Binary {
                op: Binary::Shl | Binary::Shr,
                ..
            }
        )
    }) {
        return result;
    }
    let Ok(edges) = verify::successors(f) else {
        return result;
    };
    let mut incoming = vec![0; edges.len()];
    for id in edges.into_iter().flatten() {
        incoming[id] += 1;
    }
    let mut objects: BTreeMap<_, _> = frame
        .private_locals(f)
        .into_iter()
        .map(|id| (frame.local_name(f, id), usize::from(f.locals[id].size)))
        .collect();
    for obj in &program.objects {
        if !obj.read_only && matches!(obj.data.len(), 1 | 2 | 4) {
            objects.insert(frame.global_name(program, &obj.name), obj.data.len());
        }
    }
    let context = Context {
        f,
        frame,
        counts: verify::emitted_value_counts(f),
        incoming,
        objects,
    };
    for (at, inst) in f.instructions.iter().enumerate() {
        if !matches!(inst, Inst::Branch { .. }) {
            continue;
        }
        if let Some((start, mut step)) = context.pair(at).or_else(|| context.diamond(at)) {
            if !(start..step.end).any(|i| {
                rotations.skip.contains(&i)
                    || rotations.rotations.contains_key(&i)
                    || rotations.outputs.contains_key(&i)
                    || rotations.branches.contains_key(&i)
            }) {
                // Two predecessors account for the complete diamond.
                // An extra predecessor would need the byte in memory
                // at this join and would enter with arbitrary registers.
                if let Some((_, last)) = result.last_key_value() {
                    if last.left == step.left
                        && last.width == step.width
                        && frame.address(last.address) == frame.address(step.address)
                        && context.incoming[last.end] == 2
                        && context.previous(start) == Some(last.end)
                    {
                        let mut prev = result.last_entry().unwrap();
                        if let (Action::Masks(before), Action::Masks(after)) =
                            (&mut prev.get_mut().action, &mut step.action)
                        {
                            before.append(after);
                            prev.get_mut().end = step.end;
                            continue;
                        }
                    }
                }
                result.insert(start, step);
            }
        }
    }
    result
}

impl Change {
    pub fn byte(&self, i: u16) -> Option<(Binary, u8)> {
        let identity = match self.operation {
            Binary::And => 255,
            Binary::Or | Binary::Xor => 0,
            _ => unreachable!(),
        };
        let byte = (self.mask >> (8 * i)) as u8;
        (byte != identity).then_some((self.operation, byte))
    }
}
