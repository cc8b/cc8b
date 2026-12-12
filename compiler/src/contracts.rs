//! Bounded contract verification and shared scalar facts. Unknown assumptions
//! are trusted; proving them is optional. Debug guards precede their Refine
//! snapshots, so a new fact can never discharge its own check.
use crate::cfg::{self, Body, CompareOp, ContractKind, Inst, Terminator, ValueConstraint as Facts};
use crate::ir::{self, BinOp, InstKind, Program, Type};
use crate::Diagnostic;

/// Every bit above the highest possible set bit is zero. Derive this from the
/// numerical upper bound as well as stored bit facts: a Refine interval such
/// as 0..15 need not explicitly carry its twelve leading zero bits.
fn leading_zero_bits(maximum: u16) -> u16 {
    let bits = u16::BITS - maximum.leading_zeros();
    !((1u32 << bits) - 1) as u16
}
fn zero_bits(facts: &Facts) -> u16 {
    facts.known_zero | leading_zero_bits(facts.max_bound())
}
fn interval(ty: Type, lo: u16, hi: u16) -> Facts {
    let hi = hi.min(ty.mask());
    Facts {
        intervals: if lo <= hi { vec![(lo, hi)] } else { Vec::new() },
        known_zero: leading_zero_bits(hi),
        ..Facts::full(ty)
    }
}
fn join(a: &Facts, b: &Facts, ty: Type) -> Facts {
    if a.intervals.is_empty() {
        return b.clone();
    }
    if b.intervals.is_empty() {
        return a.clone();
    }
    Facts {
        intervals: vec![(
            a.min_bound().min(b.min_bound()),
            a.max_bound().max(b.max_bound()),
        )],
        known_zero: (a.known_zero & b.known_zero) | !ty.mask(),
        known_one: a.known_one & b.known_one,
    }
}
fn cast(a: &Facts, from: Type, to: Type) -> Facts {
    if from.bits() <= to.bits() || a.max_bound() <= to.mask() {
        return a.clone();
    }
    Facts {
        known_zero: (a.known_zero & to.mask()) | !to.mask(),
        known_one: a.known_one & to.mask(),
        ..Facts::full(to)
    }
}
fn numeric_limits(a: &Facts, ty: Type) -> Option<(i32, i32)> {
    let mut min = i32::MAX;
    let mut max = i32::MIN;
    for &(lo, hi) in &a.intervals {
        let lo = lo.max(a.known_one);
        let hi = hi.min(!a.known_zero);
        if lo > hi {
            continue;
        }
        if ty == Type::I16 {
            if lo < 0x8000 {
                min = min.min(i32::from(lo));
                max = max.max(i32::from(hi.min(32767)));
            }
            if hi >= 0x8000 {
                min = min.min(i32::from(lo.max(32768)) - 65536);
                max = max.max(i32::from(hi) - 65536);
            }
        } else {
            min = min.min(i32::from(lo));
            max = max.max(i32::from(hi));
        }
    }
    (min <= max).then_some((min, max))
}
fn compare(op: CompareOp, ty: Type, a: &Facts, b: &Facts) -> Option<bool> {
    if let (Some(a), Some(b)) = (a.exact(), b.exact()) {
        return Some(cfg::compare(op, ty, a, b) != 0);
    }
    let (amin, amax) = numeric_limits(a, ty)?;
    let (bmin, bmax) = numeric_limits(b, ty)?;
    let unequal = amax < bmin
        || bmax < amin
        || a.known_one & b.known_zero != 0
        || b.known_one & a.known_zero != 0;
    match op {
        CompareOp::Eq if unequal => Some(false),
        CompareOp::Ne if unequal => Some(true),
        CompareOp::Lt if amax < bmin => Some(true),
        CompareOp::Lt if amin >= bmax => Some(false),
        CompareOp::Le if amax <= bmin => Some(true),
        CompareOp::Le if amin > bmax => Some(false),
        CompareOp::Gt => compare(CompareOp::Lt, ty, b, a),
        CompareOp::Ge => compare(CompareOp::Le, ty, b, a),
        _ => None,
    }
}
fn binary(op: BinOp, ty: Type, a: &Facts, b: &Facts) -> Facts {
    if a.intervals.is_empty()
        || b.intervals.is_empty()
        || a.min_bound() > a.max_bound()
        || b.min_bound() > b.max_bound()
    {
        return Facts {
            intervals: Vec::new(),
            ..Facts::full(ty)
        };
    }
    if let (Some(a), Some(b)) = (a.exact(), b.exact()) {
        return ir::eval_binary(op, ty, a, b)
            .map_or_else(|_| Facts::full(ty), |v| Facts::singleton(v, ty));
    }
    let mask = ty.mask();
    let upper = u32::from(a.max_bound());
    let other = u32::from(b.max_bound());
    let a_zero = zero_bits(a);
    let b_zero = zero_bits(b);
    match op {
        BinOp::And => Facts {
            known_zero: a_zero | b_zero,
            known_one: a.known_one & b.known_one,
            ..interval(ty, 0, a.max_bound().min(b.max_bound()))
        },
        BinOp::Or => Facts {
            known_zero: a_zero & b_zero,
            known_one: a.known_one | b.known_one,
            ..Facts::full(ty)
        },
        BinOp::Xor => Facts {
            known_zero: (a_zero & b_zero) | (a.known_one & b.known_one),
            known_one: (a.known_one & b_zero) | (b.known_one & a_zero),
            ..Facts::full(ty)
        },
        BinOp::Add if upper + other <= u32::from(mask) => interval(ty, 0, (upper + other) as u16),
        // Unsigned bit-pattern subtraction is monotone only without borrow.
        // If borrow is possible, a small negative result has a large 16-bit
        // pattern; retain the full domain instead of inventing a byte bound.
        BinOp::Sub if a.min_bound() >= b.max_bound() => interval(
            ty,
            a.min_bound() - b.max_bound(),
            a.max_bound() - b.min_bound(),
        ),
        BinOp::Mul if upper * other <= u32::from(mask) => interval(ty, 0, (upper * other) as u16),
        // Without wrap, shifting an unsigned bit-pattern grows monotonically
        // with both operands. A maximum count therefore also bounds variable
        // shifts. Negative signed counts have large patterns and fail this
        // guard; a possible width-sized count or overflow keeps full facts.
        BinOp::Shl => Some(b.max_bound())
            .filter(|&n| n < u16::from(ty.bits()))
            .and_then(|n| upper.checked_shl(n.into()))
            .filter(|&v| v <= u32::from(mask))
            .map_or_else(|| Facts::full(ty), |v| interval(ty, 0, v as u16)),
        BinOp::Shr if ty != Type::I16 || a.max_bound() < 32768 => {
            let n = b.exact().filter(|&n| n < u16::from(ty.bits())).unwrap_or(0);
            interval(ty, 0, a.max_bound() >> n)
        }
        _ => Facts::full(ty),
    }
}

