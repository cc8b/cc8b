//! Private pointers with a common, link-independent base.
//!
//! If every caller supplies a pointer within one 256-byte interval,
//! the callee can recover the original pointer from its distance to
//! the start of that interval. Preserve all address observations as
//! words. A separate backend trial prices callers and callees together.

use super::{direct_parameters, induction, metadata, Fact, ProofCache};
use crate::c99::{ir::*, stride};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Region {
    object: usize,
    start: u16,
    span: u8,
}

impl Region {
    fn checked(p: &Program, object: usize, start: u16, span: u8) -> Option<Self> {
        let data = &p.objects[object];
        let last = start.checked_add(u16::from(span))?;
        (!data.read_only && usize::from(last) < data.data.len()).then_some(Self {
            object,
            start,
            span,
        })
    }

    fn from_fact(p: &Program, fact: &Fact) -> Option<Self> {
        let objects = &fact.bounds.as_ref()?.objects;
        if objects.len() != 1 {
            return None;
        }
        let (name, &(lo, hi)) = objects.first_key_value()?;
        Self::checked(
            p,
            p.objects.iter().position(|o| o.name == *name)?,
            u16::try_from(lo).ok()?,
            u8::try_from(hi.checked_sub(lo)?).ok()?,
        )
    }

    fn field(mut self, displacement: u16) -> Option<Self> {
        self.start = self.start.checked_add(displacement)?;
        Some(self)
    }

    fn base(self, p: &Program, f: &mut Function) -> ValueId {
        let addr = fresh(f, ValueType::WORD);
        f.instructions.push(Inst::Address {
            dst: addr,
            address: Address::Global(p.objects[self.object].name.clone()),
        });
        if self.start == 0 {
            return addr;
        }
        let delta = fresh(f, ValueType::WORD);
        f.instructions.push(Inst::Const {
            dst: delta,
            value: u32::from(self.start),
        });
        let dst = fresh(f, ValueType::WORD);
        f.instructions.push(Inst::Binary {
            dst,
            op: Binary::Add,
            lhs: addr,
            rhs: delta,
        });
        dst
    }

    // The difference is independent of the final placement, including
    // when the base and the supplied pointer lie on different pages.
    fn encode(self, p: &Program, f: &mut Function, arg: ValueId) -> ValueId {
        let base = self.base(p, f);
        let delta = fresh(f, ValueType::WORD);
        f.instructions.push(Inst::Binary {
            dst: delta,
            op: Binary::Sub,
            lhs: arg,
            rhs: base,
        });
        let byte = fresh(f, ValueType::BYTE);
        f.instructions.push(Inst::Cast {
            dst: byte,
            src: delta,
            boolean: false,
        });
        byte
    }

    // Reconstruct at the original read. A loop cursor can advance
    // while an earlier snapshot is still live.
    fn decode(self, p: &Program, f: &mut Function, address: ValueId, dst: ValueId) -> ValueId {
        let byte = fresh(f, ValueType::BYTE);
        f.instructions.push(Inst::Load {
            dst: byte,
            address,
            volatile: false,
        });
        f.instructions.push(Inst::Refine {
            value: byte,
            lo: 0,
            hi: i64::from(self.span),
        });
        let base = self.base(p, f);
        let offset = fresh(f, ValueType::WORD);
        f.instructions.push(Inst::Cast {
            dst: offset,
            src: byte,
            boolean: false,
        });
        f.instructions.push(Inst::Binary {
            dst,
            op: Binary::Add,
            lhs: base,
            rhs: offset,
        });
        byte
    }
}

fn fresh(f: &mut Function, ty: ValueType) -> ValueId {
    let v = f.values.len();
    f.values.push(ty);
    v
}

/// A private pointer advanced explicitly in the source. All positions
/// refer to the input function, before any walk is rewritten.
pub(crate) struct Cursor {
    pub slot: LocalId,
    /// Byte displacement from the region base at the original seed.
    /// None means that the starting pointer is constant.
    pub offset: Option<ValueId>,
    pub region: Region,
    pub stride: u8,
    pub init: usize,
    pub head: usize,
    pub body: usize,
    pub update: usize,
}

/// The induction proof covers the body. Narrowing storage also requires
/// ruling out partial reads, reads in the loop guard, and reads after exit.
fn closed(f: &Function, locals: &[Option<LocalId>], walk: &induction::Walk) -> bool {
    let cursor = &walk.cursor;
    f.instructions
        .iter()
        .enumerate()
        .all(|(at, inst)| match *inst {
            Inst::Load { address, .. } if locals[address] == Some(cursor.local) => {
                at == cursor.read || walk.loads.binary_search(&at).is_ok()
            }
            Inst::Store { address, .. } if locals[address] == Some(cursor.local) => {
                at == cursor.init || at == cursor.update
            }
            _ => true,
        })
}

