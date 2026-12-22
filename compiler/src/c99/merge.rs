//! Size-oriented function merging. Private functions that differ only in
//! constants can take the differing bytes as extra parameters. Keep the
//! control flow and all effects, including the order of volatile accesses.
//! Each backend compares the final linked-size estimate with ordinary lowering.
use super::{ir::*, opt, verify};
use crate::profile::Profile;
use std::collections::{BTreeMap, BTreeSet};

fn compatible(f: &Function, g: &Function) -> bool {
    f.params == g.params
        && f.return_type == g.return_type
        && f.values == g.values
        && f.locals.len() == g.locals.len()
        && f.locals
            .iter()
            .zip(&g.locals)
            .all(|(a, b)| (a.size, a.alignment, a.volatile) == (b.size, b.alignment, b.volatile))
        && f.instructions.len() == g.instructions.len()
        && f.instructions
            .iter()
            .zip(&g.instructions)
            .all(|(a, b)| match (a, b) {
                (Inst::Const { dst, .. }, Inst::Const { dst: other, .. }) => dst == other,
                (
                    Inst::Call { dst, args, .. },
                    Inst::Call {
                        dst: d, args: p, ..
                    },
                ) => dst == d && args == p,
                _ => a == b,
            })
}

fn temp(f: &mut Function, ty: ValueType) -> usize {
    f.values.push(ty);
    f.values.len() - 1
}

fn constant(f: &mut Function, ty: ValueType, value: u32) -> usize {
    let dst = temp(f, ty);
    f.instructions.push(Inst::Const { dst, value });
    dst
}

/// Each column supplies one byte per caller. Constants with the same
/// differences share a column even if their absolute values differ.
struct Variants {
    columns: Vec<Vec<u32>>,
    substitutions: BTreeMap<usize, (usize, u32)>,
    call: Option<(usize, usize)>, // instruction and selector column
}

fn analyze(family: &[&Function]) -> Option<Variants> {
    let f = family[0];
    let mut columns: Vec<Vec<u32>> = Vec::new();
    let mut substitutions = BTreeMap::new();
    let mut calls = Vec::new();
    for (at, inst) in f.instructions.iter().enumerate() {
        if family.iter().all(|g| &g.instructions[at] == inst) {
            continue;
        }
        match inst {
            Inst::Const { dst, .. }
                if matches!(f.values[*dst], ValueType::BYTE | ValueType::WORD) =>
            {
                let mut values: Vec<_> = family
                    .iter()
                    .map(|g| match g.instructions[at] {
                        Inst::Const { value, .. } => value,
                        _ => unreachable!(),
                    })
                    .collect();
                let min = *values.iter().min()?;
                for v in &mut values {
                    *v -= min;
                }
                if values.iter().any(|&v| v > 255) {
                    return None;
                }
                let col = columns
                    .iter()
                    .position(|c| c == &values)
                    .unwrap_or_else(|| {
                        columns.push(values);
                        columns.len() - 1
                    });
                substitutions.insert(at, (col, min));
            }
            Inst::Call { .. } => calls.push(at),
            _ => return None,
        }
    }
    if columns.is_empty() || columns.len() > 3 || calls.len() > 1 {
        return None;
    }
    let call = if let Some(&at) = calls.first() {
        // An injective column identifies the exact original callee.
        let selector = columns
            .iter()
            .position(|v| v.iter().collect::<BTreeSet<_>>().len() == v.len())?;
        Some((at, selector))
    } else {
        None
    };
    Some(Variants {
        columns,
        substitutions,
        call,
    })
}

fn load(f: &mut Function, local: LocalId) -> ValueId {
    let address = temp(f, ValueType::WORD);
    let dst = temp(f, ValueType::BYTE);
    f.instructions.push(Inst::Address {
        dst: address,
        address: Address::Local(local),
    });
    f.instructions.push(Inst::Load {
        dst,
        address,
        volatile: false,
    });
    dst
}

fn materialize(f: &mut Function, dst: ValueId, local: LocalId, base: u32) {
    let ty = f.values[dst];
    let mut src = load(f, local);
    if ty == ValueType::WORD {
        let word = if base == 0 { dst } else { temp(f, ty) };
        f.instructions.push(Inst::Cast {
            dst: word,
            src,
            boolean: false,
        });
        src = word;
    }
    if base != 0 {
        let rhs = constant(f, ty, base);
        f.instructions.push(Inst::Binary {
            dst,
            op: Binary::Add,
            lhs: src,
            rhs,
        });
    } else if src != dst {
        f.instructions.push(Inst::Copy { dst, src });
    }
}

fn dispatch(
    f: &mut Function,
    family: &[&Function],
    at: usize,
    local: LocalId,
    selectors: &[u32],
) -> Option<()> {
    // The source function can still contain labels beyond this call.
    let original = family[0];
    let mut label = original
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
        .unwrap_or(0)
        .checked_add(1)?;
    let selector = load(f, local);
    let done = label;
    label = label.checked_add(1)?;
    for (id, g) in family.iter().enumerate() {
        if id + 1 == family.len() {
            f.instructions.push(g.instructions[at].clone());
            break;
        }
        let rhs = constant(f, ValueType::BYTE, selectors[id]);
        let dst = temp(f, ValueType::BYTE);
        f.instructions.push(Inst::Binary {
            dst,
            op: Binary::Eq,
            lhs: selector,
            rhs,
        });
        let yes = label;
        label = label.checked_add(2)?;
        f.instructions.push(Inst::Branch {
            condition: dst,
            yes,
            no: yes + 1,
        });
        f.instructions.push(Inst::Label(yes));
        f.instructions.push(g.instructions[at].clone());
        f.instructions.push(Inst::Jump(done));
        f.instructions.push(Inst::Label(yes + 1));
    }
    f.instructions.push(Inst::Label(done));
    Some(())
}

