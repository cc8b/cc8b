//! Remove carry setup only after proving the incoming flag on every path.
//!
//! The analysis deliberately knows no memory values, register values or decimal
//! mode. Arithmetic and shifts normally forget carry; a carry branch supplies
//! an exact fact on each edge. This is also safe for standalone selector
//! fragments whose entry flags do not follow the compiled-function ABI.
//! Explicit symbolic code writes disable this pass. Like the surrounding
//! optimizer, it does not support opaque numeric/indirect self-modifying code.
use super::{Directive, Flow, Node, Opcode, Operand, OptimizationStats, State};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_NODES: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Carry {
    Clear,
    Set,
    Unknown,
}

impl Carry {
    fn join(self, other: Self) -> Self {
        if self == other {
            self
        } else {
            Self::Unknown
        }
    }

    fn refine(self, required: Self) -> Option<Self> {
        (self == Self::Unknown || self == required).then_some(required)
    }
}

/// Each directive is a conservative region boundary. Procedure scopes and data
/// are therefore never joined accidentally. Regions with ambiguous labels or
/// unresolved jumps are left alone, as are inputs beyond the analysis budget.
pub(super) fn optimize(nodes: &mut Vec<Node>) -> OptimizationStats {
    if nodes.len() > MAX_NODES {
        return OptimizationStats::default();
    }
    let mut independent_entries: BTreeSet<_> = nodes
        .iter()
        .filter_map(|node| match node {
            Node::Directive(Directive::Export(name)) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    if independent_entries.iter().any(|name| !is_plain_label(name)) {
        // ca65 exports can contain aliases/expressions. Resolving those would
        // require assembler scope and address evaluation, not just CFG facts.
        return OptimizationStats::default();
    }
    let label_targets = classify_labels(nodes);
    // Directives split analysis, but they need not end an assembler label's
    // scope. A jump/call from another region is an independent entry there.
    // None means the target is referenced by more than one region.
    let mut references: BTreeMap<&str, Option<usize>> = BTreeMap::new();
    let mut region = 0;
    for node in nodes.iter() {
        match node {
            Node::Directive(_) => region += 1,
            Node::Instruction(inst)
                if matches!(inst.effects().flow, Flow::Branch | Flow::Jump | Flow::Call) =>
            {
                let Operand::Label(label) = &inst.operand else {
                    // A numeric destination can alias any instruction, even an
                    // unlabeled one in a different region. Leave all code alone.
                    return OptimizationStats::default();
                };
                if !is_plain_label(label) {
                    // The serializer accepts assembler expressions too. Their
                    // aliases/offsets are outside this graph's proof model.
                    return OptimizationStats::default();
                }
                references
                    .entry(label.as_str())
                    .and_modify(|source| {
                        if *source != Some(region) {
                            *source = None;
                        }
                    })
                    .or_insert(Some(region));
            }
            Node::Instruction(inst) => {
                let (label, offset, indexed) = match &inst.operand {
                    Operand::LowByte(label, offset)
                    | Operand::HighByte(label, offset)
                    | Operand::AbsoluteLabel(label, offset) => (label, *offset, false),
                    Operand::AbsoluteLabelY(label, offset) => (label, *offset, true),
                    _ => continue,
                };
                let writes_code = matches!(
                    inst.opcode,
                    Opcode::Sta
                        | Opcode::Stx
                        | Opcode::Sty
                        | Opcode::Asl
                        | Opcode::Lsr
                        | Opcode::Rol
                        | Opcode::Ror
                        | Opcode::Inc
                        | Opcode::Dec
                );
                let unsafe_offset = match label_targets.get(label.as_str()) {
                    Some(LabelTarget::Code) => offset != 0 || indexed || writes_code,
                    Some(LabelTarget::Data(size)) => usize::from(offset) >= *size,
                    None => false,
                };
                if !is_plain_label(label) || unsafe_offset {
                    // Escaping code addresses can enter unlabeled instructions
                    // after a constant or index offset. No CFG root models that.
                    return OptimizationStats::default();
                }
                // A materialized code address may escape through an external
                // dispatcher. Treat its entry like an export, even if its only
                // direct predecessor has a known carry. Data labels do no harm.
                independent_entries.insert(label.as_str());
            }
            _ => {}
        }
    }
    let mut remove = vec![false; nodes.len()];
    let mut start = 0;
    region = 0;
    for end in 0..=nodes.len() {
        if end == nodes.len() || matches!(nodes[end], Node::Directive(_)) {
            if let Some(proved) = analyze(
                &nodes[start..end],
                &independent_entries,
                &references,
                region,
            ) {
                remove[start..end].copy_from_slice(&proved);
            }
            start = end + 1;
            region += 1;
        }
    }
    let removed_instructions = remove.iter().filter(|removed| **removed).count();
    let mut index = 0;
    nodes.retain(|_| {
        let keep = !remove[index];
        index += 1;
        keep
    });
    OptimizationStats {
        removed_instructions,
        // CLC and SEC are both one-byte instructions; no other nodes change.
        removed_bytes: removed_instructions as u32,
    }
}

#[derive(Clone, Copy)]
enum LabelTarget {
    Code,
    Data(usize),
}

/// A label immediately before initialized bytes denotes bounded data. Other
/// directive boundaries, end labels and procedure names remain potential code.
/// Constant offsets beyond those bytes could enter subsequent code, so their
/// destination cannot be modeled as a label root. Unknown external symbols are
/// allowed: normal function fragments do not contain their array definitions.
fn classify_labels(nodes: &[Node]) -> BTreeMap<&str, LabelTarget> {
    let mut targets = BTreeMap::new();
    let mut data_extent = None;
    for node in nodes.iter().rev() {
        match node {
            Node::Label(label) => {
                let target = data_extent.map_or(LabelTarget::Code, LabelTarget::Data);
                targets
                    .entry(label.as_str())
                    .and_modify(|prior| {
                        *prior = match (*prior, target) {
                            (LabelTarget::Data(a), LabelTarget::Data(b)) => {
                                LabelTarget::Data(a.min(b))
                            }
                            _ => LabelTarget::Code,
                        };
                    })
                    .or_insert(target);
            }
            Node::Directive(Directive::Bytes(bytes)) if bytes.is_empty() => {}
            Node::Directive(Directive::Bytes(bytes)) => {
                data_extent = Some(bytes.len().saturating_add(data_extent.unwrap_or(0)));
            }
            Node::Directive(Directive::Proc(name)) => {
                targets.insert(name.as_str(), LabelTarget::Code);
                data_extent = None;
            }
            Node::Instruction(_) | Node::Directive(_) => data_extent = None,
            Node::Comment(_) | Node::Blank => {}
        }
    }
    targets
}

fn is_plain_label(label: &str) -> bool {
    let name = label.strip_prefix('@').unwrap_or(label);
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// `None` incoming facts mean unreachable, not unknown. Join only executable
/// predecessors, and finish the fixed point before marking any instruction.
/// This prevents a backedge from proving its own first-iteration carry setup.
fn analyze(
    nodes: &[Node],
    independent_entries: &BTreeSet<&str>,
    references: &BTreeMap<&str, Option<usize>>,
    region: usize,
) -> Option<Vec<bool>> {
    if nodes.is_empty() {
        return Some(Vec::new());
    }
    let mut labels = BTreeMap::new();
    let mut roots = BTreeSet::from([0]);
    for (index, node) in nodes.iter().enumerate() {
        if let Node::Label(label) = node {
            if labels.insert(label.as_str(), index).is_some() {
                // This also conservatively rejects reuse of a cheap-local name
                // after a nonlocal label in the same directive-free region.
                return None;
            }
            let enters_from_another_region = references
                .get(label.as_str())
                .is_some_and(|source| *source != Some(region));
            if !label.starts_with('@')
                || independent_entries.contains(label.as_str())
                || enters_from_another_region
            {
                roots.insert(index);
            }
        }
    }
    let mut targets = vec![None; nodes.len()];
    for (index, node) in nodes.iter().enumerate() {
        let Node::Instruction(inst) = node else {
            continue;
        };
        inst.cost().ok()?;
        match inst.effects().flow {
            Flow::Branch | Flow::Jump => {
                let Operand::Label(label) = &inst.operand else {
                    return None;
                };
                targets[index] = Some(*labels.get(label.as_str())?);
            }
            Flow::Call => {
                if let Operand::Label(label) = &inst.operand {
                    if let Some(&target) = labels.get(label.as_str()) {
                        // A local subroutine can have callers with flags unlike
                        // its fallthrough predecessor. Its entry is independent.
                        roots.insert(target);
                    }
                }
            }
            Flow::Next | Flow::Return => {}
        }
    }

    let mut incoming = vec![None; nodes.len()];
    let mut pending = VecDeque::new();
    let mut queued = vec![false; nodes.len()];
    for root in roots {
        incoming[root] = Some(Carry::Unknown);
        pending.push_back(root);
        queued[root] = true;
    }
    // Each node rises at most twice: unreachable -> known -> unknown. Keep an
    // explicit larger cap so a future lattice/transfer change cannot hang the
    // compiler or publish an unfinished proof.
    let mut remaining = nodes.len() * 4;
    while let Some(index) = pending.pop_front() {
        if remaining == 0 {
            return None;
        }
        remaining -= 1;
        queued[index] = false;
        let input = incoming[index]?;
        let mut propagate = |target: usize, fact: Option<Carry>| {
            let Some(fact) = fact else {
                return;
            };
            if target >= nodes.len() {
                return;
            }
            let merged = incoming[target].map_or(fact, |prior| prior.join(fact));
            if incoming[target] != Some(merged) {
                incoming[target] = Some(merged);
                if !queued[target] {
                    pending.push_back(target);
                    queued[target] = true;
                }
            }
        };
        match &nodes[index] {
            Node::Instruction(inst) => {
                let effects = inst.effects();
                match effects.flow {
                    Flow::Branch => {
                        let required = match inst.opcode {
                            Opcode::Bcc => Some(Carry::Clear),
                            Opcode::Bcs => Some(Carry::Set),
                            _ => None,
                        };
                        if let Some(required) = required {
                            let opposite = if required == Carry::Clear {
                                Carry::Set
                            } else {
                                Carry::Clear
                            };
                            propagate(targets[index]?, input.refine(required));
                            propagate(index + 1, input.refine(opposite));
                        } else {
                            propagate(targets[index]?, Some(input));
                            propagate(index + 1, Some(input));
                        }
                    }
                    Flow::Jump => propagate(targets[index]?, Some(input)),
                    Flow::Return => {}
                    Flow::Call => propagate(index + 1, Some(Carry::Unknown)),
                    Flow::Next => {
                        let output = match (&inst.opcode, &inst.operand) {
                            (Opcode::Clc, Operand::Implied) => Carry::Clear,
                            (Opcode::Sec, Operand::Implied) => Carry::Set,
                            // Unsigned byte comparison with zero never borrows.
                            // CMP/CPX/CPY ignore decimal mode, unlike ADC/SBC.
                            (Opcode::Cmp | Opcode::Cpx | Opcode::Cpy, Operand::Immediate(0)) => {
                                Carry::Set
                            }
                            _ if effects.writes.contains(State::C) => Carry::Unknown,
                            _ => input,
                        };
                        propagate(index + 1, Some(output));
                    }
                }
            }
            Node::Label(_) | Node::Comment(_) | Node::Blank => {
                propagate(index + 1, Some(input));
            }
            Node::Directive(_) => return None,
        }
    }
    Some(
        nodes
            .iter()
            .zip(incoming)
            .map(|(node, fact)| {
                matches!(
                    (node, fact),
                    (
                        Node::Instruction(super::Instruction {
                            opcode: Opcode::Clc,
                            operand: Operand::Implied,
                        }),
                        Some(Carry::Clear)
                    ) | (
                        Node::Instruction(super::Instruction {
                            opcode: Opcode::Sec,
                            operand: Operand::Implied,
                        }),
                        Some(Carry::Set)
                    )
                )
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests;
