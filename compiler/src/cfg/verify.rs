//! Independent checks for the typed control-flow contract. This verifier does
//! not use optimizer facts or backend storage decisions as evidence of validity.
use super::{Body, Inst, Terminator};
use crate::ir::{BinOp, Function, InstKind, Program, Type};
use crate::{Diagnostic, Span};
use std::collections::BTreeSet;

fn fail(message: impl Into<String>, span: Span) -> Diagnostic {
    Diagnostic::new(format!("invalid typed CFG: {}", message.into()), span)
}

/// Function-local verification cannot resolve object names. Check the shared
/// namespace and every array reference before optimization or target lowering.
pub fn verify_program(program: &Program) -> Result<(), Diagnostic> {
    let mut names = BTreeSet::new();
    for function in &program.functions {
        if !names.insert(&function.name) {
            return Err(fail("duplicate function or object name", function.span));
        }
        verify(function)?;
    }
    for array in &program.arrays {
        if !names.insert(&array.name) {
            return Err(fail("duplicate function or object name", array.span));
        }
        if array.element_type == Type::BytePtr
            || array.values.is_empty()
            || array.values.len() > 65535 / (array.element_type.bits() as usize / 8)
            || array
                .values
                .iter()
                .any(|v| v & !array.element_type.mask() != 0)
        {
            return Err(fail(
                "invalid array element type, extent, or initializer",
                array.span,
            ));
        }
    }
    for function in &program.functions {
        for inst in Body::from_function(function)
            .blocks
            .iter()
            .flat_map(|b| &b.instructions)
        {
            let (name, ty, write) = match inst {
                Inst::ArrayLoad {
                    array,
                    element_type,
                    ..
                } => (array, element_type, false),
                Inst::ArrayStore {
                    array,
                    element_type,
                    ..
                } => (array, element_type, true),
                _ => continue,
            };
            let object = program
                .arrays
                .iter()
                .find(|a| a.name == *name)
                .ok_or_else(|| fail(format!("unknown array '{name}'"), inst.span()))?;
            if *ty != object.element_type {
                return Err(fail(
                    "array access element type disagrees with its declaration",
                    inst.span(),
                ));
            }
            if write && object.read_only {
                return Err(fail("store to a const array", inst.span()));
            }
        }
    }
    Ok(())
}