/// A plan covers every entry and call site of a changed signature. The
/// backend supplies the transitive frame-isolation proof for the original
/// nonrecursive graph. This pass introduces only direct private accesses.
pub(crate) struct Plan<'a> {
    program: &'a Program,
    parameters: BTreeMap<&'a str, Vec<(usize, Region)>>,
}

impl<'a> Plan<'a> {
    pub(crate) fn analyze(
        program: &'a Program,
        cache: &mut ProofCache,
        isolated: &[bool],
        private: &[bool],
    ) -> Self {
        let proof = cache.get(program);
        let mut parameters = BTreeMap::new();
        for (((f, args), &safe), &internal) in program
            .functions
            .iter()
            .zip(&proof.parameters)
            .zip(isolated)
            .zip(private)
        {
            if !safe || f.params.is_empty() || !internal {
                continue;
            }
            let (definitions, escaped) = metadata(f);
            let Some(immutable) = direct_parameters(f, &definitions, &escaped) else {
                continue;
            };
            let mut changed = Vec::new();
            for (i, fact) in args.iter().enumerate() {
                let Some(region) = Region::from_fact(program, fact) else {
                    continue;
                };
                let id = f.params[i];
                if f.locals[id].size == 2 && immutable[id] {
                    changed.push((i, region));
                }
            }
            if !changed.is_empty() {
                parameters.insert(f.name.as_str(), changed);
            }
        }
        // A raw access in a sibling path may still observe a caller's
        // frame. One unconfined caller vetoes the complete signature.
        for (f, &safe) in program.functions.iter().zip(isolated) {
            if !safe {
                for inst in &f.instructions {
                    if let Inst::Call { function, .. } = inst {
                        parameters.remove(function.as_str());
                    }
                }
            }
        }
        Self {
            program,
            parameters,
        }
    }

    pub(crate) fn affects(&self, f: &Function) -> bool {
        self.parameters.contains_key(f.name.as_str()) || f.instructions.iter().any(|inst| {
            matches!(inst, Inst::Call { function, .. } if self.parameters.contains_key(function.as_str()))
        })
    }

    /// Call only for an isolated activation, including all its callees.
    /// Resolve the seed to a fixed object and displacement before editing
    /// the function. The loop proof already excludes escaped local addresses.
    pub(crate) fn existing_cursors(
        &self,
        f: &Function,
        facts: &super::SelectionFacts,
        mut base: impl FnMut(ValueId) -> Option<(usize, u16)>,
    ) -> Vec<Cursor> {
        let ranges = facts.results.get(&f.name).map_or(&[][..], Vec::as_slice);
        let walks = induction::walks(f, ranges, true);
        if walks.is_empty() {
            return Vec::new();
        }
        let mut locals = vec![None; f.values.len()];
        for inst in &f.instructions {
            if let Inst::Address {
                dst,
                address: Address::Local(id),
            } = *inst
            {
                locals[dst] = Some(id);
            }
        }
        walks
            .into_iter()
            .filter_map(|walk| {
                let c = &walk.cursor;
                if f.params.contains(&c.local)
                    || c.step == 0
                    || !matches!(f.instructions[walk.body], Inst::Label(_))
                    || !closed(f, &locals, &walk)
                {
                    return None;
                }
                // Local forwarding can reuse the load of the current
                // record for its address and for the latch increment.
                if !walk.loads.iter().any(|&at| at != c.read) {
                    let Inst::Load { dst, .. } = f.instructions[c.read] else {
                        return None;
                    };
                    if !walk.loads.contains(&c.read)
                        || !f.instructions.iter().enumerate().any(|(at, i)| {
                            at != c.binary && crate::c99::verify::uses(i).contains(&dst)
                        })
                    {
                        return None;
                    }
                }
                let Inst::Store { src, .. } = f.instructions[c.init] else {
                    return None;
                };
                let (object, start, offset, initial_max) = if let Some((object, start)) = base(src)
                {
                    (object, start, None, 0)
                } else {
                    // Capture the same displacement at the seed store. We
                    // require an adjacent definition, so neither a branch
                    // nor a mutable-ID change can separate the two.
                    let add = c.init.checked_sub(1)?;
                    let Inst::Binary {
                        op: Binary::Add,
                        dst,
                        lhs,
                        rhs,
                    } = f.instructions[add]
                    else {
                        return None;
                    };
                    if dst != src || dst == lhs || dst == rhs || f.values[dst] != ValueType::WORD {
                        return None;
                    }
                    let maxima = facts.operand_maxima.get(&f.name)?.get(add)?;
                    if let Some((object, start)) = base(lhs) {
                        (object, start, Some(rhs), maxima[1]?)
                    } else {
                        let (object, start) = base(rhs)?;
                        (object, start, Some(lhs), maxima[0]?)
                    }
                };
                // Use the whole Cartesian product of starting offsets
                // and loop trips. No correlation is needed for safety.
                let span = u8::try_from(walk.last_offset.checked_add(initial_max)?).ok()?;
                Some(Cursor {
                    slot: c.local,
                    offset,
                    region: Region::checked(self.program, object, start, span)?,
                    stride: u8::try_from(c.step).ok()?,
                    init: c.init,
                    head: walk.head,
                    body: walk.body,
                    update: c.update,
                })
            })
            .collect()
    }

