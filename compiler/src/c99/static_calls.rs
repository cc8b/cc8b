//! Evaluate closed, table-driven calls in hot code. A successful evaluation
//! produces only the ordered stores to mutable objects. Nothing is published
//! until the entire call returns. The original callee is still available to
//! callers with dynamic arguments.
//!
//! This is a candidate for the existing whole-image cost comparison, never
//! a mandatory expansion. Bound execution and code growth independently.
use super::*;
use crate::profile::Profile;

const STEP_LIMIT: usize = 4096;
const STORE_LIMIT: usize = 24;
const PROGRAM_LIMIT: usize = 128;

#[derive(Clone, Copy)]
enum Value {
    Bits(u32),
    Local(LocalId),
    Global(usize, usize),
}

impl Value {
    fn bits(self) -> Option<u32> {
        match self {
            Self::Bits(bits) => Some(bits),
            _ => None,
        }
    }
}

struct Write {
    object: usize,
    offset: usize,
    ty: ValueType,
    bits: u32,
}

fn evaluate(p: &Program, f: &Function, args: &[u32]) -> Option<Vec<Write>> {
    if f.return_type.is_some()
        || f.params.len() != args.len()
        || args.is_empty()
        || f.locals.iter().any(|l| l.volatile)
        || !escaped_values(f).is_empty()
        || f.values.iter().any(|t| !matches!(t.size, 1 | 2 | 4))
    {
        return None;
    }
    let mut locals = vec![None; f.locals.len()];
    for (&local, &bits) in f.params.iter().zip(args) {
        locals[local] = Some(Value::Bits(bits));
    }
    let mut values = vec![None; f.values.len()];
    let mut writes = Vec::new();
    let edges = successors(f).ok()?;
    let mut at = 0;
    let mut looped = false;
    let ty = |v: ValueId| f.values[v];
    for _ in 0..STEP_LIMIT {
        let inst = f.instructions.get(at)?;
        let get = |v: ValueId| values[v];
        let result = match *inst {
            Inst::Const { dst, value } => Value::Bits(value & mask(ty(dst))),
            Inst::Address {
                address: Address::Local(local),
                ..
            } => Value::Local(local),
            Inst::Address {
                address: Address::Global(ref name),
                ..
            } => Value::Global(p.objects.iter().position(|o| o.name == *name)?, 0),
            Inst::Copy { src, .. } => get(src)?,
            Inst::Cast { dst, src, boolean } => {
                let bits = get(src)?.bits()?;
                Value::Bits(if boolean {
                    u32::from(bits != 0)
                } else {
                    signed(bits, ty(src)) as u32 & mask(ty(dst))
                })
            }
            Inst::Binary { dst, op, lhs, rhs } => match (get(lhs)?, get(rhs)?) {
                (Value::Bits(x), Value::Bits(y)) => {
                    Value::Bits(binary(op, x, y, ty(lhs), ty(rhs))? & mask(ty(dst)))
                }
                (Value::Global(id, base), Value::Bits(n))
                    if op == Binary::Add && ty(dst) == ValueType::WORD =>
                {
                    let offset = base.checked_add(usize::try_from(n).ok()?)?;
                    if offset > p.objects[id].data.len() || offset > usize::from(u16::MAX) {
                        return None;
                    }
                    Value::Global(id, offset)
                }
                _ => return None,
            },
            Inst::WideningMul { lhs, rhs, .. } => {
                Value::Bits(get(lhs)?.bits()? * get(rhs)?.bits()?)
            }
            Inst::Load {
                dst,
                address,
                volatile: false,
            } => {
                let width = usize::from(ty(dst).size);
                match get(address)? {
                    Value::Local(id) if f.locals[id].size == ty(dst).size => locals[id]?,
                    Value::Global(id, offset) => {
                        let o = &p.objects[id];
                        if !o.read_only || !o.relocations.is_empty() {
                            return None;
                        }
                        let mut bytes = [0; 4];
                        bytes[..width].copy_from_slice(o.data.get(offset..offset + width)?);
                        Value::Bits(u32::from_le_bytes(bytes))
                    }
                    _ => return None,
                }
            }
            Inst::Store {
                address,
                src,
                volatile: false,
            } => {
                let value = get(src)?;
                match get(address)? {
                    Value::Local(id) if f.locals[id].size == ty(src).size => {
                        locals[id] = Some(value)
                    }
                    Value::Global(object, offset) => {
                        let o = &p.objects[object];
                        if o.read_only
                            || offset + usize::from(ty(src).size) > o.data.len()
                            || writes.len() == STORE_LIMIT
                        {
                            return None;
                        }
                        writes.push(Write {
                            object,
                            offset,
                            ty: ty(src),
                            bits: value.bits()?,
                        });
                    }
                    _ => return None,
                }
                at += 1;
                continue;
            }
            Inst::Label(_) => {
                at += 1;
                continue;
            }
            Inst::Branch { .. } | Inst::Jump(_) => {
                let edge = match *inst {
                    Inst::Branch { condition, .. } => usize::from(get(condition)?.bits()? == 0),
                    _ => 0,
                };
                let target = edges[at][edge];
                looped |= target <= at;
                at = target;
                continue;
            }
            Inst::Return(None) => {
                return (looped && !writes.is_empty()).then_some(writes);
            }
            // No contract elision, device access, calls or unmodelled effects.
            _ => return None,
        };
        values[destination(inst)?] = Some(result);
        at += 1;
    }
    None
}

fn value(f: &mut Function, ty: ValueType, emit: impl FnOnce(ValueId) -> Inst) -> ValueId {
    let dst = f.values.len();
    f.values.push(ty);
    f.instructions.push(emit(dst));
    dst
}