fn build(family: &[&Function]) -> Option<(Function, Vec<Vec<u32>>)> {
    let Variants {
        columns,
        substitutions,
        call,
    } = analyze(family)?;
    let mut f = family[0].clone();
    let original = std::mem::take(&mut f.instructions);
    let mut arguments = vec![];
    for _ in &columns {
        let local = f.locals.len();
        f.params.push(local);
        f.locals.push(Local {
            name: format!("variant_{local}"),
            size: 1,
            alignment: 1,
            volatile: false,
        });
        arguments.push(local);
    }
    for (at, inst) in original.into_iter().enumerate() {
        if let Some(&(col, base)) = substitutions.get(&at) {
            let Inst::Const { dst, .. } = inst else {
                return None;
            };
            materialize(&mut f, dst, arguments[col], base);
        } else if let Some((_, col)) = call.filter(|(index, _)| at == *index) {
            dispatch(&mut f, family, at, arguments[col], &columns[col])?;
        } else {
            f.instructions.push(inst);
        }
    }
    Some((f, columns))
}

pub(crate) fn candidate(p: &Program, profile: &Profile) -> Option<Program> {
    let mut fixed: BTreeSet<_> = p.roots.iter().collect();
    for o in &p.objects {
        fixed.extend(o.relocations.iter().map(|r| &r.symbol));
    }
    for i in p.functions.iter().flat_map(|f| &f.instructions) {
        if let Inst::Address {
            address: Address::Global(n),
            ..
        } = i
        {
            fixed.insert(n);
        }
    }
    let mut groups: Vec<Vec<&Function>> = Vec::new();
    for f in &p.functions {
        if fixed.contains(&f.name)
            || profile.protects(&f.name)
            || f.instructions.len() < 40
            || f.locals.iter().any(|l| l.volatile)
            || !verify::escaped_values(f).is_empty()
            || !opt::escaping_locals(f).0.is_empty()
        {
            continue;
        }
        if let Some(group) = groups.iter_mut().find(|g| compatible(g[0], f)) {
            group.push(f)
        } else {
            groups.push(vec![f])
        }
    }
    let mut redirects = BTreeMap::new();
    let mut merged = BTreeMap::new();
    for family in groups
        .into_iter()
        .filter(|g| g.len() >= 4 && g.len() <= 256)
    {
        let Some((function, columns)) = build(&family) else {
            continue;
        };
        for (id, g) in family.iter().enumerate() {
            redirects.insert(
                g.name.clone(),
                (
                    function.name.clone(),
                    columns.iter().map(|c| c[id]).collect::<Vec<_>>(),
                ),
            );
        }
        merged.insert(function.name.clone(), function);
    }
    let mut changed = !redirects.is_empty();
    let mut result = p.clone();
    result.functions.retain_mut(|f| {
        if let Some(new) = merged.remove(&f.name) {
            *f = new
        } else if redirects.contains_key(&f.name) {
            return false;
        }
        for mut i in std::mem::take(&mut f.instructions) {
            if let Inst::Call { function, args, .. } = &mut i {
                if let Some((target, values)) = redirects.get(function) {
                    function.clone_from(target);
                    for &value in values {
                        args.push(constant(f, ValueType::BYTE, value));
                    }
                }
            }
            f.instructions.push(i)
        }
        true
    });
    for f in &mut result.functions {
        if !profile.protects(&f.name) {
            changed |= super::repetition::optimize(f);
        }
    }
    changed |= opt::static_calls::specialize(&mut result, profile, &fixed);
    changed |= super::initializers::optimize(&mut result, profile);
    changed |= super::initializers::pair_stores(&mut result);
    if !changed {
        return None;
    }
    verify::verify(&result).ok()?;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn family() -> Program {
        let mut source = String::from("#include <stdint.h>\nuint8_t regs[40];\n");
        for bank in 0..4 {
            source.push_str(&format!("static void update{bank}(uint8_t v) {{\n"));
            for i in 0..8 {
                source.push_str(&format!("regs[{}] ^= (uint8_t)(v + {i}u);\n", bank * 8 + i));
            }
            source.push_str("}\n");
        }
        source.push_str("void tick(uint8_t v) {update0(v);update1(v);update2(v);update3(v);}");
        crate::c99::compile(&source, &[], &["tick".into()], true).unwrap()
    }

    #[test]
    fn shared_offset_column_needs_only_one_formal() {
        let p = family();
        let shared = candidate(&p, &Profile::default()).unwrap();
        assert_eq!(shared.functions.len(), 2);
        let merged = shared
            .functions
            .iter()
            .find(|f| f.name == "update0")
            .unwrap();
        assert_eq!(merged.params.len(), 2);
        let entry = shared.functions.iter().find(|f| f.name == "tick").unwrap();
        let shared_calls = entry.instructions.iter().filter(|i| {
            matches!(i, Inst::Call { args, function, .. }
                if args.len() == 2 && function == "update0")
        });
        assert_eq!(shared_calls.count(), 4);
    }

    #[test]
    fn retained_entries_and_volatile_locals_are_not_parameterized() {
        let mut p = family();
        assert!(candidate(&p, &Profile::train([("update1", 42)])).is_none());
        p.roots.push("update3".into());
        assert!(candidate(&p, &Profile::default()).is_none());
        p.roots.pop();
        p.functions
            .iter_mut()
            .find(|f| f.name == "update2")
            .unwrap()
            .locals[0]
            .volatile = true;
        assert!(candidate(&p, &Profile::default()).is_none());
    }
}
