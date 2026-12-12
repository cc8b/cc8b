//! Bounded memory idioms, recognized from typed effects rather than C names.
//! The first idiom is a forward byte fill with a private unsigned countdown.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Expr {
    Local(LocalId),
    Address(LocalId),
    Constant(u32),
    Input(ValueId),
    Offset(LocalId, i32),
    Nonzero(LocalId),
}

struct Symbols<'a> {
    function: &'a Function,
    values: Vec<Option<Expr>>,
    locals: Vec<Option<Expr>>,
    writes: Vec<(LocalId, Expr)>,
    store: Option<(Expr, Expr)>,
}
impl<'a> Symbols<'a> {
    fn new(function: &'a Function, changed: &HashSet<ValueId>) -> Self {
        let escaped = escaped_values(function);
        let mut count = vec![0; function.values.len()];
        for inst in &function.instructions {
            if let Some(dst) = destination(inst) {
                count[dst] += 1;
            }
        }
        let mut values = vec![None; function.values.len()];
        for (id, value) in values.iter_mut().enumerate() {
            if !changed.contains(&id) && !escaped.contains(&id) {
                *value = Some(Expr::Input(id));
            }
        }
        // A unique constant/address definition denotes the same value every
        // time it executes, even if its instruction sits outside this region.
        for inst in &function.instructions {
            if let Some(dst) = destination(inst) {
                if count[dst] != 1 || escaped.contains(&dst) {
                    continue;
                }
                match inst {
                    Inst::Const { value, .. } => values[dst] = Some(Expr::Constant(*value)),
                    Inst::Address {
                        address: Address::Local(id),
                        ..
                    } => values[dst] = Some(Expr::Address(*id)),
                    _ => {}
                }
            }
        }
        Self {
            function,
            values,
            locals: vec![None; function.locals.len()],
            writes: vec![],
            store: None,
        }
    }
    fn get(&self, id: ValueId) -> Option<Expr> {
        self.values[id].clone()
    }
    fn step(&mut self, inst: &Inst, stores: bool) -> Option<()> {
        let types = &self.function.values;
        let expression = match inst {
            Inst::Const { value, .. } => Some(Expr::Constant(*value)),
            Inst::Address {
                address: Address::Local(id),
                ..
            } => Some(Expr::Address(*id)),
            Inst::Copy { src, .. } => self.get(*src),
            Inst::Cast { dst, src, boolean } => {
                let source = self.get(*src)?;
                if *boolean {
                    match source {
                        Expr::Local(id) | Expr::Nonzero(id) => Some(Expr::Nonzero(id)),
                        _ => None,
                    }
                } else if types[*dst] == types[*src] {
                    Some(source)
                } else {
                    // Ordinary promotions of unsigned byte counters and their
                    // eventual truncating assignment preserve this recurrence.
                    match source {
                        Expr::Local(id) | Expr::Offset(id, _)
                            if self.function.locals[id].size <= types[*dst].size =>
                        {
                            Some(source)
                        }
                        Expr::Constant(n) => Some(Expr::Constant(n & mask(types[*dst]))),
                        _ => None,
                    }
                }
            }
            Inst::Load {
                dst,
                address,
                volatile: false,
            } => {
                let Expr::Address(local) = self.get(*address)? else {
                    return None;
                };
                if types[*dst].signed || self.function.locals[local].size != types[*dst].size {
                    return None;
                }
                Some(self.locals[local].clone().unwrap_or(Expr::Local(local)))
            }
            Inst::Binary { op, lhs, rhs, .. } => {
                let a = self.get(*lhs)?;
                let b = self.get(*rhs)?;
                match (op, a, b) {
                    (Binary::Add, Expr::Local(id), Expr::Constant(1))
                    | (Binary::Add, Expr::Constant(1), Expr::Local(id)) => {
                        Some(Expr::Offset(id, 1))
                    }
                    (Binary::Sub, Expr::Local(id), Expr::Constant(1)) => Some(Expr::Offset(id, -1)),
                    (Binary::Ne, Expr::Local(id), Expr::Constant(0))
                    | (Binary::Ne, Expr::Constant(0), Expr::Local(id)) => Some(Expr::Nonzero(id)),
                    _ => None,
                }
            }
            Inst::Store {
                address,
                src,
                volatile: false,
            } if stores => {
                let address = self.get(*address)?;
                let value = self.get(*src)?;
                if let Expr::Address(local) = address {
                    if self.function.locals[local].size != types[*src].size {
                        return None;
                    }
                    self.locals[local] = Some(value.clone());
                    self.writes.push((local, value));
                } else {
                    if types[*src] != ValueType::BYTE || self.store.is_some() {
                        return None;
                    }
                    self.store = Some((address, value));
                }
                return Some(());
            }
            Inst::Label(_) => return Some(()),
            _ => None,
        }?;
        self.values[destination(inst)?] = Some(expression);
        Some(())
    }
}