/// All facts start at type maxima, so stopping early remains conservative.
/// The fixed64-pass budget deliberately gives up precision on difficult loops
/// or large graphs instead of demanding an expensive proof search.
pub fn value_facts(body: &Body, arrays: &[ir::Array]) -> Vec<Facts> {
    let constants = crate::pipeline::constant_facts(body, arrays);
    let mut values: Vec<_> = body
        .value_types
        .iter()
        .enumerate()
        .map(|(i, &ty)| constants[i].map_or_else(|| Facts::full(ty), |v| Facts::singleton(v, ty)))
        .collect();
    let full_locals: Vec<_> = body.locals.iter().map(|l| Facts::full(l.ty)).collect();
    let mut outgoing = vec![full_locals.clone(); body.blocks.len()];
    let mut predecessors = vec![Vec::new(); body.blocks.len()];
    for (id, block) in body.blocks.iter().enumerate() {
        for target in block.terminator.successors() {
            predecessors[target].push(id);
        }
    }
    for _ in 0..64 {
        let mut changed = false;
        let mut live = vec![false; body.blocks.len()];
        let mut pending = vec![body.entry];
        while let Some(id) = pending.pop() {
            if live[id] {
                continue;
            }
            live[id] = true;
            match body.blocks[id].terminator {
                Terminator::Branch {
                    condition,
                    then_block,
                    else_block,
                } => match truth(&values[condition]) {
                    Some(true) => pending.push(then_block),
                    Some(false) => pending.push(else_block),
                    None => {
                        pending.push(then_block);
                        pending.push(else_block);
                    }
                },
                _ => pending.extend(body.blocks[id].terminator.successors()),
            }
        }
        for (id, block) in body.blocks.iter().enumerate() {
            if !live[id] {
                continue;
            }
            let incoming_edges: Vec<_> = predecessors[id]
                .iter()
                .copied()
                .filter(|&p| {
                    live[p]
                        && match body.blocks[p].terminator {
                            Terminator::Branch {
                                condition,
                                then_block,
                                else_block,
                            } => truth(&values[condition])
                                .is_none_or(|v| id == if v { then_block } else { else_block }),
                            _ => true,
                        }
                })
                .collect();
            let mut locals = if id == body.entry || incoming_edges.is_empty() {
                full_locals.clone()
            } else {
                let mut incoming = outgoing[incoming_edges[0]].clone();
                for &p in &incoming_edges[1..] {
                    for (i, fact) in incoming.iter_mut().enumerate() {
                        *fact = join(fact, &outgoing[p][i], body.locals[i].ty);
                    }
                }
                incoming
            };
            for inst in &block.instructions {
                if let Inst::Store { local, value, .. } = inst {
                    locals[*local] = values[*value].clone();
                    continue;
                }
                let Some(dest) = inst.dest() else { continue };
                let ty = body.value_types[dest];
                let next = match inst {
                    Inst::Value(v) => match v.kind {
                        InstKind::Const(value) => Facts::singleton(value, ty),
                        InstKind::Cast(source) => {
                            cast(&values[source], body.value_types[source], ty)
                        }
                        InstKind::Unary { op, value } => values[value]
                            .exact()
                            .and_then(|v| ir::eval_unary(op, ty, v).ok())
                            .map_or_else(|| Facts::full(ty), |v| Facts::singleton(v, ty)),
                        InstKind::Binary { op, lhs, rhs } => {
                            binary(op, ty, &values[lhs], &values[rhs])
                        }
                        _ => Facts::full(ty),
                    },
                    Inst::Load { local, .. } => locals[*local].clone(),
                    Inst::Refine {
                        value, constraint, ..
                    } => values[*value].intersect(constraint),
                    Inst::Compare {
                        op,
                        operand_type,
                        lhs,
                        rhs,
                        ..
                    } => compare(*op, *operand_type, &values[*lhs], &values[*rhs]).map_or_else(
                        || interval(ty, 0, 1),
                        |v| Facts::singleton(u16::from(v), ty),
                    ),
                    _ => Facts::full(ty),
                };
                let next = values[dest].intersect(&next);
                if next != values[dest] {
                    values[dest] = next;
                    changed = true;
                }
            }
            if locals != outgoing[id] {
                outgoing[id] = locals;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    values
}

fn truth(fact: &Facts) -> Option<bool> {
    if fact.exact() == Some(0) {
        Some(false)
    } else if fact.min_bound() > 0 {
        Some(true)
    } else {
        None
    }
}

pub fn resolve(program: &mut Program, debug: bool) -> Result<(), Diagnostic> {
    for function in &mut program.functions {
        let Some(body) = &mut function.cfg else {
            continue;
        };
        if !body
            .blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .any(|i| matches!(i, Inst::Contract { .. }))
        {
            continue;
        }
        let facts = value_facts(body, &program.arrays);
        for block in &mut body.blocks {
            if let Terminator::Branch {
                condition,
                then_block,
                else_block,
            } = block.terminator
            {
                if let Some(value) = truth(&facts[condition]) {
                    block.terminator =
                        Terminator::Jump(if value { then_block } else { else_block });
                }
            }
        }
        let reachable = body.reachable();
        for (id, block) in body.blocks.iter_mut().enumerate() {
            let mut instructions = Vec::new();
            for inst in std::mem::take(&mut block.instructions) {
                if let Inst::Contract {
                    condition,
                    kind,
                    site,
                    span,
                } = inst
                {
                    if !reachable[id] {
                        continue;
                    }
                    match truth(&facts[condition]) {
                        Some(false) if kind != ContractKind::Assert => {
                            return Err(Diagnostic::new(
                                format!("contract site {site} is provably false"),
                                span,
                            ))
                        }
                        Some(true) => {}
                        None if kind == ContractKind::Prove => {
                            return Err(Diagnostic::new(
                                format!(
                                "could not prove contract site {site} within the bounded analysis"
                            ),
                                span,
                            ))
                        }
                        // Keep explicit assertions even in release builds. A
                        // statically false assertion still reports its site.
                        _ if kind == ContractKind::Assert || debug => {
                            instructions.push(Inst::Assert {
                                condition,
                                site,
                                span,
                            })
                        }
                        _ => {}
                    }
                } else {
                    instructions.push(inst)
                }
            }
            block.instructions = instructions;
        }
        // A refinement already implied by its source adds no information.
        // Remove that identity before allocation, so proved annotations do not
        // introduce copies into otherwise identical generated code.
        let mut aliases: Vec<_> = (0..body.value_types.len()).collect();
        for inst in body.blocks.iter().flat_map(|b| &b.instructions) {
            if let Inst::Refine {
                dest,
                value,
                constraint,
                ..
            } = inst
            {
                if facts[*value].intersect(constraint) == facts[*value] {
                    aliases[*dest] = *value;
                }
            }
        }
        let mut roots = aliases.clone();
        for root in &mut roots {
            let mut remaining = aliases.len();
            while aliases[*root] != *root && remaining != 0 {
                *root = aliases[*root];
                remaining -= 1;
            }
        }
        let locals: Vec<_> = (0..body.locals.len()).collect();
        let blocks: Vec<_> = (0..body.blocks.len()).collect();
        for block in &mut body.blocks {
            block
                .instructions
                .retain(|inst| inst.dest().is_none_or(|dest| aliases[dest] == dest));
            for inst in &mut block.instructions {
                *inst = inst.remap(&roots, &locals);
            }
            block.terminator = block.terminator.remap(&roots, &blocks);
        }
        crate::pipeline::prune_body(body);
    }
    Ok(())
}

/// Public source instrumentation preserves original function/data declarations.
/// The frontend emits typed scalar predicates rather than host-int guesses.
pub fn checked_c(source: &str) -> Result<String, Diagnostic> {
    crate::parser::checked_c(source)
}

#[cfg(test)]
mod domain_tests;
#[cfg(test)]
mod tests;
