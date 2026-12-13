//! Bounded register plans for pure, acyclic functions returning a byte.
//!
//! Each path keeps immutable typed expression snapshots rather than materializing
//! C locals in zero page. Return expressions use the existing scalar selector;
//! casts and high-bit-sensitive operations therefore keep the same semantics.
//! Memory, guards, calls and loops reject this candidate, leaving generic CFG
//! lowering available. This is deliberately not general CFG register allocation.
use super::{selection, width, ARG_BASE, ARG_LIMIT};
use crate::cfg::{Body, CompareOp, Inst, Terminator};
use crate::ir::{Function, InstKind, Instruction, Type, ValueId};
use crate::machine::{self, Flow, Node, Opcode, Operand, StateSet};
use std::collections::BTreeMap;

const MAX_BLOCKS: usize = 32;
const MAX_VALUES: usize = 512;
const MAX_VISITS: usize = 64;
const MAX_NODES: usize = 512;
const RETURN: &str = "@pure_return";

#[derive(Clone, Copy)]
enum Value {
    Scalar(ValueId),
    Compare {
        op: CompareOp,
        lhs: ValueId,
        rhs: ValueId,
    },
}

#[derive(Clone)]
struct Path {
    values: Vec<Option<Value>>,
    locals: Vec<Option<ValueId>>,
    instructions: Vec<Instruction>,
    visited: Vec<bool>,
}

impl Path {
    fn scalar(&self, value: ValueId) -> Option<ValueId> {
        match *self.values.get(value)? {
            Some(Value::Scalar(value)) => Some(value),
            _ => None,
        }
    }

    fn instruction(&mut self, instruction: &Instruction) -> Option<()> {
        if instruction.ty == Type::BytePtr || self.instructions.len() >= MAX_VALUES {
            return None;
        }
        let mut map = vec![0; self.values.len()];
        for source in instruction.kind.operands() {
            map[source] = self.scalar(source)?;
        }
        let dest = self.instructions.len();
        self.instructions.push(Instruction {
            dest,
            ty: instruction.ty,
            kind: instruction.kind.remap(&map),
            span: instruction.span,
        });
        *self.values.get_mut(instruction.dest)? = Some(Value::Scalar(dest));
        Some(())
    }
}

#[derive(Clone)]
struct Predicate {
    left: Operand,
    right: Operand,
    when_true: Opcode,
}

enum Tree {
    Return(Function),
    Branch {
        predicate: Predicate,
        yes: Box<Tree>,
        no: Box<Tree>,
    },
}

/// The low byte of a direct immutable scalar. This does not claim the complete
/// value fits a byte: callers that compare values must use `byte_value` instead.
fn low_byte(path: &Path, value: ValueId, arguments: &[u8]) -> Option<Operand> {
    let instruction = path.instructions.get(value)?;
    match instruction.kind {
        InstKind::Param(index) => Some(Operand::ZeroPage(*arguments.get(index)?)),
        InstKind::Const(value) => Some(Operand::Immediate(value as u8)),
        InstKind::Cast(source) => low_byte(path, source, arguments),
        _ => None,
    }
}

/// Return an operand only when the entire typed value is exactly in 0..=255.
/// A narrowing cast may expose a word parameter's low byte; a widening cast
/// preserves this fact only when its source already has it. Signed negatives
/// and arbitrary word parameters consequently cannot become byte comparisons.
fn byte_value(path: &Path, value: ValueId, arguments: &[u8]) -> Option<Operand> {
    let instruction = path.instructions.get(value)?;
    match instruction.kind {
        InstKind::Param(index) if instruction.ty == Type::U8 => {
            Some(Operand::ZeroPage(*arguments.get(index)?))
        }
        InstKind::Const(bits) if bits & instruction.ty.mask() <= 255 => {
            Some(Operand::Immediate(bits as u8))
        }
        InstKind::Cast(source) if instruction.ty == Type::U8 => low_byte(path, source, arguments),
        InstKind::Cast(source) => byte_value(path, source, arguments),
        _ => None,
    }
}

