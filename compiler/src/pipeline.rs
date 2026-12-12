//! Interprocedural preparation and conservative control-flow optimization.
//! Calls are inlined before native lowering in this initial no-call-frame ABI.
//! Only reachable exported roots survive; no unused runtime library is linked.
use crate::cfg::{self, Block, Body, FormatPart, Inst, Local, Terminator};
use crate::ir::{self, Function, InstKind, Instruction, Program, Type};
use crate::{Diagnostic, Span};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod copy_tests;

const INLINE_LIMIT: usize = 16_384;
const INLINE_DEPTH: usize = 32;

/// None: main if present, otherwise all functions. Some(empty): all functions.
/// Explicit names describe exports/interrupt callbacks visible to the platform.
pub fn prepare(
    program: &mut Program,
    optimize: bool,
    requested: Option<&[String]>,
) -> Result<(), Diagnostic> {
    let roots: Vec<String> = match requested {
        Some(names) if !names.is_empty() => names.to_vec(),
        None if program.functions.iter().any(|f| f.name == "main") => vec!["main".into()],
        _ => program.functions.iter().map(|f| f.name.clone()).collect(),
    };
    for name in &roots {
        if !program.functions.iter().any(|f| f.name == *name) {
            return Err(Diagnostic::new(
                format!("unknown entry point '{name}'"),
                Span::default(),
            ));
        }
    }
    // Detached blocks after return/break are syntax-checked by the frontend but
    // cannot execute. Remove them even when optimization is disabled, so they
    // cannot leave unresolved calls or require unused runtime support.
    for function in &mut program.functions {
        if let Some(body) = &mut function.cfg {
            remove_unreachable(body);
            compact_values(body);
        }
    }
    if optimize {
        for function in &mut program.functions {
            if let Some(body) = &mut function.cfg {
                optimize_body_with_arrays(body, &program.arrays);
            }
        }
    }
    shake(program, &roots);
    let original = program.clone();
    let mut cache = HashMap::new();
    let mut result = Vec::new();
    // Export order follows source order, independent of hash iteration or CLI
    // root ordering. Calls can reference later definitions.
    for f in &original.functions {
        if roots.contains(&f.name) {
            result.push(expand(
                &f.name,
                &original,
                &mut cache,
                &mut Vec::new(),
                optimize,
            )?);
        }
    }
    program.functions = result;
    for function in &mut program.functions {
        if let Some(body) = &mut function.cfg {
            if optimize {
                optimize_body_with_arrays(body, &program.arrays);
            }
            specialize_output(body)?;
            if optimize {
                optimize_body_with_arrays(body, &program.arrays);
            }
            compact_values(body);
            flatten(function);
        }
    }
    // Inlining removes call edges. Keeping only the requested roots is the
    // second reachability pass; helper definitions need not remain as dead code.
    shake(program, &roots);
    Ok(())
}

fn calls(function: &Function) -> Vec<(String, Span)> {
    let Some(body) = &function.cfg else {
        return vec![];
    };
    let live = body.reachable();
    body.blocks
        .iter()
        .enumerate()
        .filter(|(i, _)| live[*i])
        .flat_map(|(_, b)| b.instructions.iter())
        .filter_map(|i| match i {
            Inst::Call { callee, span, .. } => Some((callee.clone(), *span)),
            _ => None,
        })
        .collect()
}
fn shake(program: &mut Program, roots: &[String]) {
    let mut live = HashSet::new();
    let mut work = roots.to_vec();
    while let Some(name) = work.pop() {
        if !live.insert(name.clone()) {
            continue;
        }
        if let Some(f) = program.functions.iter().find(|f| f.name == name) {
            work.extend(calls(f).into_iter().map(|(name, _)| name));
        }
    }
    program.functions.retain(|f| live.contains(&f.name));
    shake_arrays(program);
}

