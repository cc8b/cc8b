//! Rebase an induction variable once at function entry. Each tracked word
//! represents (offset + base) modulo 65536. A constant step preserves this
//! invariant across branches and back edges. Only the final address adds
//! disappear. A target must compensate low-byte observations for the bias.
//!
//! This is an instruction selection proof. Keep all range facts about the
//! source offsets in the original IR, never apply them to the biased words.
use super::{copy, ir::*, layout::Layout, verify};
use std::collections::BTreeMap;

pub(crate) struct Plan {
    pub slot: LocalId,
    pub base: String,
    /// Instruction index -> (result, biased input).
    pub addresses: BTreeMap<usize, (ValueId, ValueId)>,
    pub low_bytes: BTreeMap<usize, (ValueId, ValueId)>,
}

struct Flow<'a> {
    f: &'a Function,
    layout: &'a dyn Layout,
    uses: Vec<Vec<usize>>,
    definitions: Vec<usize>,
    locals: Vec<Option<LocalId>>,
}

impl<'a> Flow<'a> {
    fn new(f: &'a Function, layout: &'a dyn Layout) -> Option<Self> {
        if !copy::direct_locals(f) {
            return None;
        }
        let mut flow = Self {
            f,
            layout,
            uses: vec![Vec::new(); f.values.len()],
            definitions: vec![0; f.values.len()],
            locals: vec![None; f.values.len()],
        };
        for (at, inst) in f.instructions.iter().enumerate() {
            match *inst {
                Inst::Address {
                    dst,
                    address: Address::Local(id),
                } => flow.locals[dst] = Some(id),
                Inst::Load { volatile: true, .. }
                | Inst::Store { volatile: true, .. }
                | Inst::Call { .. }
                | Inst::Fill { .. }
                | Inst::Vram { .. }
                | Inst::FarLoad { .. }
                | Inst::FarStore { .. } => return None,
                _ => {}
            }
            if let Some(dst) = verify::destination(inst) {
                flow.definitions[dst] += 1;
            }
            for input in verify::uses(inst) {
                flow.uses[input].push(at);
            }
        }
        Some(flow)
    }

    fn parameter(&self, slot: LocalId) -> Option<Plan> {
        let f = self.f;
        if f.locals[slot].size != 2 || f.locals[slot].volatile {
            return None;
        }
        let mut pending = Vec::new();
        let mut stores = Vec::new();
        for inst in &f.instructions {
            match *inst {
                Inst::Load { address, dst, .. } if self.locals[address] == Some(slot) => {
                    pending.push(dst);
                }
                Inst::Store { address, src, .. } if self.locals[address] == Some(slot) => {
                    stores.push(src);
                }
                _ => {}
            }
        }
        let mut addresses = BTreeMap::new();
        let mut low_bytes = BTreeMap::new();
        let mut base = None;
        let mut visited = vec![false; f.values.len()];
        while let Some(value) = pending.pop() {
            if self.definitions[value] != 1 || f.values[value] != ValueType::WORD {
                return None;
            }
            if std::mem::replace(&mut visited[value], true) {
                continue;
            }
            for &at in &self.uses[value] {
                match f.instructions[at] {
                    Inst::Refine { .. } => {}
                    Inst::Store { address, src, .. }
                        if src == value && self.locals[address] == Some(slot) => {}
                    Inst::Copy { dst, .. } => pending.push(dst),
                    Inst::Cast {
                        dst,
                        boolean: false,
                        ..
                    } if f.values[dst].size == 1 => {
                        low_bytes.insert(at, (dst, value));
                    }
                    Inst::Binary { dst, op, lhs, rhs } => {
                        let other = if lhs == value { rhs } else { lhs };
                        if let (Binary::Add, Some((name, 0))) = (op, self.layout.address(other)) {
                            if base.replace(name).is_some_and(|old| old != name)
                                || f.values[dst] != ValueType::WORD
                            {
                                return None;
                            }
                            addresses.insert(at, (dst, value));
                        } else {
                            match (op, self.layout.constant(other)) {
                                (Binary::Add, Some(_)) | (Binary::Mul, Some(1)) => {
                                    pending.push(dst)
                                }
                                (Binary::Sub, Some(_)) if lhs == value => pending.push(dst),
                                _ => return None,
                            }
                        }
                    }
                    _ => return None,
                }
            }
        }
        // Includes partial stores, stores from untracked predecessors and
        // assignments of a fresh offset that would reset the induction.
        if addresses.len() < 2 || stores.iter().any(|&src| !visited[src]) {
            return None;
        }
        Some(Plan {
            slot,
            base: base?.into(),
            addresses,
            low_bytes,
        })
    }
}

/// The caller must prove that all indirect loads and stores are disjoint
/// from the active frame. Direct local accesses are checked independently.
pub(crate) fn plan(
    program: &Program,
    f: &Function,
    layout: &dyn Layout,
    mut bounded: impl FnMut(usize) -> bool,
) -> Option<Plan> {
    if !matches!(f.instructions.first(), Some(Inst::Label(_)))
        || !f.params.iter().any(|&id| f.locals[id].size == 2)
        || !program.is_private(f)
    {
        return None;
    }
    let flow = Flow::new(f, layout)?;
    let plan = f.params.iter().find_map(|&id| flow.parameter(id))?;
    if !program
        .objects
        .iter()
        .any(|o| layout.global_name(program, &o.name) == plan.base)
    {
        return None;
    }
    for (at, inst) in f.instructions.iter().enumerate() {
        if let Inst::Load { address, .. } | Inst::Store { address, .. } = *inst {
            if flow.locals[address].is_none() && !bounded(at) {
                return None;
            }
        }
    }
    Some(plan)
}