fn predicate(path: &Path, condition: ValueId, arguments: &[u8]) -> Option<Predicate> {
    let (op, left, right) = match (*path.values.get(condition)?)? {
        Value::Compare { op, lhs, rhs } => (
            op,
            byte_value(path, lhs, arguments)?,
            byte_value(path, rhs, arguments)?,
        ),
        Value::Scalar(value) => (
            CompareOp::Ne,
            byte_value(path, value, arguments)?,
            Operand::Immediate(0),
        ),
    };
    let (left, right, when_true) = match op {
        CompareOp::Eq => (left, right, Opcode::Beq),
        CompareOp::Ne => (left, right, Opcode::Bne),
        CompareOp::Lt => (left, right, Opcode::Bcc),
        CompareOp::Ge => (left, right, Opcode::Bcs),
        CompareOp::Gt => (right, left, Opcode::Bcc),
        CompareOp::Le => (right, left, Opcode::Bcs),
    };
    Some(Predicate {
        left,
        right,
        when_true,
    })
}

/// Trim unused path expressions while retaining every intermediate conversion.
/// Parameter indices still refer to the original signature and argument layout.
fn return_function(function: &Function, path: &Path, value: ValueId) -> Option<Function> {
    let mut live = vec![false; path.instructions.len()];
    *live.get_mut(value)? = true;
    for index in (0..path.instructions.len()).rev() {
        if live[index] {
            for source in path.instructions[index].kind.operands() {
                if source >= index {
                    return None;
                }
                live[source] = true;
            }
        }
    }
    let mut map = vec![0; live.len()];
    let mut instructions = Vec::new();
    for (index, instruction) in path.instructions.iter().enumerate() {
        if live[index] {
            let dest = instructions.len();
            map[index] = dest;
            instructions.push(Instruction {
                dest,
                ty: instruction.ty,
                kind: instruction.kind.remap(&map),
                span: instruction.span,
            });
        }
    }
    Some(Function {
        name: function.name.clone(),
        params: function.params.clone(),
        return_type: function.return_type,
        instructions,
        return_value: map[value],
        span: function.span,
        cfg: None,
    })
}

fn tree(
    function: &Function,
    body: &Body,
    block: usize,
    mut path: Path,
    arguments: &[u8],
    visits: &mut usize,
) -> Option<Tree> {
    if *visits >= MAX_VISITS || *path.visited.get(block)? {
        return None;
    }
    *visits += 1;
    path.visited[block] = true;
    let block = body.blocks.get(block)?;
    for instruction in &block.instructions {
        match instruction {
            Inst::Value(instruction) => path.instruction(instruction)?,
            Inst::Load { dest, local, .. } => {
                let value = (*path.locals.get(*local)?)?;
                *path.values.get_mut(*dest)? = Some(Value::Scalar(value));
            }
            Inst::Store { local, value, .. } => {
                *path.locals.get_mut(*local)? = Some(path.scalar(*value)?);
            }
            Inst::Compare {
                dest, op, lhs, rhs, ..
            } => {
                *path.values.get_mut(*dest)? = Some(Value::Compare {
                    op: *op,
                    lhs: path.scalar(*lhs)?,
                    rhs: path.scalar(*rhs)?,
                });
            }
            _ => return None,
        }
    }
    match block.terminator {
        Terminator::Return(value) => Some(Tree::Return(return_function(
            function,
            &path,
            path.scalar(value)?,
        )?)),
        Terminator::Jump(target) => tree(function, body, target, path, arguments, visits),
        Terminator::Branch {
            condition,
            then_block,
            else_block,
        } => Some(Tree::Branch {
            predicate: predicate(&path, condition, arguments)?,
            yes: Box::new(tree(
                function,
                body,
                then_block,
                path.clone(),
                arguments,
                visits,
            )?),
            no: Box::new(tree(function, body, else_block, path, arguments, visits)?),
        }),
        Terminator::Unreachable => None,
    }
}

fn instruction(opcode: Opcode, operand: Operand) -> Node {
    Node::Instruction(machine::Instruction { opcode, operand })
}

fn opposite(opcode: Opcode) -> Opcode {
    match opcode {
        Opcode::Bcc => Opcode::Bcs,
        Opcode::Bcs => Opcode::Bcc,
        Opcode::Beq => Opcode::Bne,
        Opcode::Bne => Opcode::Beq,
        _ => unreachable!("only byte comparison predicates"),
    }
}

