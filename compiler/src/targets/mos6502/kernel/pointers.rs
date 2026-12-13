//! Representation lowering, not an optional optimization: native 6502 pointers
//! and address words have identical bits and a fixed zero base. Keep them typed
//! separately through C analysis, then erase addrof/toptr conversions before
//! register/scratch allocation so even -O0 emits no conversion instructions.
use crate::cfg::{self, Body, Inst, Terminator};
use crate::ir::{Function, InstKind, Type};

pub(super) fn lower(function: &Function) -> Result<Option<Function>, String> {
    if function.return_type != Type::BytePtr
        && !function.params.iter().any(|p| p.ty == Type::BytePtr)
        && !function
            .instructions
            .iter()
            .any(|value| value.ty == Type::BytePtr)
        && !function.cfg.as_ref().is_some_and(|body| {
            body.value_types.contains(&Type::BytePtr)
                || body.locals.iter().any(|local| local.ty == Type::BytePtr)
        })
    {
        return Ok(None);
    }
    let mut body = Body::from_function(function);
    cfg::verify(function).map_err(|error| error.to_string())?;
    let mut aliases: Vec<_> = (0..body.value_types.len()).collect();
    for inst in body.blocks.iter().flat_map(|block| &block.instructions) {
        if let Inst::Value(instruction) = inst {
            if let InstKind::Cast(source) = instruction.kind {
                if instruction.ty == Type::BytePtr || body.value_types[source] == Type::BytePtr {
                    aliases[instruction.dest] = source;
                }
            }
        }
    }
    let mut roots = vec![0; aliases.len()];
    for (id, root) in roots.iter_mut().enumerate() {
        *root = id;
        let mut remaining = aliases.len();
        while aliases[*root] != *root {
            if remaining == 0 {
                return Err("cyclic pointer representation conversions in IR".into());
            }
            remaining -= 1;
            *root = aliases[*root];
        }
    }
    let lower_type = |ty| if ty == Type::BytePtr { Type::U16 } else { ty };
    let mut types = Vec::new();
    let mut ids = vec![0; aliases.len()];
    for (id, ty) in body.value_types.iter().enumerate() {
        if aliases[id] == id {
            ids[id] = types.len();
            types.push(lower_type(*ty));
        }
    }
    let map: Vec<_> = roots.iter().map(|root| ids[*root]).collect();
    let locals: Vec<_> = (0..body.locals.len()).collect();
    let blocks: Vec<_> = (0..body.blocks.len()).collect();
    for block in &mut body.blocks {
        block
            .instructions
            .retain(|inst| inst.dest().is_none_or(|id| aliases[id] == id));
        for inst in &mut block.instructions {
            *inst = inst.remap(&map, &locals);
            if let Inst::Value(value) = inst {
                value.ty = lower_type(value.ty);
            }
        }
        block.terminator = block.terminator.remap(&map, &blocks);
    }
    body.value_types = types;
    for local in &mut body.locals {
        local.ty = lower_type(local.ty);
    }
    let mut lowered = function.clone();
    lowered.return_type = lower_type(lowered.return_type);
    for parameter in &mut lowered.params {
        parameter.ty = lower_type(parameter.ty);
    }
    if function.cfg.is_some() {
        lowered.cfg = Some(body);
    } else {
        lowered.instructions = body.blocks[0]
            .instructions
            .iter()
            .map(|inst| {
                let Inst::Value(value) = inst else {
                    unreachable!("pure scalar body")
                };
                value.clone()
            })
            .collect();
        let Terminator::Return(value) = body.blocks[0].terminator else {
            unreachable!("pure scalar return")
        };
        lowered.return_value = value;
    }
    cfg::verify(&lowered).map_err(|error| error.to_string())?;
    Ok(Some(lowered))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::Block;
    use crate::ir::{Instruction, Param};
    use crate::Span;

    fn roundtrip() -> Function {
        let span = Span::default();
        Function {
            name: "roundtrip".into(),
            params: vec![Param {
                name: "address".into(),
                ty: Type::U16,
                span,
            }],
            return_type: Type::U16,
            instructions: vec![
                Instruction {
                    dest: 0,
                    ty: Type::U16,
                    kind: InstKind::Param(0),
                    span,
                },
                Instruction {
                    dest: 1,
                    ty: Type::BytePtr,
                    kind: InstKind::Cast(0),
                    span,
                },
                Instruction {
                    dest: 2,
                    ty: Type::U16,
                    kind: InstKind::Cast(1),
                    span,
                },
            ],
            return_value: 2,
            span,
            cfg: None,
        }
    }

    #[test]
    fn native_pointer_conversion_has_no_storage_or_instructions() {
        let original = roundtrip();
        let lowered = lower(&original).unwrap().unwrap();
        assert_eq!(lowered.instructions, original.instructions[..1]);
        assert_eq!(lowered.return_value, 0);
        // The shared typed source stays intact for diagnostics and other targets.
        assert_eq!(original.instructions[1].ty, Type::BytePtr);
    }

    #[test]
    fn aliases_follow_dominance_not_block_listing_order() {
        let mut function = roundtrip();
        let values = std::mem::take(&mut function.instructions);
        function.cfg = Some(Body {
            locals: vec![],
            value_types: vec![Type::U16, Type::BytePtr, Type::U16],
            blocks: vec![
                Block {
                    instructions: vec![Inst::Value(values[0].clone())],
                    terminator: Terminator::Jump(2),
                },
                Block {
                    instructions: vec![Inst::Value(values[2].clone())],
                    terminator: Terminator::Return(2),
                },
                Block {
                    instructions: vec![Inst::Value(values[1].clone())],
                    terminator: Terminator::Jump(1),
                },
            ],
            entry: 0,
        });
        let lowered = lower(&function).unwrap().unwrap();
        let body = lowered.cfg.unwrap();
        assert_eq!(body.value_types, vec![Type::U16]);
        assert!(body.blocks[1].instructions.is_empty());
        assert!(body.blocks[2].instructions.is_empty());
        assert_eq!(body.blocks[1].terminator, Terminator::Return(0));
    }

    #[test]
    fn malformed_pointer_integer_conversion_is_rejected_before_erasure() {
        let mut function = roundtrip();
        function.instructions[2].ty = Type::U8;
        function.return_type = Type::U8;
        assert!(lower(&function)
            .unwrap_err()
            .contains("pointer representation conversion"));
    }
}