/// Object addresses do not escape in this subset. Only references in surviving
/// functions keep an object in the linked program; unused ordinary reads have
/// already been removed while their index-expression effects remain explicit.
pub(crate) fn shake_arrays(program: &mut Program) {
    let live: HashSet<_> = program
        .functions
        .iter()
        .filter_map(|f| f.cfg.as_ref())
        .flat_map(|body| &body.blocks)
        .flat_map(|block| &block.instructions)
        .filter_map(|inst| match inst {
            Inst::ArrayLoad { array, .. } | Inst::ArrayStore { array, .. } => Some(array.clone()),
            _ => None,
        })
        .collect();
    program.arrays.retain(|array| live.contains(&array.name));
}
fn expand(
    name: &str,
    program: &Program,
    cache: &mut HashMap<String, Function>,
    stack: &mut Vec<String>,
    optimize: bool,
) -> Result<Function, Diagnostic> {
    if let Some(f) = cache.get(name) {
        return Ok(f.clone());
    }
    let mut function = program
        .functions
        .iter()
        .find(|f| f.name == name)
        .cloned()
        .ok_or_else(|| Diagnostic::new(format!("undefined function '{name}'"), Span::default()))?;
    if stack.iter().any(|n| n == name) {
        return Err(Diagnostic::new(format!("recursive call to '{name}' requires a call-frame ABI; recursive inlining is not supported"),function.span));
    }
    if stack.len() >= INLINE_DEPTH {
        return Err(Diagnostic::new(
            "inlining exceeds the 32-function depth limit",
            function.span,
        ));
    }
    stack.push(name.to_string());
    let callees = calls(&function);
    for (callee, span) in callees {
        // Earlier inlining can expose a constant table condition and remove
        // this edge. Do not expand a now-dead recursive or oversized helper.
        if !calls(&function).iter().any(|(name, _)| *name == callee) {
            continue;
        }
        let target = expand(&callee, program, cache, stack, optimize).map_err(|mut e| {
            if e.span == Span::default() {
                e.span = span;
            }
            e
        })?;
        if let Some(body) = &mut function.cfg {
            inline_named(body, &callee, &target)?;
            if optimize {
                optimize_body_with_arrays(body, &program.arrays);
            }
        }
    }
    stack.pop();
    cache.insert(name.to_string(), function.clone());
    Ok(function)
}