    /// The counted walk proves the product and the only loop entry.
    /// Shrinking its existing slot also requires that every observation
    /// of the slot falls between assignment and the back edge. An escaped,
    /// partial or post-loop read must retain the original word.
    pub(crate) fn cursor(&self, f: &Function, walk: &stride::Walk) -> Option<Region> {
        let span = walk.count.checked_sub(1)?.checked_mul(walk.stride)?;
        let start = u16::try_from(i32::from(walk.initial) + i32::from(walk.stride)).ok()?;
        if f.params.contains(&walk.slot) {
            return None;
        }
        let region = Region::checked(self.program, walk.object, start, span)?;
        let mut slot = vec![false; f.values.len()];
        for inst in &f.instructions {
            if let Inst::Address {
                dst,
                address: Address::Local(id),
            } = *inst
            {
                slot[dst] = id == walk.slot;
            }
        }
        for (at, inst) in f.instructions.iter().enumerate() {
            match *inst {
                Inst::Load {
                    address,
                    volatile,
                    dst,
                } if slot[address] => {
                    if volatile
                        || at <= walk.address.end
                        || at >= walk.latch
                        || f.values[dst] != ValueType::WORD
                    {
                        return None;
                    }
                }
                Inst::Store { address, .. } if slot[address] && at != walk.address.end => {
                    return None
                }
                _ => {}
            }
        }
        Some(region)
    }

    /// Every original pointer use still sees a word. Pass the captured
    /// byte directly through matching calls. Only immutable parameters may
    /// be read again to form a field address at the memory instruction.
    pub(crate) fn rewrite(
        &self,
        f: &mut Function,
        mut slots: BTreeMap<LocalId, Region>,
    ) -> Option<()> {
        if let Some(params) = self.parameters.get(f.name.as_str()) {
            for &(index, region) in params {
                slots.insert(f.params[index], region);
            }
        }
        for &id in slots.keys() {
            f.locals[id].size = 1;
        }
        let (definitions, _) = metadata(f);
        let mut local = vec![None; f.values.len()];
        let mut constants = vec![None; f.values.len()];
        for inst in &f.instructions {
            match *inst {
                Inst::Address {
                    dst,
                    address: Address::Local(id),
                } if slots.contains_key(&id) => {
                    local[dst] = Some(id);
                }
                Inst::Const { dst, value } if definitions[dst] == 1 => {
                    constants[dst] = u16::try_from(value).ok();
                }
                _ => {}
            }
        }
        let mut forwarded = vec![None; f.values.len()];
        let mut fields = vec![None::<(Region, ValueId)>; f.values.len()];
        for mut inst in std::mem::take(&mut f.instructions) {
            match &mut inst {
                Inst::Load { dst, address, .. } if local[*address].is_some() => {
                    let id = local[*address]?;
                    // The advance itself reads a byte, including the
                    // deliberately wrapped seed on its first iteration.
                    if f.values[*dst] == ValueType::BYTE && !f.params.contains(&id) {
                        f.instructions.push(inst);
                        continue;
                    }
                    if f.values[*dst] != ValueType::WORD {
                        return None;
                    }
                    let region = slots[&id];
                    let byte = region.decode(self.program, f, *address, *dst);
                    if definitions[*dst] == 1 {
                        forwarded[*dst] = Some((region, byte));
                        if f.params.contains(&id) {
                            fields[*dst] = Some((region, *address));
                        }
                    }
                    continue;
                }
                Inst::Binary {
                    dst,
                    lhs,
                    op: Binary::Add,
                    rhs,
                } if definitions[*dst] == 1 && f.values[*dst] == ValueType::WORD => {
                    if let (Some((region, param)), Some(delta)) = (fields[*lhs], constants[*rhs]) {
                        fields[*dst] = region.field(delta).map(|field| (field, param));
                    }
                }
                Inst::Load {
                    address,
                    volatile: false,
                    ..
                }
                | Inst::Store {
                    address,
                    volatile: false,
                    ..
                } => {
                    if let Some((field, param)) = fields[*address] {
                        // Form the constant field first so the original
                        // access can use base+field,Y without a word spill.
                        *address = fresh(f, ValueType::WORD);
                        field.decode(self.program, f, param, *address);
                    }
                }
                Inst::Call { function, args, .. } => {
                    if let Some(params) = self.parameters.get(function.as_str()) {
                        for &(i, region) in params {
                            args[i] = match forwarded[args[i]] {
                                Some((same, byte)) if region == same => byte,
                                _ => region.encode(self.program, f, args[i]),
                            };
                        }
                    }
                }
                _ => {}
            }
            f.instructions.push(inst);
        }
        Some(())
    }
}