struct FillLoop {
    body: usize,
    end: usize,
    exit: Label,
    label: Label,
    pointer: LocalId,
    count: LocalId,
    value: Expr,
    write_back: bool,
}
fn recognize(function: &Function, head: usize) -> Option<FillLoop> {
    let Inst::Label(header) = function.instructions[head] else {
        return None;
    };
    let branch = (head + 1..function.instructions.len().min(head + 17))
        .find(|&i| matches!(function.instructions[i], Inst::Branch { .. }))?;
    let Inst::Branch { condition, yes, no } = function.instructions[branch] else {
        unreachable!()
    };
    let body = branch + 1;
    if !matches!(function.instructions.get(body), Some(Inst::Label(l)) if *l == yes) {
        return None;
    }
    let end = (body + 1..function.instructions.len().min(body + 65))
        .find(|&i| matches!(function.instructions[i], Inst::Jump(_)))?;
    if !matches!(function.instructions[end], Inst::Jump(l) if l == header) {
        return None;
    }
    if function.instructions[head..=end]
        .iter()
        .any(|inst| matches!(inst, Inst::Label(l) if *l == no))
    {
        return None;
    }
    let changed: HashSet<_> = function.instructions[head..=end]
        .iter()
        .filter_map(destination)
        .collect();
    let body_defined: HashSet<_> = function.instructions[body..=end]
        .iter()
        .filter_map(destination)
        .collect();
    let header_observed: HashSet<_> = function.instructions[head + 1..branch]
        .iter()
        .filter(|inst| !matches!(inst, Inst::Const { .. } | Inst::Address { .. }))
        .filter_map(destination)
        .collect();
    let labels: HashSet<_> = function.instructions[body..=end]
        .iter()
        .filter_map(|inst| {
            if let Inst::Label(l) = inst {
                Some(*l)
            } else {
                None
            }
        })
        .collect();
    // Never remove a temporary whose final iteration value is read later, or
    // a body label that has an independent entry edge. Local live-outs below
    // are explicitly written back instead of being assumed dead.
    for (index, inst) in function.instructions.iter().enumerate() {
        if !(head..=end).contains(&index)
            && uses(inst)
                .iter()
                .any(|v| body_defined.contains(v) || header_observed.contains(v))
        {
            return None;
        }
        if !(head..=end).contains(&index) {
            let targets = match inst {
                Inst::Jump(l) => vec![*l],
                Inst::Branch { yes, no, .. } => vec![*yes, *no],
                _ => vec![],
            };
            if targets.iter().any(|l| labels.contains(l)) {
                return None;
            }
        }
    }
    let escaped_values = escaped_values(function);
    if body_defined
        .iter()
        .chain(&header_observed)
        .any(|id| escaped_values.contains(id))
    {
        return None;
    }
    let (escaped, _) = escaping_locals(function);
    let mut symbolic = Symbols::new(function, &changed);
    for inst in &function.instructions[head + 1..branch] {
        symbolic.step(inst, false)?;
    }
    let count = match symbolic.get(condition)? {
        Expr::Local(id) | Expr::Nonzero(id) => id,
        _ => return None,
    };
    if !matches!(function.locals[count].size, 1 | 2) || escaped.contains(&count) {
        return None;
    }
    for inst in &function.instructions[body + 1..end] {
        symbolic.step(inst, true)?;
    }
    let (Expr::Local(pointer), value) = symbolic.store? else {
        return None;
    };
    if pointer == count || function.locals[pointer].size != 2 || escaped.contains(&pointer) {
        return None;
    }
    if symbolic.writes.len() != 2
        || !symbolic
            .writes
            .contains(&(pointer, Expr::Offset(pointer, 1)))
        || !symbolic.writes.contains(&(count, Expr::Offset(count, -1)))
    {
        return None;
    }
    match &value {
        Expr::Local(local)
            if *local != pointer
                && *local != count
                && !escaped.contains(local)
                && function.locals[*local].size == 1 => {}
        Expr::Input(id)
            if function.values[*id] == ValueType::BYTE
                && !changed.contains(id)
                && !escaped_values.contains(id) => {}
        Expr::Constant(n) if *n <= 255 => {}
        _ => return None,
    }
    // A void-return exit cannot observe private pointer/count locals again.
    // Retain their final assignments for every other exit shape, including
    // returning the pointer or count and joining later control flow.
    let exit_position = function
        .instructions
        .iter()
        .position(|inst| matches!(inst, Inst::Label(l) if *l == no))?;
    let write_back = !matches!(
        function.instructions.get(exit_position + 1),
        Some(Inst::Return(None))
    );
    Some(FillLoop {
        body,
        end,
        exit: no,
        label: yes,
        pointer,
        count,
        value,
        write_back,
    })
}
fn value(function: &mut Function, ty: ValueType) -> ValueId {
    let id = function.values.len();
    function.values.push(ty);
    id
}
fn load_local(function: &mut Function, code: &mut Vec<Inst>, local: LocalId) -> (ValueId, ValueId) {
    let address = value(function, ValueType::WORD);
    let ty = ValueType {
        size: function.locals[local].size,
        signed: false,
    };
    let loaded = value(function, ty);
    code.push(Inst::Address {
        dst: address,
        address: Address::Local(local),
    });
    code.push(Inst::Load {
        dst: loaded,
        address,
        volatile: false,
    });
    (address, loaded)
}
pub(super) fn optimize(function: &mut Function) -> bool {
    let mut changed = false;
    let mut head = 0;
    while head < function.instructions.len() {
        let Some(plan) = recognize(function, head) else {
            head += 1;
            continue;
        };
        let mut code = vec![Inst::Label(plan.label)];
        let (pointer_address, pointer) = load_local(function, &mut code, plan.pointer);
        let (count_address, count) = load_local(function, &mut code, plan.count);
        let word_count = if function.values[count] == ValueType::WORD {
            count
        } else {
            let cast = value(function, ValueType::WORD);
            code.push(Inst::Cast {
                dst: cast,
                src: count,
                boolean: false,
            });
            cast
        };
        let fill = match plan.value {
            Expr::Local(local) => load_local(function, &mut code, local).1,
            Expr::Input(id) => id,
            Expr::Constant(n) => {
                let id = value(function, ValueType::BYTE);
                code.push(Inst::Const { dst: id, value: n });
                id
            }
            _ => unreachable!(),
        };
        code.push(Inst::Fill {
            address: pointer,
            value: fill,
            count: word_count,
        });
        if plan.write_back {
            let end_pointer = value(function, ValueType::WORD);
            code.push(Inst::Binary {
                dst: end_pointer,
                op: Binary::Add,
                lhs: pointer,
                rhs: word_count,
            });
            code.push(Inst::Store {
                address: pointer_address,
                src: end_pointer,
                volatile: false,
            });
            let zero = value(function, function.values[count]);
            code.push(Inst::Const {
                dst: zero,
                value: 0,
            });
            code.push(Inst::Store {
                address: count_address,
                src: zero,
                volatile: false,
            });
        }
        code.push(Inst::Jump(plan.exit));
        function.instructions.splice(plan.body..=plan.end, code);
        changed = true;
        head = plan.body + 1;
    }
    changed
}