/// Removing an identical LDA preserves A but not the CMP's N/Z. Require every
/// changed flag to be overwritten before use, or unused through the return.
fn nz_unobserved(nodes: &[Node]) -> bool {
    let mut pending = StateSet::N | StateSet::Z;
    for node in nodes {
        let Node::Instruction(instruction) = node else {
            continue;
        };
        let effects = instruction.effects();
        if effects.reads.intersects(pending) {
            return false;
        }
        if effects.writes.contains(machine::State::N) {
            pending = pending.without(StateSet::N);
        }
        if effects.writes.contains(machine::State::Z) {
            pending = pending.without(StateSet::Z);
        }
        if pending == StateSet::EMPTY {
            return true;
        }
        if effects.flow != Flow::Next {
            return false;
        }
    }
    true
}

fn reuse_accumulator(plan: &mut selection::Plan, accumulator: Option<&Operand>) {
    if let (Some(operand), Some(Node::Instruction(first))) = (accumulator, plan.nodes.first()) {
        if first.opcode == Opcode::Lda
            && first.operand == *operand
            && nz_unobserved(&plan.nodes[1..])
        {
            plan.nodes.remove(0);
        }
    }
}

struct Emitter {
    nodes: Vec<Node>,
    scratch: u16,
    serial: usize,
    reverse: bool,
}

impl Emitter {
    fn emit(&mut self, tree: &Tree, accumulator: Option<&Operand>) -> Option<()> {
        if self.nodes.len() > MAX_NODES {
            return None;
        }
        match tree {
            Tree::Return(function) => {
                let mut plans = selection::alternatives(function);
                for plan in &mut plans {
                    reuse_accumulator(plan, accumulator);
                }
                let mut plan = plans.into_iter().min_by_key(|plan| {
                    let cost = machine::cost(&plan.nodes).expect("valid scalar plan");
                    (cost.bytes, cost.cycles.unwrap_or(u32::MAX), plan.scratch)
                })?;
                let prefix = self.serial;
                self.serial += 1;
                let labels: BTreeMap<_, _> = plan
                    .nodes
                    .iter()
                    .filter_map(|node| {
                        if let Node::Label(label) = node {
                            Some(label.clone())
                        } else {
                            None
                        }
                    })
                    .enumerate()
                    .map(|(i, label)| (label, format!("@pure_{prefix}_scalar_{i}")))
                    .collect();
                for node in &mut plan.nodes {
                    match node {
                        Node::Label(label) => *label = labels.get(label)?.clone(),
                        Node::Instruction(machine::Instruction {
                            operand: Operand::Label(label),
                            ..
                        }) => {
                            *label = labels.get(label)?.clone();
                        }
                        _ => {}
                    }
                }
                self.scratch = self.scratch.max(plan.scratch);
                self.nodes.extend(plan.nodes);
                self.nodes
                    .push(instruction(Opcode::Jmp, Operand::Label(RETURN.into())));
            }
            Tree::Branch { predicate, yes, no } => {
                let label = format!("@pure_branch_{}", self.serial);
                self.serial += 1;
                if accumulator != Some(&predicate.left) {
                    self.nodes
                        .push(instruction(Opcode::Lda, predicate.left.clone()));
                }
                self.nodes
                    .push(instruction(Opcode::Cmp, predicate.right.clone()));
                let (first, second, branch) = if self.reverse {
                    (no, yes, predicate.when_true)
                } else {
                    (yes, no, opposite(predicate.when_true))
                };
                self.nodes
                    .push(instruction(branch, Operand::Label(label.clone())));
                self.emit(first, Some(&predicate.left))?;
                self.nodes.push(Node::Label(label));
                // Both edges leave A equal to the compared immutable operand.
                // Emitting the other subtree does not describe this edge's state.
                self.emit(second, Some(&predicate.left))?;
            }
        }
        (self.nodes.len() <= MAX_NODES).then_some(())
    }
}

