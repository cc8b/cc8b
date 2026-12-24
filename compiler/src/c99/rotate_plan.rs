//! Select complete rotate/store operations and their outgoing-bit predicate.
//!
//! The carry form is deliberately a whole-operation proof: a private scalar
//! local has exactly one read, solely for its old top bit; every write captures
//! the same unique snapshot subsequently rotated left once and published. Every
//! predecessor of the bit-test must pass through one of those publications with
//! only labels, unconditional jumps and rematerialized constants in between.
//! No C/IR flags are introduced. Carry is merely a selected implementation of
//! that proved predicate, and remains live through the native machine pass.
//!
//! Observable loads/stores remain ordered and at their original addresses.
//! Direct addresses must lie inside actual global objects, so removing compiler
//! snapshots cannot change a wrapping access to neighboring frame storage.

use crate::c99::{ir::*, verify};
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Clone, Copy)]
pub(crate) enum Input {
    Value(usize),
    Address(usize),
}
#[derive(Clone, Copy)]
pub(crate) struct Rotation {
    pub(crate) input: Input,
    pub(crate) address: usize,
    pub(crate) width: u16,
    pub(crate) left: u8,
}
#[derive(Clone, Copy)]
pub(crate) struct CarryBranch {
    pub(crate) yes: Label,
    pub(crate) no: Label,
    pub(crate) when_set: bool,
}
#[derive(Default)]
pub(crate) struct Plan {
    pub(crate) rotations: BTreeMap<usize, Rotation>,
    pub(crate) branches: BTreeMap<usize, CarryBranch>,
    pub(crate) outputs: BTreeMap<usize, usize>,
    pub(crate) skip: BTreeSet<usize>,
}
pub(crate) use super::layout::Layout;

struct Proof<'a> {
    program: &'a Program,
    function: &'a Function,
    frame: &'a dyn Layout,
    definitions: Vec<Vec<usize>>,
    uses: Vec<Vec<usize>>,
    escaped: HashSet<usize>,
}
impl Proof<'_> {
    fn private_value(&self, value: usize, uses: usize) -> bool {
        !self.escaped.contains(&value)
            && self.definitions[value].len() == 1
            && self.uses[value].len() == uses
    }
    fn rematerialized(&self, at: usize) -> bool {
        verify::destination(&self.function.instructions[at]).is_some_and(|dst| {
            self.frame.constant(dst).is_some() || self.frame.address(dst).is_some()
        })
    }
    fn next(&self, at: usize) -> Option<usize> {
        (at + 1..self.function.instructions.len()).find(|&i| !self.rematerialized(i))
    }
    fn direct_object(&self, pointer: usize, width: u16, write: bool) -> bool {
        let Some((name, offset)) = self.frame.address(pointer) else {
            return false;
        };
        offset >= 0
            && self.program.objects.iter().any(|object| {
                self.frame.global_name(self.program, &object.name) == name
                    && (!write || !object.read_only)
                    && (offset as usize)
                        .checked_add(usize::from(width))
                        .is_some_and(|end| end <= object.data.len())
            })
    }
    fn local(&self, pointer: usize, local: usize) -> bool {
        self.frame.address(pointer).is_some_and(|(name, offset)| {
            offset == 0 && name == self.frame.local_name(self.function, local)
        })
    }
    fn publication(&self, at: usize) -> Option<(usize, Rotation)> {
        let Inst::Rotate { dst, src, left } = self.function.instructions[at] else {
            return None;
        };
        if !self.private_value(dst, 1) {
            return None;
        }
        let store = self.next(at)?;
        let Inst::Store {
            address,
            src: result,
            volatile: false,
        } = self.function.instructions[store]
        else {
            return None;
        };
        let width = self.function.values[dst].size;
        if result != dst || !self.direct_object(address, width, true) {
            return None;
        }
        Some((
            store,
            Rotation {
                input: Input::Value(src),
                address,
                width,
                left,
            },
        ))
    }
    fn gate(&self, read: usize) -> Option<(CarryBranch, BTreeSet<usize>)> {
        let Inst::Load {
            dst,
            volatile: false,
            ..
        } = self.function.instructions[read]
        else {
            return None;
        };
        if !self.private_value(dst, 1) || self.function.values[dst].signed {
            return None;
        }
        let shift = self.next(read)?;
        let (branch, mut skip) = self.bit_test(dst, shift)?;
        skip.insert(read);
        Some((branch, skip))
    }
    fn top_bit(&self, value: usize, at: usize) -> Option<usize> {
        let Inst::Binary {
            dst,
            op: Binary::Shr,
            lhs,
            rhs,
        } = self.function.instructions[at]
        else {
            return None;
        };
        (lhs == value
            && !self.function.values[value].signed
            && self.frame.constant(rhs)
                == Some(u32::from(self.function.values[value].size) * 8 - 1))
        .then_some(dst)
    }
    fn bit_test(&self, value: usize, shift: usize) -> Option<(CarryBranch, BTreeSet<usize>)> {
        let shifted = self.top_bit(value, shift)?;
        if !self.private_value(shifted, 1) {
            return None;
        }
        let mut skip = BTreeSet::from([shift]);
        let mut value = shifted;
        let mut at = self.next(shift)?;
        loop {
            let next = match self.function.instructions[at] {
                Inst::Copy { dst, src }
                | Inst::Cast {
                    dst,
                    src,
                    boolean: false,
                } if src == value && self.private_value(dst, 1) => Some(dst),
                _ => None,
            };
            let Some(next) = next else { break };
            skip.insert(at);
            value = next;
            at = self.next(at)?;
        }
        // A direct truth test on the isolated bit is equivalent to != 0.
        if let Inst::Branch { condition, yes, no } = self.function.instructions[at] {
            if condition != value {
                return None;
            }
            skip.insert(at);
            return Some((
                CarryBranch {
                    yes,
                    no,
                    when_set: true,
                },
                skip,
            ));
        }
        let Inst::Binary {
            dst: condition,
            op,
            lhs,
            rhs,
        } = self.function.instructions[at]
        else {
            return None;
        };
        if !matches!(op, Binary::Eq | Binary::Ne)
            || !self.private_value(condition, 1)
            || !((lhs == value && self.frame.constant(rhs) == Some(0))
                || (rhs == value && self.frame.constant(lhs) == Some(0)))
        {
            return None;
        }
        skip.insert(at);
        let branch = self.next(at)?;
        let Inst::Branch {
            condition: tested,
            yes,
            no,
        } = self.function.instructions[branch]
        else {
            return None;
        };
        if tested != condition {
            return None;
        }
        skip.insert(branch);
        Some((
            CarryBranch {
                yes,
                no,
                when_set: op == Binary::Ne,
            },
            skip,
        ))
    }
}

