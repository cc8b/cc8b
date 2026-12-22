//! Reroll repeated straight-line regions with internal control flow. Compare
//! complete typed instruction streams up to renaming of temporaries and
//! labels. Each region must be closed except for fallthrough and returns.
//! The replacement executes the same operations in the same order, with
//! arithmetic progressions materialized from an unsigned byte trip counter.
use super::{ir::*, opt, verify};
use std::collections::BTreeMap;

const MIN_BODY: usize = 12;
const MAX_BODY: usize = 96;
const MIN_TRIPS: usize = 3;

#[derive(PartialEq, Eq)]
struct Shape {
    types: Vec<ValueType>,
    operations: Vec<Inst>,
}

struct Region {
    shape: Shape,
    constants: BTreeMap<usize, u32>,
}

fn targets(inst: &Inst) -> impl Iterator<Item = Label> {
    match inst {
        Inst::Jump(l) => [Some(*l), None],
        Inst::Branch { yes, no, .. } => [Some(*yes), Some(*no)],
        _ => [None, None],
    }
    .into_iter()
    .flatten()
}

fn region(f: &Function, start: usize, len: usize) -> Option<Region> {
    let body = f.instructions.get(start..start + len)?;
    let mut labels = BTreeMap::new();
    let mut ids = vec![usize::MAX; f.values.len()];
    let mut types = vec![];
    for inst in body {
        if let Inst::Label(label) = inst {
            labels.insert(*label, labels.len());
        }
        if let Some(v) = verify::destination(inst) {
            if ids[v] == usize::MAX {
                ids[v] = types.len();
                types.push(f.values[v]);
            }
        }
    }
    if labels.is_empty() {
        return None;
    }
    // No incoming edges, external values or outgoing temporary lifetimes.
    for (i, inst) in f.instructions.iter().enumerate() {
        let inside = (start..start + len).contains(&i);
        if targets(inst).any(|l| labels.contains_key(&l) != inside)
            || verify::destination(inst)
                .into_iter()
                .chain(verify::uses(inst))
                .any(|v| (ids[v] != usize::MAX) != inside)
        {
            return None;
        }
    }
    let locals: Vec<_> = (0..f.locals.len()).collect();
    let mut operations = body.to_vec();
    let mut constants = BTreeMap::new();
    for (i, inst) in operations.iter_mut().enumerate() {
        match inst {
            Inst::Label(l) | Inst::Jump(l) => *l = labels[l],
            Inst::Branch { yes, no, .. } => {
                *yes = labels[yes];
                *no = labels[no];
            }
            Inst::Const { value, .. } => {
                constants.insert(i, *value);
                *value = 0;
            }
            Inst::Contract { .. }
            | Inst::Guard { .. }
            | Inst::Trap { .. }
            | Inst::Address {
                address: Address::Value(_),
                ..
            } => return None,
            _ => {}
        }
        opt::remap(inst, &ids, &locals);
    }
    Some(Region {
        shape: Shape { types, operations },
        constants,
    })
}

struct Loop {
    period: usize,
    count: usize,
    steps: BTreeMap<usize, i32>,
}

fn recognize(f: &Function, start: usize, period: usize) -> Option<Loop> {
    let body = f.instructions.get(start..start + period)?;
    if !body.iter().any(|i| matches!(i, Inst::Branch { .. }))
        || !matches!(body.last(), Some(Inst::Label(_)))
    {
        return None;
    }
    // Cheap rejection before constructing maps and checking the boundary.
    for i in 1..MIN_TRIPS {
        let next = start + i * period;
        if !body
            .iter()
            .zip(f.instructions.get(next..next + period)?)
            .all(|(a, b)| std::mem::discriminant(a) == std::mem::discriminant(b))
        {
            return None;
        }
    }
    let first = region(f, start, period)?;
    let mut steps = BTreeMap::new();
    let mut count = 1;
    while count < 255 {
        let Some(next) = region(f, start + count * period, period) else {
            break;
        };
        if next.shape != first.shape {
            break;
        }
        let mut valid = true;
        for (&i, &base) in &first.constants {
            let value = next.constants[&i];
            if base == value && !steps.contains_key(&i) {
                continue;
            }
            let Inst::Const { dst, .. } = body[i] else {
                return None;
            };
            let delta = i64::from(value) - i64::from(base);
            if count == 1 && matches!(delta, -2 | -1 | 1 | 2) {
                steps.insert(i, delta as i32);
            }
            if !matches!(f.values[dst], ValueType::BYTE | ValueType::WORD)
                || base > 255
                || value > 255
                || steps
                    .get(&i)
                    .is_none_or(|&step| delta != i64::from(step) * count as i64)
            {
                valid = false;
                break;
            }
        }
        if !valid || steps.is_empty() {
            break;
        }
        count += 1;
    }
    (count >= MIN_TRIPS).then_some(Loop {
        period,
        count,
        steps,
    })
}

