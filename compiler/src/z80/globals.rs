//! Reuse captured values of ordinary global fields before native Z80 layout.
//!
//! This pass never removes a store or a volatile access. Available-memory facts
//! name an exact bounded global field and an immutable, unescaped IR snapshot.
//! Even a unique static definition can execute repeatedly in a loop, so each
//! execution kills all facts backed by that value before creating new facts.
//! CFG joins retain only identical field/value pairs present on every reachable
//! predecessor. Calls and unbounded writes conservatively forget all facts.
use crate::c99::{ir::*, verify};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Base {
    Global(usize),
    Local(usize),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Known {
    Constant(u32),
    Address(Base, u16),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Field {
    object: usize,
    offset: u16,
    width: u16,
}
impl Field {
    fn overlaps(self, other: Self) -> bool {
        self.object == other.object
            && u32::from(self.offset) < u32::from(other.offset) + u32::from(other.width)
            && u32::from(other.offset) < u32::from(self.offset) + u32::from(self.width)
    }
}
type Facts = BTreeMap<Field, ValueId>;

fn mask(width: u16) -> u32 {
    match width {
        1 => 255,
        2 => 65535,
        _ => u32::MAX,
    }
}

struct Proof<'a> {
    program: &'a Program,
    function: &'a Function,
    captured: Vec<bool>,
    known: Vec<Option<Known>>,
}
impl<'a> Proof<'a> {
    fn new(program: &'a Program, function: &'a Function) -> Self {
        let mut definitions = vec![0usize; function.values.len()];
        for inst in &function.instructions {
            if let Some(dst) = verify::destination(inst) {
                definitions[dst] += 1;
            }
        }
        let escaped = verify::escaped_values(function);
        let captured: Vec<_> = function
            .values
            .iter()
            .enumerate()
            .map(|(id, value)| {
                definitions[id] == 1 && !escaped.contains(&id) && matches!(value.size, 1 | 2 | 4)
            })
            .collect();
        let objects: HashMap<_, _> = program
            .objects
            .iter()
            .enumerate()
            .map(|(id, object)| (object.name.as_str(), id))
            .collect();
        let mut known = vec![None; function.values.len()];
        // Recipes describe immutable bit patterns, not inferred parameter
        // contents. Unsupported or excessively long chains remain unknown.
        for _ in 0..function.values.len().min(256) {
            let mut changed = false;
            for inst in &function.instructions {
                let Some(dst) = verify::destination(inst) else {
                    continue;
                };
                if !captured[dst] || known[dst].is_some() {
                    continue;
                }
                let width = function.values[dst].size;
                let fact = match inst {
                    Inst::Const { value, .. } => Some(Known::Constant(*value & mask(width))),
                    Inst::Address {
                        address: Address::Global(name),
                        ..
                    } => objects
                        .get(name.as_str())
                        .map(|&id| Known::Address(Base::Global(id), 0)),
                    Inst::Address {
                        address: Address::Local(id),
                        ..
                    } => Some(Known::Address(Base::Local(*id), 0)),
                    Inst::Copy { src, .. } => known[*src],
                    Inst::Cast { src, boolean, .. } => match known[*src] {
                        Some(Known::Constant(mut value)) => {
                            let from = function.values[*src];
                            if *boolean {
                                value = u32::from(value != 0);
                            } else if from.signed
                                && from.size < 4
                                && value & (1 << (from.size * 8 - 1)) != 0
                            {
                                value |= !mask(from.size);
                            }
                            Some(Known::Constant(value & mask(width)))
                        }
                        Some(address @ Known::Address(..))
                            if !boolean && function.values[*src].size == width =>
                        {
                            Some(address)
                        }
                        _ => None,
                    },
                    Inst::Binary {
                        op: Binary::Add | Binary::Sub,
                        lhs,
                        rhs,
                        ..
                    } => {
                        let add = matches!(
                            inst,
                            Inst::Binary {
                                op: Binary::Add,
                                ..
                            }
                        );
                        match (known[*lhs], known[*rhs]) {
                            (Some(Known::Constant(a)), Some(Known::Constant(b))) => {
                                Some(Known::Constant(
                                    if add {
                                        a.wrapping_add(b)
                                    } else {
                                        a.wrapping_sub(b)
                                    } & mask(width),
                                ))
                            }
                            (Some(Known::Address(base, offset)), Some(Known::Constant(n)))
                                if width == 2 =>
                            {
                                Some(Known::Address(
                                    base,
                                    if add {
                                        offset.wrapping_add(n as u16)
                                    } else {
                                        offset.wrapping_sub(n as u16)
                                    },
                                ))
                            }
                            (Some(Known::Constant(n)), Some(Known::Address(base, offset)))
                                if width == 2 && add =>
                            {
                                Some(Known::Address(base, offset.wrapping_add(n as u16)))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if fact.is_some() {
                    known[dst] = fact;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        Self {
            program,
            function,
            captured,
            known,
        }
    }
    fn bounded(&self, address: ValueId, width: u16) -> Option<(Base, u16)> {
        let Some(Known::Address(base, offset)) = self.known[address] else {
            return None;
        };
        let size = match base {
            Base::Global(id) => self.program.objects[id].data.len(),
            Base::Local(id) => usize::from(self.function.locals[id].size),
        };
        (usize::from(offset) + usize::from(width) <= size).then_some((base, offset))
    }
    fn field(&self, address: ValueId, width: u16) -> Option<Field> {
        let (Base::Global(object), offset) = self.bounded(address, width)? else {
            return None;
        };
        Some(Field {
            object,
            offset,
            width,
        })
    }
    fn write(&self, facts: &mut Facts, address: ValueId, width: u16) -> Option<Field> {
        match self.bounded(address, width) {
            Some((Base::Local(_), _)) => None,
            Some((Base::Global(object), offset)) => {
                let field = Field {
                    object,
                    offset,
                    width,
                };
                facts.retain(|old, _| !old.overlaps(field));
                Some(field)
            }
            None => {
                facts.clear();
                None
            }
        }
    }
    /// Kill/gen is independent of whether the eventual load is rewritten.
    /// Always recording its own destination makes this transfer monotone: a
    /// later CFG iteration cannot change a previously established source ID.
    fn step(&self, inst: &Inst, facts: &mut Facts) -> Option<ValueId> {
        if let Some(dst) = verify::destination(inst) {
            // Unique definitions are not SSA versions across loop iterations.
            facts.retain(|_, value| *value != dst);
        }
        match inst {
            Inst::Load { volatile: true, .. }
            | Inst::Store { volatile: true, .. }
            | Inst::Call { .. } => facts.clear(),
            Inst::Load {
                dst,
                address,
                volatile: false,
            } if self.captured[*dst] => {
                if let Some(field) = self.field(*address, self.function.values[*dst].size) {
                    let source = facts.get(&field).copied();
                    facts.insert(field, *dst);
                    return source;
                }
            }
            Inst::Store {
                address,
                src,
                volatile: false,
            } => {
                if let Some(field) = self.write(facts, *address, self.function.values[*src].size) {
                    if self.captured[*src] {
                        facts.insert(field, *src);
                    }
                }
            }
            Inst::Fill { address, count, .. } => match self.known[*count] {
                Some(Known::Constant(0)) => {}
                Some(Known::Constant(n)) if n <= 65535 => {
                    self.write(facts, *address, n as u16);
                }
                _ => facts.clear(),
            },
            _ => {}
        }
        None
    }
}

#[derive(Default)]
struct Block {
    start: usize,
    end: usize,
    predecessors: Vec<usize>,
    reachable: bool,
}
fn blocks(function: &Function) -> Option<Vec<Block>> {
    let edges = verify::successors(function).ok()?;
    if edges.is_empty() {
        return Some(vec![]);
    }
    let reachable = verify::reachable_indices(&edges);
    let mut leaders = vec![false; edges.len()];
    leaders[0] = true;
    for (at, inst) in function.instructions.iter().enumerate() {
        if matches!(inst, Inst::Label(_)) {
            leaders[at] = true;
        }
        if matches!(
            inst,
            Inst::Jump(_) | Inst::Branch { .. } | Inst::Return(_) | Inst::Trap { .. }
        ) && at + 1 < edges.len()
        {
            leaders[at + 1] = true;
        }
    }
    let starts: Vec<_> = leaders
        .iter()
        .enumerate()
        .filter_map(|(at, &leader)| leader.then_some(at))
        .collect();
    let mut owner = vec![0; edges.len()];
    let mut blocks = vec![];
    for (id, &start) in starts.iter().enumerate() {
        let end = starts.get(id + 1).copied().unwrap_or(edges.len());
        owner[start..end].fill(id);
        blocks.push(Block {
            start,
            end,
            predecessors: vec![],
            reachable: reachable[start],
        });
    }
    for id in 0..blocks.len() {
        if !blocks[id].reachable {
            continue;
        }
        for &successor in &edges[blocks[id].end - 1] {
            blocks[owner[successor]].predecessors.push(id);
        }
    }
    Some(blocks)
}

fn meet(block: &Block, outputs: &[Facts]) -> Facts {
    let Some((&first, rest)) = block.predecessors.split_first() else {
        return Facts::new();
    };
    let mut facts = outputs[first].clone();
    facts.retain(|field, value| rest.iter().all(|&id| outputs[id].get(field) == Some(value)));
    facts
}

fn function(program: &Program, original: &Function) -> Function {
    let mut output = original.clone();
    let Some(blocks) = blocks(original) else {
        return output;
    };
    let proof = Proof::new(program, original);
    let mut outgoing = vec![Facts::new(); blocks.len()];
    let mut incoming = outgoing.clone();
    let mut converged = false;
    // Empty initialization is a safe under-approximation, including backedges.
    // We never guess an available value on a not-yet-visited predecessor.
    for _ in 0..blocks.len().saturating_mul(2).saturating_add(8).min(256) {
        let mut changed = false;
        for (id, block) in blocks.iter().enumerate() {
            if !block.reachable {
                continue;
            }
            let input = if id == 0 {
                Facts::new()
            } else {
                meet(block, &outgoing)
            };
            let mut facts = input.clone();
            for inst in &original.instructions[block.start..block.end] {
                proof.step(inst, &mut facts);
            }
            changed |= input != incoming[id] || facts != outgoing[id];
            incoming[id] = input;
            outgoing[id] = facts;
        }
        if !changed {
            converged = true;
            break;
        }
    }
    for (id, block) in blocks.iter().enumerate() {
        if !block.reachable {
            continue;
        }
        // If the bounded CFG solver did not finish, block-local reuse is still
        // useful and needs no assumption about predecessors or definition order.
        let mut facts = if converged {
            incoming[id].clone()
        } else {
            Facts::new()
        };
        for at in block.start..block.end {
            if let Some(src) = proof.step(&original.instructions[at], &mut facts) {
                let Inst::Load { dst, .. } = original.instructions[at] else {
                    unreachable!()
                };
                output.instructions[at] = Inst::Copy { dst, src };
            }
        }
    }
    output
}

pub(super) fn optimize(program: &Program) -> Program {
    let mut result = program.clone();
    for (index, original) in program.functions.iter().enumerate() {
        result.functions[index] = function(program, original);
    }
    result
}