/// Prove that *every* incoming route carries the selected outgoing bit. A
/// cycle, entry bypass, conditional branch or emitted computation rejects the
/// fusion; arbitrary labels are not assumed to preserve a useful incoming flag.
fn carry_reaches(
    at: usize,
    publications: &BTreeSet<usize>,
    predecessors: &[Vec<usize>],
    proof: &Proof<'_>,
    proved: &mut BTreeSet<usize>,
) -> bool {
    // Use an explicit DFS stack so long chains of jumps or constants do not
    // depend on the host thread's stack depth. A gray node means a cycle.
    let mut visiting = BTreeSet::new();
    let mut work = vec![(at, false)];
    while let Some((node, done)) = work.pop() {
        if done {
            visiting.remove(&node);
            proved.insert(node);
        } else if !publications.contains(&node) && !proved.contains(&node) {
            if node == 0 || !visiting.insert(node) || predecessors[node].is_empty() {
                return false;
            }
            if !matches!(
                proof.function.instructions[node],
                Inst::Label(_) | Inst::Jump(_)
            ) && !proof.rematerialized(node)
            {
                return false;
            }
            work.push((node, true));
            work.extend(predecessors[node].iter().map(|&p| (p, false)));
        }
    }
    true
}

pub(crate) fn plan(
    program: &Program,
    function: &Function,
    frame: &dyn Layout,
    carry_only: bool,
) -> Plan {
    if !function
        .instructions
        .iter()
        .any(|inst| matches!(inst, Inst::Rotate { .. }))
    {
        return Plan::default();
    }
    let mut definitions = vec![vec![]; function.values.len()];
    let mut uses = definitions.clone();
    for (at, instruction) in function.instructions.iter().enumerate() {
        if let Some(dst) = verify::destination(instruction) {
            definitions[dst].push(at);
        }
        for src in verify::uses(instruction) {
            uses[src].push(at);
        }
    }
    let proof = Proof {
        program,
        function,
        frame,
        definitions,
        uses,
        escaped: verify::escaped_values(function),
    };
    let mut result = Plan::default();
    let Ok(edges) = verify::successors(function) else {
        return result;
    };
    let mut predecessors = vec![vec![]; edges.len()];
    for (at, next) in edges.iter().enumerate() {
        for &next in next {
            predecessors[next].push(at);
        }
    }
    for local in frame.private_locals(function) {
        let width = function.locals[local].size;
        if !matches!(width, 1 | 2 | 4) {
            continue;
        }
        let mut reads = vec![];
        let mut writes = vec![];
        let mut valid = true;
        for (at, inst) in function.instructions.iter().enumerate() {
            for value in verify::uses(inst) {
                if !proof.local(value, local) {
                    continue;
                }
                match inst {
                    Inst::Load {
                        dst,
                        address,
                        volatile: false,
                    } if *address == value && function.values[*dst].size == width => reads.push(at),
                    Inst::Store {
                        src,
                        address,
                        volatile: false,
                    } if *address == value && function.values[*src].size == width => {
                        writes.push(at)
                    }
                    _ => valid = false,
                }
            }
        }
        if !valid || reads.len() != 1 || writes.is_empty() {
            continue;
        }
        let read = reads[0];
        let Some((branch, mut skip)) = proof.gate(read) else {
            continue;
        };
        let mut starts = BTreeMap::new();
        let mut publications = BTreeSet::new();
        for write in writes {
            let Inst::Store { src, .. } = function.instructions[write] else {
                unreachable!()
            };
            if !proof.private_value(src, 2) {
                valid = false;
                break;
            }
            let load = proof.definitions[src][0];
            let Inst::Load {
                dst,
                address,
                volatile: false,
            } = function.instructions[load]
            else {
                valid = false;
                break;
            };
            if dst != src
                || !proof.direct_object(address, width, false)
                || proof.next(load) != Some(write)
            {
                valid = false;
                break;
            }
            let Some(rotate) = proof.next(write) else {
                valid = false;
                break;
            };
            if !matches!(function.instructions[rotate], Inst::Rotate { src: value, left: 1, .. } if value == src)
            {
                valid = false;
                break;
            }
            let Some((store, mut rotation)) = proof.publication(rotate) else {
                valid = false;
                break;
            };
            rotation.input = Input::Address(address);
            starts.insert(load, rotation);
            skip.extend([load, write, rotate, store]);
            publications.insert(store);
        }
        let mut proved = BTreeSet::new();
        if !valid
            || predecessors[read].is_empty()
            || !predecessors[read]
                .iter()
                .all(|&p| carry_reaches(p, &publications, &predecessors, &proof, &mut proved))
        {
            continue;
        }
        if skip.iter().any(|i| result.skip.contains(i)) {
            continue;
        }
        result.rotations.extend(starts);
        result.branches.insert(read, branch);
        result.skip.extend(skip);
    }
    // The frontend may already have forwarded the private local, leaving the
    // original source snapshot itself as the second operand of the top-bit
    // extraction. The same proof works without a join: only rematerialized
    // instructions can separate load, rotate, publication and old-bit use.
    for (at, inst) in function.instructions.iter().enumerate() {
        if result.skip.contains(&at) {
            continue;
        }
        let Inst::Rotate { src, left: 1, .. } = inst else {
            continue;
        };
        if !proof.private_value(*src, 2) {
            continue;
        }
        let load = proof.definitions[*src][0];
        let Inst::Load {
            address,
            volatile: false,
            ..
        } = function.instructions[load]
        else {
            continue;
        };
        let Some((store, mut rotation)) = proof.publication(at) else {
            continue;
        };
        if proof.next(load) != Some(at) || !proof.direct_object(address, rotation.width, false) {
            continue;
        }
        let Some(shift) = proof.next(store) else {
            continue;
        };
        let Some(output) = proof.top_bit(*src, shift) else {
            continue;
        };
        let mut skip = BTreeSet::from([load, at, store, shift]);
        let branch = proof.bit_test(*src, shift).map(|(branch, chain)| {
            skip.extend(chain);
            branch
        });
        if skip.iter().any(|i| result.skip.contains(i)) {
            continue;
        }
        rotation.input = Input::Address(address);
        result.rotations.insert(load, rotation);
        if let Some(branch) = branch {
            result.branches.insert(shift, branch);
        } else {
            result.outputs.insert(shift, output);
        }
        result.skip.extend(skip);
    }
    if carry_only {
        return result;
    }
    // General rotate-to-store fusion does not require a predicate or one-bit
    // count. Keep any still-live source snapshot; bypass only the one-use result.
    for (at, inst) in function.instructions.iter().enumerate() {
        if result.skip.contains(&at) {
            continue;
        }
        let Some((store, mut rotation)) = proof.publication(at) else {
            continue;
        };
        let Inst::Rotate { src, .. } = inst else {
            unreachable!()
        };
        let mut start = at;
        if proof.private_value(*src, 1) {
            let load = proof.definitions[*src][0];
            if let Inst::Load {
                address,
                volatile: false,
                ..
            } = function.instructions[load]
            {
                if proof.next(load) == Some(at)
                    && proof.direct_object(address, rotation.width, false)
                {
                    start = load;
                    rotation.input = Input::Address(address);
                }
            }
        }
        if result.skip.contains(&start) || result.skip.contains(&store) {
            continue;
        }
        result.rotations.insert(start, rotation);
        result.skip.extend([start, at, store]);
    }
    result
}
