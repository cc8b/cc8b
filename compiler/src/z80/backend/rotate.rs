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
use super::{layout, private, Emitter, Frame, Known};
use crate::c99::{ir::*, verify};
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Clone, Copy)]
enum Input {
    Value(usize),
    Address(usize),
}
#[derive(Clone, Copy)]
struct Rotation {
    input: Input,
    address: usize,
    width: u16,
    left: u8,
}
#[derive(Clone, Copy)]
struct CarryBranch {
    yes: Label,
    no: Label,
    when_set: bool,
}
#[derive(Default)]
pub(super) struct Plan {
    rotations: BTreeMap<usize, Rotation>,
    branches: BTreeMap<usize, CarryBranch>,
    outputs: BTreeMap<usize, usize>,
    skip: BTreeSet<usize>,
}
struct Proof<'a> {
    program: &'a Program,
    function: &'a Function,
    frame: &'a Frame,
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
        verify::destination(&self.function.instructions[at])
            .is_some_and(|dst| self.frame.known[dst].is_some())
    }
    fn next(&self, at: usize) -> Option<usize> {
        (at + 1..self.function.instructions.len()).find(|&i| !self.rematerialized(i))
    }
    fn direct_object(&self, pointer: usize, width: u16, write: bool) -> bool {
        let Some(Known::Address(name, offset)) = &self.frame.known[pointer] else {
            return false;
        };
        *offset >= 0
            && self.program.objects.iter().any(|object| {
                layout::global(self.program, &object.name) == *name
                    && (!write || !object.read_only)
                    && usize::from(*offset as u16) + usize::from(width) <= object.data.len()
            })
    }
    fn local(&self, pointer: usize, local: usize) -> bool {
        self.frame.known[pointer] == Some(Known::Address(layout::local(self.function, local), 0))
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
            && self.frame.known[rhs]
                == Some(Known::Constant(
                    u32::from(self.function.values[value].size) * 8 - 1,
                )))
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
            || !((lhs == value && self.frame.known[rhs] == Some(Known::Constant(0)))
                || (rhs == value && self.frame.known[lhs] == Some(Known::Constant(0))))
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
    visiting: &mut BTreeSet<usize>,
    proved: &mut BTreeSet<usize>,
) -> bool {
    if publications.contains(&at) || proved.contains(&at) {
        return true;
    }
    if at == 0 || !visiting.insert(at) || predecessors[at].is_empty() {
        return false;
    }
    let neutral = matches!(
        proof.function.instructions[at],
        Inst::Label(_) | Inst::Jump(_)
    ) || proof.rematerialized(at);
    let good = neutral
        && predecessors[at]
            .iter()
            .all(|&p| carry_reaches(p, publications, predecessors, proof, visiting, proved));
    visiting.remove(&at);
    if good {
        proved.insert(at);
    }
    good
}

pub(super) fn plan(program: &Program, function: &Function, frame: &Frame) -> Plan {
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
    for local in private::locals(function, frame, false) {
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
        if !valid
            || predecessors[read].is_empty()
            || !predecessors[read].iter().all(|&p| {
                carry_reaches(
                    p,
                    &publications,
                    &predecessors,
                    &proof,
                    &mut BTreeSet::new(),
                    &mut BTreeSet::new(),
                )
            })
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

impl Emitter<'_> {
    pub(super) fn fused_rotation(&mut self, at: usize, plan: &Plan) -> bool {
        if let Some(rotation) = plan.rotations.get(&at) {
            let width = rotation.width;
            match rotation.input {
                Input::Address(address) => {
                    let source = self.direct(address).expect("proved direct rotation source");
                    self.line(
                        "ld",
                        format!("{},({source})", if width == 1 { "a" } else { "hl" }),
                    );
                    if width == 4 {
                        self.line("ld", format!("de,({source}+2)"));
                    }
                }
                Input::Value(value) => {
                    if width == 1 {
                        self.load_a(value, 0);
                    } else {
                        self.load_pair(value, "hl");
                        if width == 4 {
                            self.load_pair_at(value, "de", 2);
                        }
                    }
                }
            }
            self.rotate_registers(width, rotation.left);
            let destination = self
                .direct(rotation.address)
                .expect("proved direct rotation destination");
            self.line(
                "ld",
                format!("({destination}),{}", if width == 1 { "a" } else { "hl" }),
            );
            if width == 4 {
                self.line("ld", format!("({destination}+2),de"));
            }
            return true;
        }
        if let Some(branch) = plan.branches.get(&at) {
            self.line(
                "jp",
                format!(
                    "{},{}",
                    if branch.when_set { "c" } else { "nc" },
                    self.block(branch.yes)
                ),
            );
            self.line("jp", self.block(branch.no));
            return true;
        }
        if let Some(&output) = plan.outputs.get(&at) {
            self.line("ld", "a,0");
            self.line("adc", "a,0");
            self.boolean(output);
            return true;
        }
        plan.skip.contains(&at)
    }

    /// Input/output A, HL or DE:HL. Left-one leaves the original top bit in C;
    /// none of the direct stores used above changes flags. Other counts make
    /// no carry promise and are used only by the general publication form.
    fn rotate_registers(&mut self, width: u16, left: u8) {
        let bits = width * 8;
        let forward = u16::from(left) <= bits / 2;
        let count = if forward {
            u16::from(left)
        } else {
            bits - u16::from(left)
        };
        if width == 1 {
            for _ in 0..count {
                self.line(if forward { "rlca" } else { "rrca" }, "");
            }
            return;
        }
        if width == 2 {
            if count == 8 {
                for args in ["a,h", "h,l", "l,a"] {
                    self.line("ld", args);
                }
                return;
            }
            let loop_label = self.fresh();
            if count > 2 {
                self.line("ld", format!("b,{count}"));
                self.label(&loop_label);
            }
            for _ in 0..if count > 2 { 1 } else { count } {
                self.line("ld", if forward { "a,h" } else { "a,l" });
                self.line(if forward { "rlca" } else { "rrca" }, "");
                if forward {
                    self.line("adc", "hl,hl");
                } else {
                    self.line("rr", "h");
                    self.line("rr", "l");
                }
            }
            if count > 2 {
                self.line("djnz", loop_label);
            }
            return;
        }
        match count / 8 {
            1 => {
                for args in if forward {
                    ["a,d", "d,e", "e,h", "h,l", "l,a"]
                } else {
                    ["a,l", "l,h", "h,e", "e,d", "d,a"]
                } {
                    self.line("ld", args);
                }
            }
            2 => self.line("ex", "de,hl"),
            _ => {}
        }
        let remainder = count % 8;
        let loop_label = self.fresh();
        if remainder > 1 {
            self.line("ld", format!("b,{remainder}"));
            self.label(&loop_label);
        }
        if remainder != 0 {
            self.line("ld", if forward { "a,d" } else { "a,l" });
            self.line(if forward { "rlca" } else { "rrca" }, "");
            if forward {
                self.line("adc", "hl,hl");
                self.line("rl", "e");
                self.line("rl", "d");
            } else {
                for reg in ["d", "e", "h", "l"] {
                    self.line("rr", reg);
                }
            }
        }
        if remainder > 1 {
            self.line("djnz", loop_label);
        }
    }
}
