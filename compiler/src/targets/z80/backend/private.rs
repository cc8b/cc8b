//! Prove which local objects are visible only inside the current function.
//!
//! A field address is not itself an escape. Follow immutable, rematerializable
//! local addresses through constant offsets and require every use to be an
//! in-bounds, nonvolatile direct access or another such address calculation.
//! Unknown indexing, mutable address snapshots, pointer publication and calls
//! conservatively pin all locals: an unbounded local-derived access can reach
//! neighboring local storage in the 16-bit memory model. Public parameter slots remain
//! externally visible, even when the C body never takes their addresses.
use super::layout::{self, Frame, Known};
use crate::c99::{ir::*, verify};
use std::collections::{BTreeSet, HashMap};

pub(super) fn locals(
    function: &Function,
    frame: &Frame,
    private_parameters: bool,
) -> BTreeSet<usize> {
    inspect(function, frame, private_parameters).unwrap_or_default()
}

/// No address derived from this active frame can reach neighboring storage.
/// The caller also excludes externally visible frames and machine-pinned slots.
pub(super) fn isolated(function: &Function, frame: &Frame) -> bool {
    verify::escaped_values(function).is_empty() && inspect(function, frame, true).is_some()
}

fn inspect(
    function: &Function,
    frame: &Frame,
    private_parameters: bool,
) -> Option<BTreeSet<usize>> {
    let names: HashMap<_, _> = (0..function.locals.len())
        .map(|id| (layout::local(function, id), id))
        .collect();
    let mut result: BTreeSet<_> = function
        .locals
        .iter()
        .enumerate()
        .filter(|(id, local)| {
            !local.volatile && (private_parameters || !function.params.contains(id))
        })
        .map(|(id, _)| id)
        .collect();

    let address = |value: usize| match &frame.known[value] {
        Some(Known::Address(name, offset)) => names.get(name).map(|&id| (id, i32::from(*offset))),
        _ => None,
    };
    let within = |id: usize, offset: i32, width: u16| {
        offset >= 0 && offset + i32::from(width) <= i32::from(function.locals[id].size)
    };

    // A mutable or address-taken pointer value is deliberately absent from
    // Frame::known. Pin its source object before considering any uses.
    for instruction in &function.instructions {
        if let Inst::Address {
            dst,
            address: Address::Local(id),
        } = instruction
        {
            if address(*dst) != Some((*id, 0)) {
                return None;
            }
        }
    }
    for instruction in &function.instructions {
        for value in verify::uses(instruction) {
            let Some((id, offset)) = address(value) else {
                continue;
            };
            let safe = match instruction {
                Inst::Load {
                    dst,
                    address: pointer,
                    volatile,
                } if *pointer == value => {
                    if *volatile {
                        result.remove(&id);
                    }
                    within(id, offset, function.values[*dst].size)
                }
                Inst::Store {
                    address: pointer,
                    src,
                    volatile,
                } if *pointer == value && *src != value => {
                    if *volatile {
                        result.remove(&id);
                    }
                    within(id, offset, function.values[*src].size)
                }
                Inst::Copy { dst, .. } => address(*dst) == Some((id, offset)),
                Inst::Cast {
                    dst,
                    src,
                    boolean: false,
                } if function.values[*src].size == 2 && function.values[*dst].size == 2 => {
                    address(*dst) == Some((id, offset))
                }
                Inst::Binary {
                    dst,
                    op: Binary::Add | Binary::Sub,
                    ..
                } => {
                    within(id, offset, 0)
                        && address(*dst)
                            .is_some_and(|(next, offset)| next == id && within(id, offset, 0))
                }
                _ => false,
            };
            if !safe {
                return None;
            }
        }
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program() -> Program {
        Program {
            roots: vec!["entry".into()],
            objects: vec![],
            functions: vec![Function {
                name: "entry".into(),
                params: vec![],
                return_type: Some(ValueType::BYTE),
                locals: vec![Local {
                    name: "pair".into(),
                    size: 2,
                    alignment: 1,
                    volatile: false,
                }],
                values: vec![
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::BYTE,
                ],
                instructions: vec![
                    Inst::Address {
                        dst: 0,
                        address: Address::Local(0),
                    },
                    Inst::Const { dst: 1, value: 1 },
                    Inst::Binary {
                        dst: 2,
                        op: Binary::Add,
                        lhs: 0,
                        rhs: 1,
                    },
                    Inst::Load {
                        dst: 3,
                        address: 2,
                        volatile: false,
                    },
                    Inst::Return(Some(3)),
                ],
            }],
        }
    }
    fn eligible(program: &Program, private_parameters: bool) -> BTreeSet<usize> {
        let frames = layout::frames(program).unwrap();
        locals(&program.functions[0], &frames[0], private_parameters)
    }
    #[test]
    fn constant_field_addresses_do_not_escape_the_local() {
        assert_eq!(eligible(&program(), false), BTreeSet::from([0]));
        let mut p = program();
        p.functions[0].params = vec![0];
        assert!(eligible(&p, false).is_empty());
        assert_eq!(eligible(&p, true), BTreeSet::from([0]));
    }
    #[test]
    fn volatile_unknown_or_out_of_bounds_uses_pin_the_whole_object() {
        for change in 0..5 {
            let mut p = program();
            let f = &mut p.functions[0];
            match change {
                0 => f.locals[0].volatile = true,
                1 => {
                    f.instructions[3] = Inst::Load {
                        dst: 3,
                        address: 2,
                        volatile: true,
                    }
                }
                2 => f.instructions[1] = Inst::Const { dst: 1, value: 2 },
                3 => f.values[3] = ValueType::WORD,
                _ => {
                    f.instructions[1] = Inst::Load {
                        dst: 1,
                        address: 0,
                        volatile: false,
                    }
                }
            }
            assert!(eligible(&p, false).is_empty(), "case {change}");
        }
    }
    #[test]
    fn published_mutable_and_address_taken_pointer_values_pin_the_object() {
        for change in 0..5 {
            let mut p = program();
            let f = &mut p.functions[0];
            match change {
                0 => f.instructions.push(Inst::Return(Some(2))),
                1 => f.instructions.push(Inst::Store {
                    address: 0,
                    src: 2,
                    volatile: false,
                }),
                2 => f.instructions.push(Inst::Const { dst: 2, value: 512 }),
                3 => {
                    f.values.push(ValueType::WORD);
                    f.instructions.push(Inst::Address {
                        dst: 4,
                        address: Address::Value(0),
                    });
                }
                _ => {
                    f.values.push(ValueType::WORD);
                    f.instructions.push(Inst::Unary {
                        dst: 4,
                        op: Unary::Neg,
                        src: 2,
                    });
                }
            }
            assert!(eligible(&p, false).is_empty(), "case {change}");
        }
    }
    #[test]
    fn overwide_access_pins_neighboring_local_objects() {
        let mut p = program();
        p.functions[0].locals.push(Local {
            name: "neighbor".into(),
            size: 1,
            alignment: 1,
            volatile: false,
        });
        p.functions[0].values[3] = ValueType::WORD;
        assert!(eligible(&p, true).is_empty());
        // A public/volatile source object also has to protect its neighbors;
        // its exclusion from promotion must not bypass the address proof.
        p.functions[0].params = vec![0];
        p.functions[0].locals[0].volatile = true;
        assert!(eligible(&p, false).is_empty());
    }
}