fn publish(f: &mut Function, objects: &[Object], write: Write) {
    let base = value(f, ValueType::WORD, |dst| Inst::Address {
        dst,
        address: Address::Global(objects[write.object].name.clone()),
    });
    let address = if write.offset == 0 {
        base
    } else {
        let offset = value(f, ValueType::WORD, |dst| Inst::Const {
            dst,
            value: write.offset as u32,
        });
        value(f, ValueType::WORD, |dst| Inst::Binary {
            dst,
            op: Binary::Add,
            lhs: base,
            rhs: offset,
        })
    };
    let src = value(f, write.ty, |dst| Inst::Const {
        dst,
        value: write.bits,
    });
    f.instructions.push(Inst::Store {
        address,
        src,
        volatile: false,
    });
}

/// Do not infer a constant from a reaching definition beyond a label,
/// an intervening effect or a caller temporary whose address was taken.
fn literals(
    caller: &Function,
    at: usize,
    args: &[ValueId],
    escaped: &HashSet<ValueId>,
) -> Option<Vec<u32>> {
    let before = &caller.instructions[..at];
    args.iter()
        .map(|&arg| {
            if escaped.contains(&arg) {
                return None;
            }
            before
                .iter()
                .rev()
                .take_while(|inst| matches!(inst, Inst::Const { .. }))
                .find_map(|i| match i {
                    Inst::Const { dst, value } if *dst == arg => {
                        Some(*value & mask(caller.values[arg]))
                    }
                    _ => None,
                })
        })
        .collect()
}

pub(crate) fn specialize(
    program: &mut Program,
    profile: &Profile,
    exposed: &std::collections::BTreeSet<&String>,
) -> bool {
    let mut plans = vec![];
    let mut budget = PROGRAM_LIMIT;
    for (id, caller) in program.functions.iter().enumerate() {
        if !profile.protects(&caller.name) {
            continue;
        }
        let escaped = escaped_values(caller);
        for (at, i) in caller.instructions.iter().enumerate() {
            let Inst::Call {
                dst: None,
                function,
                args,
            } = i
            else {
                continue;
            };
            if args.is_empty() || exposed.contains(function) {
                continue;
            }
            let Some(args) = literals(caller, at, args, &escaped) else {
                continue;
            };
            let Some(f) = program.functions.iter().find(|f| f.name == *function) else {
                continue;
            };
            if let Some(writes) = evaluate(program, f, &args) {
                if writes.len() <= budget {
                    budget -= writes.len();
                    plans.push((id, at, writes));
                }
            }
        }
    }
    let changed = !plans.is_empty();
    // Apply in reverse so earlier instruction indices remain valid.
    for (id, at, writes) in plans.into_iter().rev() {
        let caller = &mut program.functions[id];
        let rest = caller.instructions.split_off(at + 1);
        caller.instructions.pop();
        for write in writes {
            publish(caller, &program.objects, write);
        }
        caller.instructions.extend(rest);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "#include <stdint.h>
        const uint8_t palette[4] = { 2, 80, 9, 128 };
        uint8_t colors[8], runtime;
        void paint(uint8_t n) {
            uint8_t i;
            for (i = 0; i < n; ++i) colors[7-i] = palette[i];
        }
        void draw(void) { paint(4); paint(runtime); }";

    fn compile(source: &str) -> Program {
        crate::c99::compile(source, &[], &["draw".into()], true).unwrap()
    }

    #[test]
    fn only_the_closed_hot_call_expands_and_all_effects_are_kept_in_order() {
        let mut p = compile(SOURCE);
        let exposed = Default::default();
        assert!(!specialize(&mut p, &Profile::default(), &exposed));
        let hot = Profile::train([("draw", 100)]);
        let name = "paint".to_string();
        assert!(!specialize(&mut p, &hot, &[&name].into_iter().collect()));
        assert!(specialize(&mut p, &hot, &exposed));
        verify(&p).unwrap();
        let caller = p.functions.iter().find(|f| f.name == "draw").unwrap();
        assert_eq!(
            caller
                .instructions
                .iter()
                .filter(|i| matches!(i, Inst::Call { .. }))
                .count(),
            1
        );
        let result = evaluate(
            &p,
            p.functions.iter().find(|f| f.name == "paint").unwrap(),
            &[4],
        )
        .unwrap();
        assert_eq!(
            result
                .into_iter()
                .map(|w| (w.offset, w.bits))
                .collect::<Vec<_>>(),
            [(7, 2), (6, 80), (5, 9), (4, 128)]
        );
    }

    #[test]
    fn bailouts_leave_no_partial_effects() {
        for source in [
            SOURCE.replace("const uint8_t palette", "uint8_t palette"),
            SOURCE.replace("uint8_t colors", "volatile uint8_t colors"),
            SOURCE.replace("palette[i]", "palette[i+1]"),
            SOURCE.replace("colors[7-i]", "colors[5+i]"),
            SOURCE.replace("paint(4)", "paint(runtime)"),
            SOURCE.replace("palette[i]", "i < 2u ? palette[i] : runtime"),
            SOURCE
                .replace("i < n", "i != n")
                .replace("++i", "i += 2")
                .replace("paint(4)", "paint(3)"),
        ] {
            let mut p = compile(&source);
            let old = p.clone();
            assert!(
                !specialize(
                    &mut p,
                    &Profile::train([("draw", 100)]),
                    &Default::default()
                ),
                "{source}"
            );
            assert_eq!(p, old);
        }
    }
}