/// Share the fallthrough return, then use one-byte RTS for other return paths.
/// Only the dedicated return target is rewritten; scalar internal jumps stay.
fn returns(nodes: &mut Vec<Node>) {
    loop {
        let mut removed = false;
        for index in (0..nodes.len()).rev() {
            if !matches!(&nodes[index], Node::Instruction(machine::Instruction {
                opcode: Opcode::Jmp, operand: Operand::Label(label),
            }) if label == RETURN)
            {
                continue;
            }
            let reaches_return = nodes[index + 1..]
                .iter()
                .take_while(|node| matches!(node, Node::Label(_) | Node::Blank | Node::Comment(_)))
                .any(|node| matches!(node, Node::Label(label) if label == RETURN));
            if reaches_return {
                nodes.remove(index);
                removed = true;
            }
        }
        if !removed {
            break;
        }
    }
    for node in nodes {
        if matches!(node, Node::Instruction(machine::Instruction {
            opcode: Opcode::Jmp, operand: Operand::Label(label),
        }) if label == RETURN)
        {
            *node = instruction(Opcode::Rts, Operand::Implied);
        }
    }
}

/// Reject an oversized relative edge instead of relying on assembler failure.
/// Optimizing afterward can only remove instructions, so accepted distances
/// remain valid. The final return is appended by the common candidate wrapper.
fn relative_edges_fit(nodes: &[Node]) -> Option<()> {
    let mut labels = BTreeMap::new();
    let mut addresses = Vec::new();
    let mut address = 0i64;
    for node in nodes {
        addresses.push(address);
        match node {
            Node::Instruction(instruction) => address += i64::from(instruction.cost().ok()?.bytes),
            Node::Label(label) => {
                if labels.insert(label.as_str(), address).is_some() {
                    return None;
                }
            }
            Node::Blank | Node::Comment(_) => {}
            Node::Directive(_) => return None,
        }
    }
    for (index, node) in nodes.iter().enumerate() {
        if let Node::Instruction(instruction) = node {
            if instruction.effects().flow == Flow::Branch {
                let Operand::Label(label) = &instruction.operand else {
                    return None;
                };
                let displacement = *labels.get(label.as_str())? - (addresses[index] + 2);
                if !(-128..=127).contains(&displacement) {
                    return None;
                }
            }
        }
    }
    Some(())
}

pub(super) fn alternatives(function: &Function, body: &Body) -> Vec<selection::Plan> {
    if function.return_type != Type::U8
        || body.blocks.len() > MAX_BLOCKS
        || body.value_types.len() > MAX_VALUES
        || body.locals.len() > MAX_VALUES
        || function.params.iter().any(|p| p.ty == Type::BytePtr)
        || body.value_types.contains(&Type::BytePtr)
    {
        return Vec::new();
    }
    let mut arguments = Vec::new();
    let mut next = usize::from(ARG_BASE);
    for param in &function.params {
        if next + width(param.ty) > ARG_LIMIT {
            return Vec::new();
        }
        arguments.push(next as u8);
        next += width(param.ty);
    }
    let path = Path {
        values: vec![None; body.value_types.len()],
        locals: vec![None; body.locals.len()],
        instructions: Vec::new(),
        visited: vec![false; body.blocks.len()],
    };
    let Some(tree) = tree(function, body, body.entry, path, &arguments, &mut 0) else {
        return Vec::new();
    };
    let mut plans: Vec<selection::Plan> = Vec::new();
    for reverse in [false, true] {
        let mut emitter = Emitter {
            nodes: Vec::new(),
            scratch: 0,
            serial: 0,
            reverse,
        };
        if emitter.emit(&tree, None).is_none() {
            continue;
        }
        emitter.nodes.push(Node::Label(RETURN.into()));
        returns(&mut emitter.nodes);
        if relative_edges_fit(&emitter.nodes).is_none() {
            continue;
        }
        // Compare final code, including carry facts supplied by the branches.
        // The ordinary finish pass runs again after adding the function wrapper.
        machine::optimize(&mut emitter.nodes);
        if plans.iter().any(|prior| prior.nodes == emitter.nodes) {
            continue;
        }
        plans.push(selection::Plan {
            nodes: emitter.nodes,
            scratch: emitter.scratch,
            name: "pure-byte-cfg",
        });
    }
    plans
}

#[cfg(test)]
mod tests;