fn inline_named(body: &mut Body, name: &str, callee: &Function) -> Result<(), Diagnostic> {
    let target = Body::from_function(callee);
    loop {
        let found = body.blocks.iter().enumerate().find_map(|(b, block)| {
            block
                .instructions
                .iter()
                .enumerate()
                .find_map(|(i, inst)| match inst {
                    Inst::Call { callee, .. } if callee == name => Some((b, i)),
                    _ => None,
                })
        });
        let Some((block, index)) = found else {
            break;
        };
        let Inst::Call {
            dest, args, span, ..
        } = body.blocks[block].instructions[index].clone()
        else {
            unreachable!()
        };
        if args.len() != callee.params.len() {
            return Err(Diagnostic::new(
                "inlined call argument count mismatch",
                span,
            ));
        }
        let nodes = body
            .blocks
            .iter()
            .map(|b| b.instructions.len() + 1)
            .sum::<usize>()
            + target
                .blocks
                .iter()
                .map(|b| b.instructions.len() + 1)
                .sum::<usize>();
        if nodes > INLINE_LIMIT {
            return Err(Diagnostic::new(
                "inlining exceeds the 16384-node budget; out-of-line calls are not implemented",
                span,
            ));
        }
        let values: Vec<_> =
            (body.value_types.len()..body.value_types.len() + target.value_types.len()).collect();
        body.value_types.extend_from_slice(&target.value_types);
        let locals: Vec<_> = (body.locals.len()..body.locals.len() + target.locals.len()).collect();
        body.locals
            .extend(target.locals.iter().cloned().map(|mut l| {
                l.name = format!("{name}.{}", l.name);
                l
            }));
        let result_slot = body.locals.len();
        body.locals.push(Local {
            name: format!("{name}.result"),
            ty: callee.return_type,
        });
        let continuation = body.blocks.len();
        let tail = body.blocks[block].instructions.split_off(index + 1);
        body.blocks[block].instructions.pop();
        let terminator =
            std::mem::replace(&mut body.blocks[block].terminator, Terminator::Unreachable);
        let mut instructions = vec![Inst::Load {
            dest,
            local: result_slot,
            span,
        }];
        instructions.extend(tail);
        body.blocks.push(Block {
            instructions,
            terminator,
        });
        let blocks: Vec<_> = (body.blocks.len()..body.blocks.len() + target.blocks.len()).collect();
        body.blocks[block].terminator = Terminator::Jump(blocks[target.entry]);
        for original in &target.blocks {
            let mut instructions = Vec::new();
            for inst in &original.instructions {
                instructions.push(match inst {
                    Inst::Value(Instruction {
                        dest,
                        ty,
                        kind: InstKind::Param(parameter),
                        span,
                    }) => Inst::Value(Instruction {
                        dest: values[*dest],
                        ty: *ty,
                        kind: InstKind::Cast(args[*parameter]),
                        span: *span,
                    }),
                    _ => inst.remap(&values, &locals),
                });
            }
            let terminator = match original.terminator {
                Terminator::Return(value) => {
                    instructions.push(Inst::Store {
                        local: result_slot,
                        value: values[value],
                        span,
                    });
                    Terminator::Jump(continuation)
                }
                _ => original.terminator.remap(&values, &blocks),
            };
            body.blocks.push(Block {
                instructions,
                terminator,
            });
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fact {
    Unknown,
    Constant(u16),
    Varying,
}
fn join(a: Fact, b: Fact) -> Fact {
    match (a, b) {
        (Fact::Unknown, b) => b,
        (a, Fact::Unknown) => a,
        (Fact::Constant(a), Fact::Constant(b)) if a == b => Fact::Constant(a),
        _ => Fact::Varying,
    }
}
fn constant(f: Fact) -> Option<u16> {
    if let Fact::Constant(v) = f {
        Some(v)
    } else {
        None
    }
}
fn fold(
    inst: &Inst,
    facts: &[Fact],
    locals: &[Fact],
    arrays: &[ir::Array],
    types: &[Type],
) -> Fact {
    let unary = |v: usize, op: fn(u16) -> u16| match facts[v] {
        Fact::Constant(v) => Fact::Constant(op(v)),
        f => f,
    };
    match inst {
        Inst::Value(i) => match i.kind {
            InstKind::Param(_) => Fact::Varying,
            InstKind::Const(v) => Fact::Constant(v & i.ty.mask()),
            InstKind::Cast(v) => match facts[v] {
                Fact::Constant(v) => Fact::Constant(v & i.ty.mask()),
                f => f,
            },
            InstKind::Unary { op, value } => match facts[value] {
                Fact::Constant(v) => {
                    ir::eval_unary(op, i.ty, v).map_or(Fact::Varying, Fact::Constant)
                }
                f => f,
            },
            InstKind::Binary { op, lhs, rhs } => match (facts[lhs], facts[rhs]) {
                (Fact::Constant(a), Fact::Constant(b)) => {
                    ir::eval_binary(op, i.ty, a, b).map_or(Fact::Varying, Fact::Constant)
                }
                (Fact::Varying, _) | (_, Fact::Varying) => Fact::Varying,
                _ => Fact::Unknown,
            },
        },
        Inst::Load { local, .. } => locals[*local],
        Inst::Refine {
            value, constraint, ..
        } => constraint.exact().map_or(facts[*value], Fact::Constant),
        Inst::Compare {
            op,
            operand_type,
            lhs,
            rhs,
            ..
        } => match (facts[*lhs], facts[*rhs]) {
            (Fact::Constant(a), Fact::Constant(b)) => {
                Fact::Constant(cfg::compare(*op, *operand_type, a, b))
            }
            (Fact::Varying, _) | (_, Fact::Varying) => Fact::Varying,
            _ => Fact::Unknown,
        },
        Inst::ArrayLoad { array, index, .. } => {
            let Some(object) = arrays.iter().find(|a| a.name == *array && a.read_only) else {
                return Fact::Varying;
            };
            match facts[*index] {
                Fact::Constant(value) if !(types[*index] == Type::I16 && (value as i16) < 0) => {
                    object
                        .values
                        .get(value as usize)
                        .copied()
                        .map_or(Fact::Varying, Fact::Constant)
                }
                Fact::Constant(_) => Fact::Varying,
                fact => fact,
            }
        }
        Inst::Call { .. } | Inst::Peek { .. } => Fact::Varying,
        Inst::Store { value, .. } => unary(*value, |v| v),
        _ => Fact::Unknown,
    }
}

/// Sparse conditional constant propagation with executable edges. A loop back
/// edge merges differing values to Varying; it can never retain a first-iteration
/// constant as a false invariant. Unknown is lattice bottom, not numeric zero.
fn analyze(body: &Body, arrays: &[ir::Array]) -> (Vec<Fact>, Vec<bool>) {
    let mut facts = vec![Fact::Unknown; body.value_types.len()];
    let mut incoming: Vec<Option<Vec<Fact>>> = vec![None; body.blocks.len()];
    incoming[body.entry] = Some(vec![Fact::Varying; body.locals.len()]);
    loop {
        let mut changed = false;
        for (index, block) in body.blocks.iter().enumerate() {
            let Some(mut locals) = incoming[index].clone() else {
                continue;
            };
            for inst in &block.instructions {
                let f = fold(inst, &facts, &locals, arrays, &body.value_types);
                if let Some(dest) = inst.dest() {
                    let merged = join(facts[dest], f);
                    changed |= merged != facts[dest];
                    facts[dest] = merged;
                }
                if let Inst::Store { local, value, .. } = inst {
                    locals[*local] = match facts[*value] {
                        Fact::Constant(v) => Fact::Constant(v & body.locals[*local].ty.mask()),
                        f => f,
                    };
                }
            }
            let targets = match block.terminator {
                Terminator::Branch {
                    condition,
                    then_block,
                    else_block,
                } => match facts[condition] {
                    Fact::Constant(0) => vec![else_block],
                    Fact::Constant(_) => vec![then_block],
                    Fact::Unknown => vec![],
                    Fact::Varying => vec![then_block, else_block],
                },
                _ => block.terminator.successors(),
            };
            for target in targets {
                if let Some(prior) = &mut incoming[target] {
                    for (old, new) in prior.iter_mut().zip(&locals) {
                        let merged = join(*old, *new);
                        changed |= merged != *old;
                        *old = merged;
                    }
                } else {
                    incoming[target] = Some(locals.clone());
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    (facts, incoming.iter().map(Option::is_some).collect())
}

pub(crate) fn constant_facts(body: &Body, arrays: &[ir::Array]) -> Vec<Option<u16>> {
    analyze(body, arrays).0.into_iter().map(constant).collect()
}

pub(crate) fn prune_body(body: &mut Body) {
    remove_unreachable(body);
    compact_values(body);
}

fn remove_unreachable(body: &mut Body) {
    let live = body.reachable();
    let mut blocks = vec![0; live.len()];
    let mut next = 0;
    for (i, is_live) in live.iter().enumerate() {
        if *is_live {
            blocks[i] = next;
            next += 1;
        }
    }
    let values: Vec<_> = (0..body.value_types.len()).collect();
    body.blocks = body
        .blocks
        .iter()
        .enumerate()
        .filter(|(i, _)| live[*i])
        .map(|(_, b)| Block {
            instructions: b.instructions.clone(),
            terminator: b.terminator.remap(&values, &blocks),
        })
        .collect();
    body.entry = blocks[body.entry];
}

fn forward_local_values(body: &mut Body) {
    for block in &mut body.blocks {
        let mut locals = vec![None; body.locals.len()];
        for inst in &mut block.instructions {
            match *inst {
                Inst::Store { local, value, .. } => locals[local] = Some(value),
                Inst::Load { dest, local, span } => {
                    if let Some(value) = locals[local] {
                        *inst = Inst::Value(Instruction {
                            dest,
                            ty: body.value_types[dest],
                            kind: InstKind::Cast(value),
                            span,
                        });
                    }
                }
                _ => {}
            }
        }
    }
}

/// Copy propagation for typed SSA identities. Local forwarding deliberately
/// emits Cast nodes to preserve types; equal-type casts need no new value or
/// storage. Resolve the whole graph before remapping because block listing
/// order need not be dominance order. Width/sign/pointer conversions remain.
fn eliminate_identity_casts(body: &mut Body) {
    let mut aliases: Vec<_> = (0..body.value_types.len()).collect();
    for inst in body.blocks.iter().flat_map(|block| &block.instructions) {
        if let Inst::Value(instruction) = inst {
            if let InstKind::Cast(source) = instruction.kind {
                if instruction.ty == body.value_types[source] {
                    aliases[instruction.dest] = source;
                }
            }
        }
    }
    let mut roots = aliases.clone();
    for value in 0..roots.len() {
        let mut root = value;
        let mut remaining = roots.len();
        while roots[root] != root {
            if remaining == 0 {
                // Reachable, verified SSA cannot have a cast cycle. Leave
                // malformed detached IR for verification instead of looping.
                return;
            }
            remaining -= 1;
            root = roots[root];
        }
        let mut current = value;
        while roots[current] != current {
            let next = roots[current];
            roots[current] = root;
            current = next;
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
}

fn eliminate_dead(body: &mut Body) {
    loop {
        let before = body
            .blocks
            .iter()
            .map(|b| b.instructions.len())
            .sum::<usize>();
        let read: HashSet<_> = body
            .blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .filter_map(|i| {
                if let Inst::Load { local, .. } = i {
                    Some(*local)
                } else {
                    None
                }
            })
            .collect();
        for b in &mut body.blocks {
            b.instructions
                .retain(|i| !matches!(i,Inst::Store{local,..}if !read.contains(local)));
        }
        let mut dependencies = vec![Vec::new(); body.value_types.len()];
        let mut work = Vec::new();
        for b in &body.blocks {
            work.extend(b.terminator.operands());
            for i in &b.instructions {
                if let Some(dest) = i.dest() {
                    dependencies[dest] = i.operands();
                }
                if matches!(
                    i,
                    Inst::Store { .. }
                        | Inst::Contract { .. }
                        | Inst::Assert { .. }
                        | Inst::Peek { .. }
                        | Inst::Poke { .. }
                        | Inst::ArrayStore { .. }
                        | Inst::Call { .. }
                        | Inst::Printf { .. }
                        | Inst::PutChar { .. }
                        | Inst::PrintNumber { .. }
                ) {
                    work.extend(i.operands());
                }
            }
        }
        let mut live = vec![false; body.value_types.len()];
        while let Some(v) = work.pop() {
            if !live[v] {
                live[v] = true;
                work.extend(&dependencies[v]);
            }
        }
        for b in &mut body.blocks {
            b.instructions.retain(|i| {
                i.dest().is_none_or(|v| live[v])
                    || matches!(i, Inst::Call { .. } | Inst::Peek { .. })
            });
        }
        let after = body
            .blocks
            .iter()
            .map(|b| b.instructions.len())
            .sum::<usize>();
        if after == before {
            break;
        }
    }
    // Compact slots independently of SSA IDs. Dead parameters still retain
    // their external ABI positions, but unused local copies consume no RAM.
    let mut used = vec![false; body.locals.len()];
    for inst in body.blocks.iter().flat_map(|b| &b.instructions) {
        if let Inst::Load { local, .. } | Inst::Store { local, .. } = inst {
            used[*local] = true;
        }
    }
    let mut map = vec![0; used.len()];
    let mut locals = Vec::new();
    for (id, l) in body.locals.iter().enumerate() {
        if used[id] {
            map[id] = locals.len();
            locals.push(l.clone());
        }
    }
    let values: Vec<_> = (0..body.value_types.len()).collect();
    for inst in body.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
        *inst = inst.remap(&values, &map);
    }
    body.locals = locals;
}

fn merge_linear(body: &mut Body) {
    loop {
        remove_unreachable(body);
        let mut predecessors = vec![0; body.blocks.len()];
        for block in &body.blocks {
            for target in block.terminator.successors() {
                predecessors[target] += 1;
            }
        }
        let merge = body.blocks.iter().enumerate().find_map(|(from, b)| {
            if let Terminator::Jump(to) = b.terminator {
                (to != from && to != body.entry && predecessors[to] == 1).then_some((from, to))
            } else {
                None
            }
        });
        let Some((from, to)) = merge else {
            break;
        };
        let tail = std::mem::take(&mut body.blocks[to].instructions);
        body.blocks[from].instructions.extend(tail);
        body.blocks[from].terminator =
            std::mem::replace(&mut body.blocks[to].terminator, Terminator::Unreachable);
    }
}

/// Removing a pure condition's consumers can leave an empty diamond (notably
/// after a release contract is resolved). Redirect only instruction-free jump
/// chains: local stores, guards and device accesses must never be skipped.
/// A bounded walk keeps even an empty infinite loop an infinite loop.
fn bypass_empty_jumps(body: &mut Body) -> bool {
    let targets: Vec<_> = (0..body.blocks.len())
        .map(|start| {
            let mut target = start;
            for _ in 0..body.blocks.len() {
                let block = &body.blocks[target];
                if !block.instructions.is_empty() {
                    break;
                }
                if let Terminator::Jump(next) = block.terminator {
                    target = next;
                } else {
                    break;
                }
            }
            target
        })
        .collect();
    let mut changed = false;
    for block in &mut body.blocks {
        let next = match block.terminator {
            Terminator::Jump(to) => Terminator::Jump(targets[to]),
            Terminator::Branch {
                condition,
                then_block,
                else_block,
            } => {
                let then_block = targets[then_block];
                let else_block = targets[else_block];
                if then_block == else_block {
                    Terminator::Jump(then_block)
                } else {
                    Terminator::Branch {
                        condition,
                        then_block,
                        else_block,
                    }
                }
            }
            _ => continue,
        };
        changed |= next != block.terminator;
        block.terminator = next;
    }
    changed
}

pub fn optimize_body(body: &mut Body) {
    optimize_body_with_arrays(body, &[]);
}

pub(crate) fn optimize_body_with_arrays(body: &mut Body, arrays: &[ir::Array]) {
    forward_local_values(body);
    eliminate_identity_casts(body);
    let (facts, _) = analyze(body, arrays);
    for block in &mut body.blocks {
        for inst in &mut block.instructions {
            if !matches!(inst, Inst::Call { .. } | Inst::Peek { .. }) {
                if let Some(dest) = inst.dest() {
                    if let Fact::Constant(value) = facts[dest] {
                        *inst = Inst::Value(Instruction {
                            dest,
                            ty: body.value_types[dest],
                            kind: InstKind::Const(value),
                            span: inst.span(),
                        });
                    }
                }
            }
        }
        if let Terminator::Branch {
            condition,
            then_block,
            else_block,
        } = block.terminator
        {
            if let Fact::Constant(value) = facts[condition] {
                block.terminator =
                    Terminator::Jump(if value == 0 { else_block } else { then_block });
            }
        }
    }
    remove_unreachable(body);
    merge_linear(body);
    forward_local_values(body);
    eliminate_identity_casts(body);
    eliminate_dead(body);
    if bypass_empty_jumps(body) {
        merge_linear(body);
        forward_local_values(body);
        eliminate_identity_casts(body);
        eliminate_dead(body);
    }
    compact_values(body);
}

fn compact_values(body: &mut Body) {
    let mut used = vec![false; body.value_types.len()];
    for inst in body.blocks.iter().flat_map(|b| &b.instructions) {
        if let Some(dest) = inst.dest() {
            used[dest] = true;
        }
    }
    let mut values = vec![0; used.len()];
    let mut types = Vec::new();
    for (id, ty) in body.value_types.iter().enumerate() {
        if used[id] {
            values[id] = types.len();
            types.push(*ty);
        }
    }
    let locals: Vec<_> = (0..body.locals.len()).collect();
    let blocks: Vec<_> = (0..body.blocks.len()).collect();
    for block in &mut body.blocks {
        for inst in &mut block.instructions {
            *inst = inst.remap(&values, &locals);
        }
        block.terminator = block.terminator.remap(&values, &blocks);
    }
    body.value_types = types;
}

fn specialize_output(body: &mut Body) -> Result<(), Diagnostic> {
    let (facts, _) = analyze(body, &[]);
    for index in 0..body.blocks.len() {
        let old = std::mem::take(&mut body.blocks[index].instructions);
        let mut output = Vec::new();
        for inst in old {
            if let Inst::Printf { format, args, span } = inst {
                for part in cfg::parse_format(&format, args.len(), span)? {
                    match part {
                        FormatPart::Literal(bytes) => emit_bytes(body, &mut output, &bytes, span),
                        FormatPart::Character(arg) => output.push(Inst::PutChar {
                            value: args[arg],
                            span,
                        }),
                        FormatPart::Number(arg, format) => {
                            if let Some(value) = constant(facts[args[arg]]) {
                                emit_bytes(
                                    body,
                                    &mut output,
                                    &cfg::format_number(value, format),
                                    span,
                                );
                            } else {
                                output.push(Inst::PrintNumber {
                                    value: args[arg],
                                    format,
                                    span,
                                });
                            }
                        }
                    }
                }
            } else {
                output.push(inst);
            }
        }
        body.blocks[index].instructions = output;
    }
    Ok(())
}
fn emit_bytes(body: &mut Body, output: &mut Vec<Inst>, bytes: &[u8], span: Span) {
    for byte in bytes {
        let dest = body.new_value(Type::U8);
        output.push(Inst::Value(Instruction {
            dest,
            ty: Type::U8,
            kind: InstKind::Const(u16::from(*byte)),
            span,
        }));
        output.push(Inst::PutChar { value: dest, span });
    }
}

/// Restore the compact scalar SSA path after control-flow/call simplification.
/// Local loads are aliases, not extra target instructions; the old scalar
/// optimizer and bounded instruction selector can then reuse their full corpus.
pub(crate) fn flatten(function: &mut Function) {
    let Some(body) = &mut function.cfg else {
        return;
    };
    merge_linear(body);
    if body.blocks.len() != 1 {
        return;
    }
    let Terminator::Return(result) = body.blocks[0].terminator else {
        return;
    };
    if body.blocks[0].instructions.iter().any(|i| {
        !matches!(
            i,
            Inst::Value(_) | Inst::Load { .. } | Inst::Store { .. } | Inst::Refine { .. }
        )
    }) {
        return;
    }
    let mut map = vec![0; body.value_types.len()];
    let mut locals = vec![None; body.locals.len()];
    let mut instructions = Vec::new();
    for inst in &body.blocks[0].instructions {
        match inst {
            // Refined snapshots have identical runtime bits. Once contracts
            // are resolved and no guards/effects remain, scalar selection can
            // consume the ordinary value without an artificial copy.
            Inst::Refine { dest, value, .. } => map[*dest] = map[*value],
            Inst::Value(i) => {
                map[i.dest] = instructions.len();
                instructions.push(Instruction {
                    dest: instructions.len(),
                    kind: i.kind.remap(&map),
                    ..i.clone()
                });
            }
            Inst::Store { local, value, .. } => locals[*local] = Some(map[*value]),
            Inst::Load { dest, local, .. } => {
                if let Some(value) = locals[*local] {
                    map[*dest] = value;
                } else {
                    return;
                }
            }
            _ => unreachable!(),
        }
    }
    function.return_value = map[result];
    function.instructions = instructions;
    function.cfg = None;
}
