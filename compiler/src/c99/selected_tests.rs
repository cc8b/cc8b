//! Expose immediate operands in `if (x >= (flag ? a : b))` and selected
//! bit masks. Split only the test and its branch. Both paths still evaluate
//! the same captured x once, including when it came from a volatile load.
use crate::c99::ir::{Binary, Function, Inst};
use crate::c99::verify::{private_value_counts, successors};

pub(super) fn specialize(f: &mut Function) -> Result<(), String> {
    if !f
        .instructions
        .windows(2)
        .any(|pair| matches!(pair, [Inst::Const { .. }, Inst::Jump(_)]))
    {
        return Ok(());
    }
    let counts = private_value_counts(f);
    let mut incoming = vec![0usize; f.instructions.len()];
    for edge in successors(f)?.into_iter().flatten() {
        incoming[edge] += 1;
    }
    for end in 6..f.instructions.len() {
        let code = &mut f.instructions[end - 6..=end];
        let [Inst::Const { dst: a, value }, Inst::Jump(target)] = &code[..2] else {
            continue;
        };
        let [Inst::Label(_), Inst::Const { dst: b, .. }, Inst::Label(join)] = &code[2..5] else {
            continue;
        };
        let [Inst::Binary { dst, op, lhs, rhs }, Inst::Branch { condition, yes, no }] = &code[5..]
        else {
            continue;
        };
        // Only these two definitions can reach the join. A third entry,
        // another use or an address escape would make the slots observable.
        if target != join
            || incoming[end - 2] != 2
            || a != b
            || a != rhs
            || dst != condition
            || counts[*rhs] != (2, 1)
            || counts[*dst] != (1, 1)
            || f.values[*rhs].size != 1
            || !matches!(
                op,
                Binary::Eq
                    | Binary::Ne
                    | Binary::Lt
                    | Binary::Le
                    | Binary::Gt
                    | Binary::Ge
                    | Binary::And
            )
        {
            continue;
        }
        // A fresh constant and predicate on the first edge give each use
        // a unique definition. The fallthrough edge keeps the old IDs.
        let literal = f.values.len();
        let predicate = literal + 1;
        f.values.push(f.values[*rhs]);
        f.values.push(f.values[*dst]);
        let first = [
            Inst::Const {
                dst: literal,
                value: *value,
            },
            Inst::Binary {
                dst: predicate,
                op: *op,
                lhs: *lhs,
                rhs: literal,
            },
            Inst::Branch {
                condition: predicate,
                yes: *yes,
                no: *no,
            },
            code[2].clone(),
            code[3].clone(),
        ];
        code[..5].clone_from_slice(&first);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::c99::ir::{
        Address,
        Inst::{Branch, Const, Jump, Label, Return},
        Program, ValueType,
    };

    fn mask() -> Function {
        Function {
            name: "mask".into(),
            params: vec![],
            locals: vec![],
            return_type: Some(ValueType::BYTE),
            values: vec![ValueType::BYTE; 3],
            instructions: vec![
                Const { dst: 0, value: 32 },
                Branch {
                    condition: 0,
                    yes: 0,
                    no: 1,
                },
                Label(0),
                Const { dst: 1, value: 16 },
                Jump(2),
                Label(1),
                Const { dst: 1, value: 32 },
                Label(2),
                Inst::Binary {
                    dst: 2,
                    op: Binary::And,
                    lhs: 0,
                    rhs: 1,
                },
                Branch {
                    condition: 2,
                    yes: 3,
                    no: 4,
                },
                Label(3),
                Return(Some(0)),
                Label(4),
                Return(Some(0)),
            ],
        }
    }

    #[test]
    fn masked_paths_use_distinct_literals_and_reach_the_same_exits() {
        let mut f = mask();
        specialize(&mut f).unwrap();
        let counts = private_value_counts(&f);
        assert_eq!(&counts[1..], &[(1, 1); 4]);
        for branch in [5, 9] {
            assert!(matches!(
                f.instructions[branch],
                Branch { yes: 3, no: 4, .. }
            ));
        }
        crate::c99::verify::verify(&Program {
            functions: vec![f.clone()],
            ..Program::default()
        })
        .unwrap();
        let before = f.clone();
        specialize(&mut f).unwrap();
        assert_eq!(before, f);
    }

    #[test]
    fn reject_extra_entries_uses_and_address_escapes() {
        let unchanged = |mut f: Function| {
            let before = f.clone();
            specialize(&mut f).unwrap();
            assert_eq!(before, f);
        };
        let mut extra = mask();
        extra.instructions.push(Jump(2));
        unchanged(extra);
        for id in [1, 2] {
            let mut used = mask();
            used.instructions[11] = Return(Some(id));
            unchanged(used);

            let mut exposed = mask();
            exposed.values.push(ValueType::WORD);
            exposed.instructions.insert(
                0,
                Inst::Address {
                    dst: 3,
                    address: Address::Value(id),
                },
            );
            unchanged(exposed);
        }
    }
}