fn emit(f: &mut Function, body: &[Inst], plan: &Loop, head: Label) {
    // When all progressions descend, count down before the body. This
    // represents n-1..0 directly, avoiding a subtraction at every use.
    let descending = plan.steps.values().all(|step| *step < 0);
    let mut value = || {
        f.values.push(ValueType::BYTE);
        f.values.len() - 1
    };
    let counter = value();
    let one = value();
    let limit = value();
    let out = &mut f.instructions;
    out.push(Inst::Const {
        dst: counter,
        value: if descending { plan.count as u32 } else { 0 },
    });
    out.push(Inst::Const { dst: one, value: 1 });
    out.push(Inst::Const {
        dst: limit,
        value: if descending { 0 } else { plan.count as u32 },
    });
    out.push(Inst::Label(head));
    let next = value();
    let update = [
        Inst::Binary {
            dst: next,
            op: if descending { Binary::Sub } else { Binary::Add },
            lhs: counter,
            rhs: one,
        },
        Inst::Copy {
            dst: counter,
            src: next,
        },
    ];
    if descending {
        out.extend_from_slice(&update);
    }
    for (i, inst) in body.iter().enumerate() {
        let Some(&step) = plan.steps.get(&i) else {
            out.push(inst.clone());
            continue;
        };
        let Inst::Const { dst, value: base } = *inst else {
            unreachable!()
        };
        let (base, step) = if descending {
            (base - step.unsigned_abs() * (plan.count as u32 - 1), -step)
        } else {
            (base, step)
        };
        let index = if step.abs() == 1 {
            counter
        } else {
            let doubled = value();
            out.push(Inst::Binary {
                dst: doubled,
                op: Binary::Add,
                lhs: counter,
                rhs: counter,
            });
            doubled
        };
        let src = if base == 0 {
            index
        } else {
            let initial = value();
            let adjusted = value();
            out.push(Inst::Const {
                dst: initial,
                value: base,
            });
            out.push(Inst::Binary {
                dst: adjusted,
                op: if step < 0 { Binary::Sub } else { Binary::Add },
                lhs: initial,
                rhs: index,
            });
            adjusted
        };
        out.push(Inst::Cast {
            dst,
            src,
            boolean: false,
        });
    }
    if !descending {
        out.extend(update);
    }
    let more = value();
    out.push(Inst::Binary {
        dst: more,
        op: if descending { Binary::Ne } else { Binary::Lt },
        lhs: counter,
        rhs: limit,
    });
    out.push(Inst::Branch {
        condition: more,
        yes: head,
        no: head + 1,
    });
    out.push(Inst::Label(head + 1));
}

pub(super) fn optimize(f: &mut Function) -> bool {
    if !verify::escaped_values(f).is_empty() {
        return false;
    }
    let mut head = f
        .instructions
        .iter()
        .filter_map(|i| {
            if let Inst::Label(l) = i {
                Some(*l)
            } else {
                None
            }
        })
        .max()
        .unwrap_or(0);
    let mut plans = BTreeMap::new();
    let mut end = 0;
    for (i, inst) in f.instructions.iter().enumerate() {
        if i < end
            || !matches!(
                inst,
                Inst::Address {
                    address: Address::Global(_),
                    ..
                }
            )
        {
            continue;
        }
        if let Some(plan) = (MIN_BODY..=MAX_BODY.min((f.instructions.len() - i) / MIN_TRIPS))
            .find_map(|p| recognize(f, i, p))
        {
            end = i + plan.period * plan.count;
            plans.insert(i, plan);
        }
    }
    if plans.is_empty() || head.checked_add(2 * plans.len()).is_none() {
        return false;
    }
    let original = std::mem::take(&mut f.instructions);
    let mut cursor = 0;
    for (i, plan) in plans {
        f.instructions.extend_from_slice(&original[cursor..i]);
        emit(f, &original[i..i + plan.period], &plan, head + 1);
        head += 2;
        cursor = i + plan.period * plan.count;
    }
    f.instructions.extend_from_slice(&original[cursor..]);
    opt::compact(f);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(indices: &[u8]) -> Program {
        let mut src =
            String::from("#include <stdint.h>\nuint8_t source[16], result[16];\nvoid run(void){");
        for i in indices {
            src.push_str(&format!("if(source[{i}]) result[{i}]=source[{i}]+1u;"));
        }
        src.push('}');
        crate::c99::compile(&src, &[], &["run".into()], true).unwrap()
    }
    #[test]
    fn one_induction_variable_for_forward_or_descending_regions() {
        for indices in [[1, 3, 5, 7], [7, 6, 5, 4]] {
            let mut p = sample(&indices);
            let before = p.functions[0].instructions.len();
            assert!(optimize(&mut p.functions[0]));
            assert!(p.functions[0].instructions.len() < before);
            verify::verify(&p).unwrap();
        }
        assert!(!optimize(&mut sample(&[1, 2, 4, 5]).functions[0]));
    }

    #[test]
    fn alternate_entry_prevents_rerolling() {
        let mut p = sample(&[1, 2, 3]);
        let f = &mut p.functions[0];
        let label = f
            .instructions
            .iter()
            .find_map(|i| {
                if let Inst::Label(l) = i {
                    Some(*l)
                } else {
                    None
                }
            })
            .unwrap();
        f.instructions.insert(0, Inst::Jump(label));
        assert!(!optimize(f));
    }
}