/// Check both explicit CFG functions and the equivalent one-block view of
/// scalar functions. Unreachable code must still have valid indices/types;
/// dominance is required only where execution can reach the use.
pub fn verify(function: &Function) -> Result<(), Diagnostic> {
    let body = Body::from_function(function);
    let values = body.value_types.len();
    let blocks = body.blocks.len();
    if blocks == 0 || body.entry >= blocks {
        return Err(fail("entry block is out of range", function.span));
    }
    let mut definitions: Vec<Option<(usize, usize)>> = vec![None; values];
    let mut uses = Vec::new();
    let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); blocks];
    for (block_id, block) in body.blocks.iter().enumerate() {
        for successor in block.terminator.successors() {
            if successor >= blocks {
                return Err(fail(
                    format!("block {block_id} targets nonexistent block {successor}"),
                    function.span,
                ));
            }
            predecessors[successor].push(block_id);
        }
        for (position, instruction) in block.instructions.iter().enumerate() {
            let span = instruction.span();
            if let Some(dest) = instruction.dest() {
                if dest >= values {
                    return Err(fail(
                        format!("value definition {dest} is outside the type table"),
                        span,
                    ));
                }
                if definitions[dest].replace((block_id, position)).is_some() {
                    return Err(fail(
                        format!("value {dest} has more than one definition"),
                        span,
                    ));
                }
            }
            for operand in instruction.operands() {
                if operand >= values {
                    return Err(fail(
                        format!("operand value {operand} is outside the type table"),
                        span,
                    ));
                }
                uses.push((operand, block_id, position, span));
            }
            match instruction {
                Inst::Contract { condition, .. } | Inst::Assert { condition, .. } => {
                    if body.value_types[*condition] == Type::BytePtr {
                        return Err(fail("contract predicate must be an integer", span));
                    }
                }
                Inst::Refine {
                    dest,
                    value,
                    constraint,
                    ..
                } => {
                    if body.value_types[*dest] != body.value_types[*value]
                        || !constraint.valid_for(body.value_types[*dest])
                    {
                        return Err(fail(
                            "refinement needs matching integer types and valid constraints",
                            span,
                        ));
                    }
                }
                Inst::Value(inst) => {
                    if inst.ty != body.value_types[inst.dest] {
                        return Err(fail(
                            format!("value {} disagrees with its recorded type", inst.dest),
                            span,
                        ));
                    }
                    match inst.kind {
                        InstKind::Cast(source)
                            if (inst.ty == Type::BytePtr
                                || body.value_types[source] == Type::BytePtr)
                                && (!matches!(inst.ty, Type::BytePtr | Type::U16)
                                    || !matches!(
                                        body.value_types[source],
                                        Type::BytePtr | Type::U16
                                    )) =>
                        {
                            return Err(fail("pointer representation conversion requires uint16_t and a byte pointer", span));
                        }
                        InstKind::Param(index) => {
                            let parameter = function.params.get(index).ok_or_else(|| {
                                fail(format!("parameter index {index} is out of range"), span)
                            })?;
                            if parameter.ty != inst.ty {
                                return Err(fail(
                                    format!("parameter {index} disagrees with its ABI type"),
                                    span,
                                ));
                            }
                        }
                        InstKind::Unary { value, .. } => {
                            if inst.ty == Type::BytePtr {
                                return Err(fail("integer unary operation on a pointer", span));
                            }
                            if body.value_types[value] != inst.ty {
                                return Err(fail(
                                    "unary operand needs an explicit conversion to its result type",
                                    span,
                                ));
                            }
                        }
                        InstKind::Binary { op, lhs, rhs } => {
                            if inst.ty == Type::BytePtr || body.value_types[rhs] == Type::BytePtr {
                                return Err(fail("integer binary operation on a pointer", span));
                            }
                            if body.value_types[lhs] != inst.ty
                                || (!matches!(op, BinOp::Shl | BinOp::Shr)
                                    && body.value_types[rhs] != inst.ty)
                            {
                                return Err(fail("binary operands need explicit conversions to the operation type", span));
                            }
                        }
                        InstKind::Const(_) | InstKind::Cast(_) => {}
                    }
                }
                Inst::Load { dest, local, .. } => {
                    let local = body
                        .locals
                        .get(*local)
                        .ok_or_else(|| fail("load local index is out of range", span))?;
                    if body.value_types[*dest] != local.ty {
                        return Err(fail("load result must match its local type; convert explicitly after loading", span));
                    }
                }
                Inst::Store { local, value, .. } => {
                    let local = body
                        .locals
                        .get(*local)
                        .ok_or_else(|| fail("store local index is out of range", span))?;
                    if body.value_types[*value] != local.ty {
                        return Err(fail("store value must match its local type; convert explicitly before storing", span));
                    }
                }
                Inst::Compare {
                    dest,
                    operand_type,
                    lhs,
                    rhs,
                    ..
                } => {
                    if *operand_type == Type::BytePtr {
                        return Err(fail("pointer comparisons are not supported yet", span));
                    }
                    if body.value_types[*dest] != Type::I16 {
                        return Err(fail("comparison result must have the C int type", span));
                    }
                    if body.value_types[*lhs] != *operand_type
                        || body.value_types[*rhs] != *operand_type
                    {
                        return Err(fail(
                            "comparison operands need explicit conversions to the comparison type",
                            span,
                        ));
                    }
                }
                Inst::ArrayLoad {
                    dest,
                    index,
                    element_type,
                    ..
                } => {
                    if !matches!(body.value_types[*index], Type::U8 | Type::I16 | Type::U16)
                        || *element_type == Type::BytePtr
                        || body.value_types[*dest] != *element_type
                    {
                        return Err(fail(
                            "array load needs an integer index and matching element/result types",
                            span,
                        ));
                    }
                }
                Inst::ArrayStore {
                    index,
                    value,
                    element_type,
                    ..
                } => {
                    if !matches!(body.value_types[*index], Type::U8 | Type::I16 | Type::U16)
                        || *element_type == Type::BytePtr
                        || body.value_types[*value] != *element_type
                    {
                        return Err(fail(
                            "array store needs an integer index and explicitly converted element",
                            span,
                        ));
                    }
                }
                Inst::Peek {
                    dest,
                    address,
                    kind,
                    ..
                } => {
                    if body.value_types[*address] != Type::U16 {
                        return Err(fail(
                            "peek address must be explicitly converted to uint16_t",
                            span,
                        ));
                    }
                    let ty = kind.ty();
                    if body.value_types[*dest] != ty {
                        return Err(fail(
                            "peek result type must match its byte/word access width",
                            span,
                        ));
                    }
                }
                Inst::Poke {
                    address,
                    value,
                    kind,
                    ..
                } => {
                    if body.value_types[*address] != Type::U16 {
                        return Err(fail(
                            "poke address must be explicitly converted to uint16_t",
                            span,
                        ));
                    }
                    let ty = kind.ty();
                    if body.value_types[*value] != ty {
                        return Err(fail(
                            "poke value needs an explicit conversion to its byte/word access width",
                            span,
                        ));
                    }
                }
                // Call signatures and format language are checked by their
                // dedicated frontend/interprocedural passes. Their SSA operand
                // indices, result definitions and dominance are checked here.
                Inst::Printf { args, .. } => {
                    if args
                        .iter()
                        .any(|value| body.value_types[*value] == Type::BytePtr)
                    {
                        return Err(fail("printf pointer arguments are not supported", span));
                    }
                }
                Inst::PutChar { value, .. } | Inst::PrintNumber { value, .. } => {
                    if body.value_types[*value] == Type::BytePtr {
                        return Err(fail("integer output operation on a pointer", span));
                    }
                }
                Inst::Call { .. } => {}
            }
        }
        let position = block.instructions.len();
        for operand in block.terminator.operands() {
            if operand >= values {
                return Err(fail(
                    format!("terminator value {operand} is outside the type table"),
                    function.span,
                ));
            }
            uses.push((operand, block_id, position, function.span));
        }
        if let Terminator::Return(value) = block.terminator {
            if body.value_types[value] != function.return_type {
                return Err(fail(
                    "return value needs an explicit conversion to the function return type",
                    function.span,
                ));
            }
        }
        if let Terminator::Branch { condition, .. } = block.terminator {
            if body.value_types[condition] == Type::BytePtr {
                return Err(fail(
                    "pointer conditions are not supported yet",
                    function.span,
                ));
            }
        }
    }
    if let Some(missing) = definitions.iter().position(Option::is_none) {
        return Err(fail(
            format!("value {missing} has a type but no definition; value IDs must be dense"),
            function.span,
        ));
    }
    let reachable = body.reachable();
    let all: BTreeSet<_> = reachable
        .iter()
        .enumerate()
        .filter_map(|(id, live)| live.then_some(id))
        .collect();
    let mut dominators = vec![all.clone(); blocks];
    dominators[body.entry] = BTreeSet::from([body.entry]);
    loop {
        let mut changed = false;
        for block in 0..blocks {
            if !reachable[block] || block == body.entry {
                continue;
            }
            let mut parents = predecessors[block]
                .iter()
                .copied()
                .filter(|parent| reachable[*parent]);
            let first = parents
                .next()
                .expect("a reachable non-entry block has a reachable predecessor");
            let mut next = dominators[first].clone();
            for parent in parents {
                next = next.intersection(&dominators[parent]).copied().collect();
            }
            next.insert(block);
            if next != dominators[block] {
                dominators[block] = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for (value, block, position, span) in uses {
        if !reachable[block] {
            continue;
        }
        let (definition_block, definition_position) =
            definitions[value].expect("all values have definitions");
        if definition_block == block {
            if definition_position >= position {
                return Err(fail(
                    format!("value {value} is used before its definition in block {block}"),
                    span,
                ));
            }
        } else if !dominators[block].contains(&definition_block) {
            return Err(fail(format!("definition of value {value} in block {definition_block} does not dominate its use in block {block}"), span));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::{Block, CompareOp, Local, MemoryKind};
    use crate::ir::{Instruction, Param};

    fn value(dest: usize, ty: Type, kind: InstKind) -> Inst {
        Inst::Value(Instruction {
            dest,
            ty,
            kind,
            span: Span::default(),
        })
    }
    fn function(types: Vec<Type>, blocks: Vec<Block>) -> Function {
        Function {
            name: "verify_test".into(),
            params: vec![Param {
                name: "x".into(),
                ty: Type::U16,
                span: Span::default(),
            }],
            return_type: Type::U16,
            instructions: vec![],
            return_value: 0,
            span: Span::default(),
            cfg: Some(Body {
                locals: vec![Local {
                    name: "byte_local".into(),
                    ty: Type::U8,
                }],
                value_types: types,
                blocks,
                entry: 0,
            }),
        }
    }
    fn parameter() -> Inst {
        value(0, Type::U16, InstKind::Param(0))
    }
    fn one_block(instructions: Vec<Inst>, types: Vec<Type>) -> Function {
        function(
            types,
            vec![Block {
                instructions,
                terminator: Terminator::Return(0),
            }],
        )
    }

    #[test]
    fn local_conversions_must_be_explicit() {
        let store = one_block(
            vec![
                parameter(),
                Inst::Store {
                    local: 0,
                    value: 0,
                    span: Span::default(),
                },
            ],
            vec![Type::U16],
        );
        assert!(verify(&store).unwrap_err().message.contains("store value"));
        let load = one_block(
            vec![
                parameter(),
                Inst::Load {
                    dest: 1,
                    local: 0,
                    span: Span::default(),
                },
            ],
            vec![Type::U16, Type::U16],
        );
        assert!(verify(&load).unwrap_err().message.contains("load result"));
        let valid = one_block(
            vec![
                parameter(),
                value(1, Type::U8, InstKind::Cast(0)),
                Inst::Store {
                    local: 0,
                    value: 1,
                    span: Span::default(),
                },
                Inst::Load {
                    dest: 2,
                    local: 0,
                    span: Span::default(),
                },
            ],
            vec![Type::U16, Type::U8, Type::U8],
        );
        verify(&valid).unwrap();
    }

    #[test]
    fn dominance_follows_edges_not_block_or_value_number_order() {
        let valid = function(
            vec![Type::U16, Type::U16],
            vec![
                Block {
                    instructions: vec![parameter()],
                    terminator: Terminator::Jump(2),
                },
                Block {
                    instructions: vec![],
                    terminator: Terminator::Return(1),
                },
                Block {
                    instructions: vec![value(1, Type::U16, InstKind::Cast(0))],
                    terminator: Terminator::Jump(1),
                },
            ],
        );
        verify(&valid).unwrap();
        let mut bad = valid.clone();
        bad.cfg.as_mut().unwrap().blocks[0].terminator = Terminator::Branch {
            condition: 0,
            then_block: 1,
            else_block: 2,
        };
        assert!(verify(&bad)
            .unwrap_err()
            .message
            .contains("does not dominate"));
        let before = one_block(
            vec![value(1, Type::U16, InstKind::Cast(0)), parameter()],
            vec![Type::U16, Type::U16],
        );
        assert!(verify(&before)
            .unwrap_err()
            .message
            .contains("before its definition"));
    }

    #[test]
    fn loops_and_unreachable_unused_values_are_accepted_without_false_dominance() {
        let valid = function(
            vec![Type::U16, Type::U16, Type::U16],
            vec![
                Block {
                    instructions: vec![parameter()],
                    terminator: Terminator::Jump(1),
                },
                Block {
                    instructions: vec![value(
                        1,
                        Type::U16,
                        InstKind::Binary {
                            op: BinOp::Add,
                            lhs: 0,
                            rhs: 0,
                        },
                    )],
                    terminator: Terminator::Branch {
                        condition: 0,
                        then_block: 1,
                        else_block: 2,
                    },
                },
                Block {
                    instructions: vec![],
                    terminator: Terminator::Return(0),
                },
                // Unreachable code still has a well-typed definition, but its
                // self-reference is not subject to executable-use dominance.
                Block {
                    instructions: vec![value(2, Type::U16, InstKind::Cast(2))],
                    terminator: Terminator::Unreachable,
                },
            ],
        );
        verify(&valid).unwrap();
        let mut bad = valid.clone();
        bad.cfg.as_mut().unwrap().blocks[2].terminator = Terminator::Return(2);
        assert!(verify(&bad)
            .unwrap_err()
            .message
            .contains("does not dominate"));
    }

    #[test]
    fn bounds_dense_definitions_and_operation_types_are_checked() {
        let mut bad = one_block(vec![parameter()], vec![Type::U16]);
        bad.cfg.as_mut().unwrap().blocks[0].terminator = Terminator::Jump(9);
        assert!(verify(&bad)
            .unwrap_err()
            .message
            .contains("nonexistent block"));
        let duplicate = one_block(vec![parameter(), parameter()], vec![Type::U16]);
        assert!(verify(&duplicate)
            .unwrap_err()
            .message
            .contains("more than one"));
        let missing = one_block(vec![parameter()], vec![Type::U16, Type::U8]);
        assert!(verify(&missing)
            .unwrap_err()
            .message
            .contains("no definition"));
        let operand = one_block(
            vec![parameter(), value(1, Type::U16, InstKind::Cast(3))],
            vec![Type::U16, Type::U16],
        );
        assert!(verify(&operand)
            .unwrap_err()
            .message
            .contains("operand value"));
        let wrong_parameter =
            one_block(vec![value(0, Type::U8, InstKind::Param(0))], vec![Type::U8]);
        assert!(verify(&wrong_parameter)
            .unwrap_err()
            .message
            .contains("ABI type"));
        let wrong_binary = one_block(
            vec![
                parameter(),
                value(1, Type::U8, InstKind::Cast(0)),
                value(
                    2,
                    Type::U16,
                    InstKind::Binary {
                        op: BinOp::Add,
                        lhs: 0,
                        rhs: 1,
                    },
                ),
            ],
            vec![Type::U16, Type::U8, Type::U16],
        );
        assert!(verify(&wrong_binary)
            .unwrap_err()
            .message
            .contains("binary operands"));
        let shift = one_block(
            vec![
                parameter(),
                value(1, Type::U8, InstKind::Cast(0)),
                value(
                    2,
                    Type::U16,
                    InstKind::Binary {
                        op: BinOp::Shr,
                        lhs: 0,
                        rhs: 1,
                    },
                ),
            ],
            vec![Type::U16, Type::U8, Type::U16],
        );
        verify(&shift).unwrap();
        let compare = one_block(
            vec![
                parameter(),
                Inst::Compare {
                    dest: 1,
                    op: CompareOp::Eq,
                    operand_type: Type::U16,
                    lhs: 0,
                    rhs: 0,
                    span: Span::default(),
                },
            ],
            vec![Type::U16, Type::U16],
        );
        assert!(verify(&compare).unwrap_err().message.contains("C int type"));
    }

    #[test]
    fn bus_addresses_and_values_require_explicit_fixed_width_types() {
        let span = Span::default();
        let valid = one_block(
            vec![
                parameter(),
                Inst::Peek {
                    dest: 1,
                    address: 0,
                    kind: MemoryKind::Byte,
                    span,
                },
                Inst::Poke {
                    address: 0,
                    value: 1,
                    kind: MemoryKind::Byte,
                    span,
                },
            ],
            vec![Type::U16, Type::U8],
        );
        verify(&valid).unwrap();
        let mut wrong_address = valid.clone();
        wrong_address.cfg.as_mut().unwrap().blocks[0].instructions[2] = Inst::Poke {
            address: 1,
            value: 1,
            kind: MemoryKind::Byte,
            span,
        };
        assert!(verify(&wrong_address)
            .unwrap_err()
            .message
            .contains("address"));
        let mut wrong_read = valid.clone();
        wrong_read.cfg.as_mut().unwrap().blocks[0].instructions[1] = Inst::Peek {
            dest: 1,
            address: 0,
            kind: MemoryKind::Word,
            span,
        };
        assert!(verify(&wrong_read)
            .unwrap_err()
            .message
            .contains("peek result"));
        let mut wrong_write = valid;
        wrong_write.cfg.as_mut().unwrap().blocks[0].instructions[2] = Inst::Poke {
            address: 0,
            value: 1,
            kind: MemoryKind::Word,
            span,
        };
        assert!(verify(&wrong_write)
            .unwrap_err()
            .message
            .contains("poke value"));
    }
}
