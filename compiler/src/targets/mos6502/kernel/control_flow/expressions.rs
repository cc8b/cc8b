//! Reuse scalar instruction plans at one CFG instruction's original position.
//!
//! Operands are already-materialized SSA snapshots. No expression is moved,
//! duplicated, or folded across a branch, guard, local store, or device access.
//! This keeps the CFG allocator's original liveness valid while allowing the
//! scalar selector's register arithmetic and coefficient chains inside loops.
use super::*;
use crate::ir::Param;
use crate::machine::{Flow, MemoryEffect, MemoryLocation, StateSet};
use std::collections::BTreeMap;

/// Plans leave the result in A, or A/X for a word. The caller appends its own
/// destination stores and includes them when comparing against generic code.
/// `scratch` remains a count; all scratch operands have already been relocated.
pub(super) fn alternatives(
    instruction: &Instruction,
    types: &[Type],
    locations: &[Option<Location>],
    scratch_base: u8,
    available_scratch: usize,
    prefix: &str,
) -> Vec<selection::Plan> {
    let Some((function, arguments)) = expression(instruction, types, locations) else {
        return Vec::new();
    };
    selection::alternatives(&function)
        .into_iter()
        .filter_map(|plan| relocate(plan, &arguments, scratch_base, available_scratch, prefix))
        .collect()
}

/// Give the existing scalar selector a dense expression with explicit operand
/// types. Constants remain typed constants, rather than artificial arguments,
/// so coefficient selection and constant shifts retain their normal behavior.
fn expression(
    instruction: &Instruction,
    types: &[Type],
    locations: &[Option<Location>],
) -> Option<(Function, BTreeMap<u8, Operand>)> {
    if instruction.ty == Type::BytePtr
        || types.get(instruction.dest) != Some(&instruction.ty)
        || !matches!(
            instruction.kind,
            InstKind::Cast(_) | InstKind::Unary { .. } | InstKind::Binary { .. }
        )
    {
        return None;
    }
    let mut values = BTreeMap::new();
    let mut arguments = BTreeMap::new();
    let mut params = Vec::new();
    let mut instructions = Vec::new();
    let mut next_argument = usize::from(ARG_BASE);
    for value in instruction.kind.operands() {
        if values.contains_key(&value) {
            continue;
        }
        let ty = *types.get(value)?;
        if ty == Type::BytePtr {
            return None;
        }
        let kind = match (*locations.get(value)?)? {
            Location::Immediate(bits) => InstKind::Const(bits & ty.mask()),
            Location::Address(address) => {
                if next_argument + width(ty) > ARG_LIMIT {
                    return None;
                }
                let start = usize::from(address);
                let end = start + width(ty);
                let argument_slot = start >= usize::from(ARG_BASE) && end <= ARG_LIMIT;
                let private_slot =
                    start >= usize::from(TEMP_BASE) && end <= usize::from(TEMP_BASE) + TEMP_BYTES;
                if !argument_slot && !private_slot {
                    return None;
                }
                for byte in 0..width(ty) {
                    let actual = address.checked_add(byte as u8)?;
                    // CFG operands belong to its argument/private storage ABI.
                    // Array/device reads must already have produced snapshots.
                    arguments.insert((next_argument + byte) as u8, Operand::ZeroPage(actual));
                }
                next_argument += width(ty);
                let index = params.len();
                params.push(Param {
                    name: format!("operand_{index}"),
                    ty,
                    span: instruction.span,
                });
                InstKind::Param(index)
            }
        };
        let dest = instructions.len();
        values.insert(value, dest);
        instructions.push(Instruction {
            dest,
            ty,
            kind,
            span: instruction.span,
        });
    }
    let kind = match instruction.kind {
        InstKind::Cast(value) => InstKind::Cast(values[&value]),
        InstKind::Unary { op, value } => InstKind::Unary {
            op,
            value: values[&value],
        },
        InstKind::Binary { op, lhs, rhs } => InstKind::Binary {
            op,
            lhs: values[&lhs],
            rhs: values[&rhs],
        },
        _ => return None,
    };
    let return_value = instructions.len();
    instructions.push(Instruction {
        dest: return_value,
        ty: instruction.ty,
        kind,
        span: instruction.span,
    });
    Some((
        Function {
            name: "cfg_expression".into(),
            params,
            return_type: instruction.ty,
            instructions,
            return_value,
            span: instruction.span,
            cfg: None,
        },
        arguments,
    ))
}

/// Translate only the scalar plan's private vocabulary. Rejecting unfamiliar
/// addresses/effects makes future selector extensions opt in to CFG embedding
/// instead of accidentally touching live CFG storage or emitting a call/return.
fn relocate(
    mut plan: selection::Plan,
    arguments: &BTreeMap<u8, Operand>,
    scratch_base: u8,
    available_scratch: usize,
    prefix: &str,
) -> Option<selection::Plan> {
    let scratch = usize::from(plan.scratch);
    let scratch_end = usize::from(scratch_base).checked_add(scratch)?;
    if scratch > available_scratch
        || scratch_base < TEMP_BASE
        || scratch_end > usize::from(TEMP_BASE) + TEMP_BYTES
        || arguments.values().any(|operand| {
            matches!(operand, Operand::ZeroPage(address)
                if (usize::from(scratch_base)..scratch_end).contains(&usize::from(*address)))
        })
    {
        return None;
    }
    let mut labels = BTreeMap::new();
    for node in &plan.nodes {
        if let Node::Label(label) = node {
            let replacement = format!("{prefix}_{}", labels.len());
            if labels.insert(label.clone(), replacement).is_some() {
                return None;
            }
        }
    }
    for node in &mut plan.nodes {
        match node {
            Node::Label(label) => *label = labels.get(label)?.clone(),
            Node::Instruction(inst) => {
                let effects = inst.effects();
                if effects
                    .writes
                    .intersects(StateSet::SP | StateSet::D | StateSet::I)
                    || matches!(effects.flow, Flow::Call | Flow::Return)
                {
                    return None;
                }
                inst.operand = match &inst.operand {
                    Operand::ZeroPage(address) => {
                        if let Some(actual) = arguments.get(address) {
                            // Even scratch-backed inputs are immutable to this
                            // fragment; other live values may share their slot.
                            if effects.memory
                                != MemoryEffect::Read(MemoryLocation::ZeroPage(*address))
                            {
                                return None;
                            }
                            actual.clone()
                        } else {
                            let offset =
                                usize::from(*address).checked_sub(usize::from(TEMP_BASE))?;
                            if offset >= scratch {
                                return None;
                            }
                            Operand::ZeroPage(scratch_base + offset as u8)
                        }
                    }
                    Operand::Label(label) if matches!(effects.flow, Flow::Branch | Flow::Jump) => {
                        Operand::Label(labels.get(label)?.clone())
                    }
                    Operand::Implied | Operand::Accumulator | Operand::Immediate(_)
                        if effects.flow == Flow::Next =>
                    {
                        inst.operand.clone()
                    }
                    _ => return None,
                };
                // This also rejects unsupported immediate addressing when an
                // operand is replaced by a constant byte.
                inst.cost().ok()?;
            }
            Node::Comment(_) | Node::Blank => {}
            Node::Directive(_) => return None,
        }
    }
    Some(plan)
}

#[cfg(test)]
mod tests;
