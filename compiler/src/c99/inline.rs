//! Small, straight-line helpers can cost more to call than to execute on an
//! eight-bit CPU. Clone their storage as well as their instructions: parameters
//! are C value snapshots, not aliases for expressions in the caller.
use super::*;

pub(super) const MAX_BODY: usize = 24;
pub(super) const MAX_LOCAL_BYTES: usize = 32;
pub(crate) const MAX_FUNCTION_GROWTH: usize = 128;
pub(crate) const MAX_PROGRAM_GROWTH: usize = 2048;

fn candidate(function: &Function) -> bool {
    small_leaf_body(function).is_some_and(|body| {
        !body.iter().any(|i| {
            matches!(
                i,
                Inst::Return(_) | Inst::Label(_) | Inst::Jump(_) | Inst::Branch { .. }
            )
        })
    })
}

/// A native inliner can also clone control flow. Bound the amount of work
/// duplicated at each site even when the decision is inside a hot loop.
pub(crate) fn cheap_branch_leaf(function: &Function) -> bool {
    small_leaf_body(function).is_some()
        && function
            .instructions
            .iter()
            .filter(|i| matches!(i, Inst::Branch { .. }))
            .count()
            == 1
        && successors(function).is_ok_and(|edges| {
            edges
                .iter()
                .enumerate()
                .all(|(i, next)| next.iter().all(|&target| target > i))
        })
        && cheap_to_duplicate(function)
}

fn small_leaf_body(function: &Function) -> Option<&[Inst]> {
    let Some((Inst::Return(_), body)) = function.instructions.split_last() else {
        return None;
    };
    if body.len() > MAX_BODY
        || function
            .locals
            .iter()
            .map(|l| usize::from(l.size))
            .sum::<usize>()
            > MAX_LOCAL_BYTES
    {
        return None;
    }
    // Exclude unresolved contracts and arithmetic runtime kernels. A tiny IR
    // multiply can expand into a large machine-code loop.
    if body.iter().any(|inst| {
        matches!(
            inst,
            Inst::Call { .. }
                | Inst::Contract { .. }
                | Inst::Guard { .. }
                | Inst::Trap { .. }
                | Inst::FarLoad { .. }
                | Inst::FarStore { .. }
                | Inst::Vram { .. }
                | Inst::Fill { .. }
                | Inst::WideningMul { .. }
                | Inst::BcdAdd { .. }
                | Inst::Binary {
                    op: Binary::Mul | Binary::Div | Binary::Mod,
                    ..
                }
                | Inst::Address {
                    address: Address::Value(_),
                    ..
                }
        )
    }) {
        return None;
    }
    // An address observable outside the call could expose a different object
    // identity after cloning. Address-taken value temporaries are excluded
    // above; ordinary private parameter/aggregate locals remain eligible.
    escaping_locals(function).0.is_empty().then_some(body)
}

fn cheap_to_duplicate(function: &Function) -> bool {
    let (_, origins) = escaping_locals(function);
    let width = |v: ValueId| usize::from(function.values[v].size);
    // Count byte work, not just IR nodes: a four-byte add or compare is much
    // larger than its byte counterpart. Private parameter/local traffic and
    // their address arithmetic usually disappear after forwarding; external
    // memory effects do not. This is a conservative target-independent
    // heuristic, not an assertion of machine-code profitability.
    let cost: usize = function
        .instructions
        .iter()
        .map(|inst| match inst {
            Inst::Load { dst, address, .. } if origins[*address].is_empty() => width(*dst),
            Inst::Store { address, src, .. } if origins[*address].is_empty() => width(*src),
            Inst::Binary { dst, lhs, .. } if origins[*dst].is_empty() => width(*lhs),
            Inst::Unary { src, .. } => width(*src),
            Inst::Rotate { src, left, .. } => {
                width(*src) * usize::from((*left % 8).min(8 - *left % 8).max(1))
            }
            Inst::Cast { dst, src, .. } => width(*dst).abs_diff(width(*src)),
            _ => 0,
        })
        .sum();
    let argument_bytes: usize = function
        .params
        .iter()
        .map(|p| usize::from(function.locals[*p].size))
        .sum();
    cost <= argument_bytes + function.return_type.map_or(0, |t| usize::from(t.size)) + 2
}

fn expand(
    caller: &mut Function,
    callee: &Function,
    args: &[ValueId],
    result: Option<ValueId>,
    slot: Option<(LocalId, LocalId)>,
) {
    let local_base = caller.locals.len();
    let value_base = caller.values.len();
    caller
        .locals
        .extend(callee.locals.iter().cloned().map(|mut local| {
            local.name = format!("{}__inline{value_base}_{}", callee.name, local.name);
            local
        }));
    caller.values.extend_from_slice(&callee.values);

    // Argument expressions have already run. Copy each value once into fresh
    // parameter storage, including aggregate arguments and mutable parameters.
    for (&parameter, &argument) in callee.params.iter().zip(args) {
        let address = caller.values.len();
        caller.values.push(ValueType::WORD);
        caller.instructions.push(Inst::Address {
            dst: address,
            address: Address::Local(parameter + local_base),
        });
        caller.instructions.push(Inst::Store {
            address,
            src: argument,
            volatile: callee.locals[parameter].volatile,
        });
    }
    // Use the same operand remapping as compaction. In particular, a
    // resolved range refinement belongs to this clone's value snapshot.
    let mut locals: Vec<_> = (local_base..local_base + callee.locals.len()).collect();
    if let Some((result_local, target)) = slot {
        locals[result_local] = target;
    }
    let values: Vec<_> = (value_base..value_base + callee.values.len()).collect();
    for mut instruction in callee.instructions.iter().cloned() {
        remap(&mut instruction, &values, &locals);
        if let Inst::Return(value) = instruction {
            if let (Some(dst), Some(src)) = (result, value) {
                caller.instructions.push(Inst::Copy { dst, src });
            }
        } else {
            caller.instructions.push(instruction);
        }
    }
}

/// A range-checked leaf can be a single load or store at a constant call
/// site. Try that path on a private copy, leaving dynamic calls untouched.
/// Never substitute a parameter whose address can escape or be modified.
fn specialize(f: &Function, args: &[ValueId], constants: &[Option<u32>]) -> Option<Function> {
    if !args.iter().any(|&arg| constants[arg].is_some()) {
        return None;
    }
    let unique = unique_values(f);
    let mut params = vec![None; f.locals.len()];
    for (&local, &arg) in f.params.iter().zip(args) {
        if !f.locals[local].volatile {
            params[local] = constants[arg];
        }
    }
    let mut pointers = vec![None; f.values.len()];
    for inst in &f.instructions {
        if let Inst::Address {
            dst,
            address: Address::Local(local),
        } = *inst
        {
            if unique[dst] {
                pointers[dst] = Some(local);
            } else {
                params[local] = None;
            }
        }
    }
    for inst in &f.instructions {
        if let Inst::Load {
            dst,
            address,
            volatile: false,
        } = *inst
        {
            if pointers[address].is_some_and(|id| f.locals[id].size == f.values[dst].size) {
                continue;
            }
        }
        for src in uses(inst) {
            if let Some(local) = pointers[src] {
                params[local] = None;
            }
        }
    }
    let mut leaf = f.clone();
    for inst in &mut leaf.instructions {
        if let Inst::Load {
            dst,
            address,
            volatile: false,
        } = *inst
        {
            if let Some(value) = pointers[address].and_then(|local| params[local]) {
                *inst = Inst::Const { dst, value };
            }
        }
    }
    fold_block_locals(&mut leaf);
    remove_unreachable(&mut leaf).ok()?;
    remove_dead_values(&mut leaf).ok()?;
    compact(&mut leaf);
    // compact drops jumps to the following labels. Require a single
    // fallthrough path before dropping those labels and cloning its body.
    if leaf
        .instructions
        .iter()
        .any(|i| matches!(i, Inst::Branch { .. } | Inst::Jump(_)))
    {
        return None;
    }
    leaf.instructions.retain(|i| !matches!(i, Inst::Label(_)));
    (candidate(&leaf) && cheap_to_duplicate(&leaf)).then_some(leaf)
}

/// Visit each static call site once. Merge local backward-edge intervals
/// so nested loops receive the same premium as a single loop. This is a
/// cost estimate only. With no edge information use the ordinary site cost.
pub(crate) fn visit_calls<'a>(caller: &'a Function, mut visit: impl FnMut(&'a str, bool)) {
    if !caller
        .instructions
        .iter()
        .any(|i| matches!(i, Inst::Call { .. }))
    {
        return;
    }
    let mut ends = vec![0; caller.instructions.len()];
    if let Ok(edges) = successors(caller) {
        for (from, next) in edges.iter().enumerate() {
            for &to in next {
                if to < from {
                    ends[to] = from;
                }
            }
        }
    }
    let mut end = 0;
    for (at, inst) in caller.instructions.iter().enumerate() {
        end = end.max(ends[at]);
        if let Inst::Call { function, .. } = inst {
            visit(function, at < end);
        }
    }
}

pub(crate) fn loop_callees(program: &Program) -> HashSet<&str> {
    let mut calls = HashSet::new();
    for caller in &program.functions {
        visit_calls(caller, |name, repeated| {
            if repeated {
                calls.insert(name);
            }
        });
    }
    calls
}

pub(super) fn call_counts(program: &Program) -> HashMap<&str, usize> {
    let mut calls = HashMap::<&str, usize>::new();
    for function in &program.functions {
        for inst in &function.instructions {
            if let Inst::Call { function, .. } = inst {
                *calls.entry(function).or_default() += 1;
            }
        }
    }
    calls
}

/// Recognize the entire parameter list passed straight through a private
/// wrapper. The call has no incoming jumps and the suffix can run without
/// seeing any of the parameters or their snapshots.
fn forwarding_call(f: &Function) -> Option<&str> {
    let n = f.params.len();
    let at = 2 * n;
    let Inst::Call {
        dst: None,
        function,
        args,
    } = f.instructions.get(at)?
    else {
        return None;
    };
    if n < 2 || args.len() != n || function == &f.name {
        return None;
    }
    let single = crate::c99::verify::single_use_values(f);
    for ((pair, &param), &arg) in f.instructions[..at]
        .chunks_exact(2)
        .zip(&f.params)
        .zip(args)
    {
        let [Inst::Address {
            dst: addr,
            address: Address::Local(local),
        }, Inst::Load {
            dst,
            address,
            volatile: false,
        }] = pair
        else {
            return None;
        };
        let slot = &f.locals[param];
        if *local != param
            || slot.volatile
            || addr != address
            || *dst != arg
            || !single[*addr]
            || !single[arg]
            || !matches!(slot.size, 1 | 2)
            || f.values[arg].size != slot.size
        {
            return None;
        }
    }
    if f.instructions[at + 1..].iter().any(|i| {
        matches!(i,
        Inst::Address { address: Address::Local(id), .. } if f.params.contains(id))
    }) {
        return None;
    }
    Some(function)
}

/// Charge one additional call instruction per site against the inliner
/// budget. Only the leading call moves. Its suffix stays shared.
fn forwarding_calls(program: &Program, calls: &HashMap<&str, usize>) -> HashMap<String, String> {
    let mut plan = HashMap::new();
    let mut reserved = 0;
    if program.roots.is_empty() {
        return plan;
    }
    for f in &program.functions {
        let Some(&sites) = calls.get(f.name.as_str()) else {
            continue;
        };
        if sites > f.params.len() + 1 || reserved + sites > MAX_FUNCTION_GROWTH {
            continue;
        }
        if let Some(target) = forwarding_call(f) {
            reserved += sites;
            plan.insert(f.name.clone(), target.to_string());
        }
    }
    if !plan.is_empty() {
        for name in program.exposed_symbols() {
            plan.remove(name);
        }
        // Never change both signatures on one edge of a wrapper chain.
        let names: HashSet<_> = plan.keys().cloned().collect();
        plan.retain(|_, target| !names.contains(target));
    }
    plan
}

/// One deterministic round. The caller runs simplification before another
/// round, so newly exposed constants and copies affect the next decision.
pub(super) fn inline(program: &mut Program) -> bool {
    let calls = call_counts(program);
    let forwarded = forwarding_calls(program, &calls);
    let candidates: HashMap<_, _> = program
        .functions
        .iter()
        .filter(|f| {
            let disappears = !program.roots.is_empty() && !program.roots.contains(&f.name);
            candidate(f)
                && ((disappears && calls.get(f.name.as_str()) == Some(&1)) || cheap_to_duplicate(f))
        })
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    let guarded: HashMap<_, _> = program
        .functions
        .iter()
        .filter(|f| {
            !f.params.is_empty()
                && f.instructions.len() <= 2 * MAX_BODY
                && f.instructions
                    .iter()
                    .any(|i| matches!(i, Inst::Branch { .. } | Inst::Guard { .. }))
                && !f
                    .instructions
                    .iter()
                    .any(|i| matches!(i, Inst::Call { .. }))
        })
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    let mut changed = !forwarded.is_empty();
    let mut program_growth: usize = forwarded.keys().map(|f| calls[f.as_str()]).sum();
    for caller in &mut program.functions {
        if forwarded.contains_key(&caller.name) {
            caller.instructions.drain(..2 * caller.params.len() + 1);
            caller.params.clear();
        }
        if !caller
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Call { .. }))
        {
            continue;
        }
        let unique = unique_values(caller);
        let mut constants = vec![None; caller.values.len()];
        let mut direct = HashMap::new();
        let mut growth = 0;
        for inst in &caller.instructions {
            if let Inst::Address {
                dst,
                address: Address::Local(local),
            } = *inst
            {
                if unique[dst] && !caller.locals[local].volatile && caller.locals[local].size > 1 {
                    direct.insert(dst, local);
                }
            }
            if matches!(inst, Inst::Call { function, .. } if forwarded.contains_key(function)) {
                growth += 1;
            }
            if let Inst::Const { dst, value } = *inst {
                if unique[dst] && matches!(caller.values[dst].size, 1 | 2 | 4) {
                    constants[dst] = Some(value);
                }
            }
        }
        let mut instructions = std::mem::take(&mut caller.instructions)
            .into_iter()
            .peekable();
        while let Some(inst) = instructions.next() {
            if let Inst::Call {
                dst,
                function,
                args,
            } = &inst
            {
                if let Some(target) = forwarded.get(function) {
                    caller.instructions.push(Inst::Call {
                        dst: None,
                        function: target.clone(),
                        args: args.clone(),
                    });
                    caller.instructions.push(Inst::Call {
                        dst: *dst,
                        function: function.clone(),
                        args: Vec::new(),
                    });
                    continue;
                }
                let specialized = guarded
                    .get(function)
                    .and_then(|f| specialize(f, args, &constants));
                if let Some(callee) = candidates.get(function).or(specialized.as_ref()) {
                    let extra =
                        (callee.instructions.len() + callee.params.len() * 2).saturating_sub(1);
                    if growth + extra <= MAX_FUNCTION_GROWTH
                        && program_growth + extra <= MAX_PROGRAM_GROWTH
                    {
                        // All argument snapshots precede the first write, even
                        // for a self-assignment. Retain the call result for any
                        // other consumers. Only the immediate copy disappears.
                        let slot = match instructions.peek() {
                            Some(Inst::Store {
                                address,
                                src,
                                volatile: false,
                            }) if Some(*src) == *dst => direct.get(address).and_then(|&target| {
                                let to = &caller.locals[target];
                                if to.size != caller.values[*src].size {
                                    return None;
                                }
                                let from = super::super::copy::constructed_result(callee)?;
                                (to.alignment >= callee.locals[from].alignment)
                                    .then_some((from, target))
                            }),
                            _ => None,
                        };
                        expand(caller, callee, args, *dst, slot);
                        if slot.is_some() {
                            instructions.next();
                        }
                        growth += extra;
                        program_growth += extra;
                        changed = true;
                        continue;
                    }
                }
            }
            caller.instructions.push(inst);
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(source: &str) -> Program {
        let source = super::super::super::preprocess::preprocess(source, &[]).unwrap();
        {
            let mut p = super::super::super::frontend::parse(&source, &["entry".into()]).unwrap();
            simplify(&mut p).unwrap();
            p
        }
    }

    #[test]
    fn direct_result_requires_a_complete_private_constructor_and_destination() {
        let code = r#"#include <stdint.h>
            typedef struct { uint8_t x,y; } Pair;
            static Pair flip(Pair a) { Pair r; r.x=a.y; r.y=a.x; return r; }
            Pair entry(Pair p) { p=flip(p); return p; }
        "#;
        let mut p = parsed(code);
        let leaf = p.functions.iter().find(|f| f.name == "flip").unwrap();
        let slot = super::super::super::copy::constructed_result;
        let id = slot(leaf).expect("the two fields cover the complete result");
        assert!(!leaf.params.contains(&id));
        let mut volatile = leaf.clone();
        volatile.locals[id].volatile = true;
        assert_eq!(slot(&volatile), None);
        let mut missing = leaf.clone();
        let first = missing
            .instructions
            .iter()
            .position(|i| matches!(i, Inst::Store { .. }))
            .unwrap();
        missing.instructions.remove(first);
        assert_eq!(slot(&missing), None);
        let mut observed = leaf.clone();
        if let Inst::Load { volatile, .. } = observed
            .instructions
            .iter_mut()
            .find(|i| matches!(i, Inst::Load { .. }))
            .unwrap()
        {
            *volatile = true;
        }
        assert_eq!(slot(&observed), None);
        let mut alias = parsed(
            &code
                .replace("flip(Pair a)", "flip(Pair *a)")
                .replace("a.", "a->")
                .replace("flip(p)", "flip(&p)"),
        );
        assert_eq!(
            slot(alias.functions.iter().find(|f| f.name == "flip").unwrap()),
            None
        );
        for (program, expected) in [(&mut p, 0), (&mut alias, 1)] {
            assert!(inline(program));
            simplify(program).unwrap();
            let e = program
                .functions
                .iter()
                .find(|f| f.name == "entry")
                .unwrap();
            assert!(!e
                .instructions
                .iter()
                .any(|i| matches!(i, Inst::Call { .. })));
            // A by-value input snapshot is still required for p = flip(p).
            // Only count complete copies *back* to the assignment target.
            let copies = e
                .instructions
                .iter()
                .filter(|i| matches!(i, Inst::Store { address, src, .. } if e.values[*src].size == 2
                    && e.instructions.iter().any(|a| matches!(a, Inst::Address {
                        dst, address: Address::Local(local) } if dst == address && *local == e.params[0]))))
                .count();
            assert_eq!(copies, expected, "{:?}", e.instructions);
        }
    }

    #[test]
    fn forward_only_unobserved_parameter_snapshots_in_order() {
        let c = r#"#include <stdint.h>
            volatile uint8_t out;
            void consume(uint8_t a, uint8_t b) { out = a ^ b; }
            void step(uint8_t a, uint8_t b) { consume(a,b); out = 1; }
            void entry(uint8_t x) { step(x, 7); step(3, x); }
        "#;
        let contains = |p: &Program| forwarding_calls(p, &call_counts(p)).contains_key("step");
        let mut p = parsed(c);
        assert!(contains(&p));
        let mut exposed = p.clone();
        exposed.roots.push("step".into());
        assert!(!contains(&exposed));
        let mut address_taken = p.clone();
        let entry = address_taken
            .functions
            .iter_mut()
            .find(|f| f.name == "entry")
            .unwrap();
        let dst = entry.values.len();
        entry.values.push(ValueType::WORD);
        entry.instructions.insert(
            0,
            Inst::Address {
                dst,
                address: Address::Global("step".into()),
            },
        );
        assert!(!contains(&address_taken));
        for changed in [
            c.replace("consume(a,b);", "consume(b,a);"),
            c.replace("consume(a,b);", "consume(a,a);"),
            c.replace("consume(a,b);", "out = 4; consume(a,b);"),
            c.replace("out = 1;", "out = a;"),
            c.replace("step(uint8_t a", "step(volatile uint8_t a"),
            c.replace("step(x, 7);", "step(x, 0); step(x, 1); step(x, 7);"),
        ] {
            assert!(!contains(&parsed(&changed)), "{changed}");
        }
        assert!(inline(&mut p));
        verify(&p).unwrap();
        let step = p.functions.iter().find(|f| f.name == "step").unwrap();
        assert!(step.params.is_empty());
        let entry = p.functions.iter().find(|f| f.name == "entry").unwrap();
        let calls: Vec<_> = entry
            .instructions
            .iter()
            .filter_map(|i| match i {
                Inst::Call { function, args, .. } => Some((function.as_str(), args.len())),
                _ => None,
            })
            .collect();
        assert_eq!(
            calls,
            [("consume", 2), ("step", 0), ("consume", 2), ("step", 0)]
        );
    }

    #[test]
    fn split_at_most_one_link_per_edge_in_a_forwarding_chain() {
        let mut p = parsed(
            r#"#include <stdint.h>
            volatile uint8_t out;
            void publish(uint8_t x, uint8_t y){out = x; out = y;}
            void inner(uint8_t x, uint8_t y){publish(x,y); out = 2;}
            void outer(uint8_t x, uint8_t y){inner(x,y); out = 1;}
            void entry(uint8_t x){outer(x,0); outer(1,x);}
        "#,
        );
        let plan = forwarding_calls(&p, &call_counts(&p));
        assert!(plan.contains_key("inner") && !plan.contains_key("outer"));
        assert!(inline(&mut p));
        verify(&p).unwrap();
        optimize(&mut p).unwrap();
        verify(&p).unwrap();
    }

    #[test]
    fn constants_cross_calls_and_nonroots_are_shaken() {
        let mut program = parsed("#include <stdint.h>\nuint8_t sum(uint8_t a,uint8_t b){return (uint8_t)(a+b);} uint8_t entry(void){return sum(250,9);}");
        optimize(&mut program).unwrap();
        assert_eq!(program.functions.len(), 1);
        assert!(
            matches!(
                program.functions[0].instructions.as_slice(),
                [Inst::Const { value: 3, .. }, Inst::Return(_)]
            ),
            "{:?}",
            program.functions[0].instructions
        );
    }

    #[test]
    fn roots_remain_callable_and_repeated_calls_get_distinct_locals() {
        let mut program = parsed("#include <stdint.h>\nuint8_t bump(uint8_t x){++x;return x;} uint8_t entry(uint8_t x){return (uint8_t)(bump(x)+bump(x));}");
        program.roots.push("bump".into());
        assert!(inline(&mut program));
        verify(&program).unwrap();
        let entry = program
            .functions
            .iter()
            .find(|f| f.name == "entry")
            .unwrap();
        let names: HashSet<_> = entry.locals.iter().map(|l| &l.name).collect();
        assert_eq!(names.len(), entry.locals.len());
        assert!(!entry
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Call { .. })));
        optimize(&mut program).unwrap();
        assert_eq!(program.functions.len(), 2);
    }

    #[test]
    fn control_contracts_expensive_arithmetic_and_escaping_addresses_stay_calls() {
        for body in [
            "if(x)return 1;return 2;",
            "while(x){--x;}return x;",
            "return (uint8_t)(x*x);",
            "/*@ assert(x < 4); @*/ return x;",
            "uint8_t y=x; return (uint8_t)(uint16_t)&y;",
        ] {
            let program = parsed(&format!("#include <stdint.h>\nuint8_t helper(uint8_t x){{{body}}}uint8_t entry(uint8_t x){{return helper(x);}}"));
            let f = program
                .functions
                .iter()
                .find(|f| f.name == "helper")
                .unwrap();
            assert!(!candidate(f), "{body}: {f:?}");
        }
    }

    #[test]
    fn expansion_is_bounded_even_with_many_call_sites() {
        let calls = "x=bump(x);".repeat(100);
        let mut program = parsed(&format!("#include <stdint.h>\nuint8_t bump(uint8_t x){{return (uint8_t)(x+1);}}uint8_t entry(uint8_t x){{{calls}return x;}}"));
        let before = program.functions.last().unwrap().instructions.len();
        assert!(inline(&mut program));
        let after = program.functions.last().unwrap();
        assert!(after.instructions.len() <= before + MAX_FUNCTION_GROWTH);
        assert!(after
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Call { .. })));
        verify(&program).unwrap();
    }

    #[test]
    fn shared_wide_work_stays_out_of_line_but_single_use_can_disappear() {
        let source = "#include <stdint.h>\nuint32_t clock; void delay(uint32_t *p,uint16_t n){*p=clock+n;} void entry(uint32_t *p){delay(p,1);delay(p+1,2);}";
        let mut program = parsed(source);
        assert!(!inline(&mut program));
        let mut single = parsed(&source.replace("delay(p+1,2);", ""));
        assert!(inline(&mut single));
        simplify(&mut single).unwrap();
        assert_eq!(single.functions.len(), 1);
        let mut exported = parsed(&source.replace("delay(p+1,2);", ""));
        exported.roots.push("delay".into());
        assert!(!inline(&mut exported));
    }

    #[test]
    fn mutable_value_ids_are_fresh_for_each_call() {
        let leaf = Function {
            name: "leaf".into(),
            params: vec![],
            locals: vec![],
            return_type: Some(ValueType::BYTE),
            values: vec![ValueType::BYTE; 2],
            instructions: vec![
                Inst::Const { dst: 0, value: 1 },
                Inst::Copy { dst: 1, src: 0 },
                Inst::Const { dst: 0, value: 3 },
                Inst::Binary {
                    dst: 1,
                    op: Binary::Add,
                    lhs: 1,
                    rhs: 0,
                },
                Inst::Return(Some(1)),
            ],
        };
        let entry = Function {
            name: "entry".into(),
            params: vec![],
            locals: vec![],
            return_type: Some(ValueType::BYTE),
            values: vec![ValueType::BYTE; 3],
            instructions: vec![
                Inst::Const { dst: 0, value: 9 },
                Inst::Call {
                    dst: Some(1),
                    function: "leaf".into(),
                    args: vec![],
                },
                Inst::Binary {
                    dst: 2,
                    op: Binary::Add,
                    lhs: 0,
                    rhs: 1,
                },
                Inst::Return(Some(2)),
            ],
        };
        let mut program = Program {
            functions: vec![leaf, entry],
            roots: vec!["entry".into()],
            ..Program::default()
        };
        verify(&program).unwrap();
        assert!(inline(&mut program));
        optimize(&mut program).unwrap();
        assert!(matches!(
            program.functions[0].instructions.as_slice(),
            [Inst::Const { value: 13, .. }, Inst::Return(_)]
        ));
    }

    #[test]
    fn dead_store_origins_are_not_definite_addresses() {
        // A mutable address can name both a private object and external data.
        // The may-alias origin set must never authorize deleting that store.
        let mut function = Function {
            name: "entry".into(),
            params: vec![],
            return_type: Some(ValueType::BYTE),
            locals: vec![Local {
                name: "unread".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            }],
            values: vec![ValueType::WORD, ValueType::BYTE],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Local(0),
                },
                Inst::Address {
                    dst: 0,
                    address: Address::Global("data".into()),
                },
                Inst::Const { dst: 1, value: 42 },
                Inst::Store {
                    address: 0,
                    src: 1,
                    volatile: false,
                },
                Inst::Return(Some(1)),
            ],
        };
        remove_unread_local_stores(&mut function);
        assert!(function
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Store { .. })));
        function.instructions.remove(1);
        remove_unread_local_stores(&mut function);
        assert!(!function
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Store { .. })));
    }

    fn increment_leaf() -> Function {
        Function {
            name: "leaf".into(),
            params: vec![0],
            locals: vec![Local {
                name: "argument".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            }],
            return_type: Some(ValueType::BYTE),
            values: vec![ValueType::WORD, ValueType::BYTE, ValueType::BYTE],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Local(0),
                },
                Inst::Load {
                    dst: 1,
                    address: 0,
                    volatile: false,
                },
                Inst::Const { dst: 2, value: 1 },
                Inst::Binary {
                    dst: 1,
                    op: Binary::Add,
                    lhs: 1,
                    rhs: 2,
                },
                Inst::Return(Some(1)),
            ],
        }
    }

    #[test]
    fn resolved_ranges_belong_to_each_inlined_parameter_snapshot() {
        let mut leaf = increment_leaf();
        leaf.instructions.insert(
            2,
            Inst::Refine {
                value: 1,
                lo: 0,
                hi: 7,
            },
        );
        let mut p = parsed("#include <stdint.h>\nuint8_t entry(void) { return 0; }");
        let entry = &mut p.functions[0];
        entry.values = vec![ValueType::BYTE; 3];
        entry.instructions = vec![
            Inst::Const { dst: 0, value: 3 },
            Inst::Call {
                dst: Some(1),
                function: leaf.name.clone(),
                args: vec![0],
            },
            Inst::Call {
                dst: Some(2),
                function: leaf.name.clone(),
                args: vec![1],
            },
            Inst::Return(Some(2)),
        ];
        p.functions.push(leaf);
        assert!(inline(&mut p));
        verify(&p).unwrap();
        let mut refined = HashSet::new();
        for pair in p.functions[0].instructions.windows(2) {
            if let [Inst::Load { dst, .. }, Inst::Refine {
                value,
                lo: 0,
                hi: 7,
            }] = pair
            {
                assert_eq!(dst, value);
                assert!(refined.insert(*value));
            }
        }
        assert_eq!(refined.len(), 2);
    }

    #[test]
    fn program_growth_is_bounded_across_many_callers() {
        let mut program = Program {
            functions: vec![increment_leaf()],
            ..Program::default()
        };
        for index in 0..20 {
            let name = format!("entry{index}");
            let mut instructions = vec![Inst::Const { dst: 0, value: 7 }];
            instructions.extend((0..100).map(|_| Inst::Call {
                dst: Some(0),
                function: "leaf".into(),
                args: vec![0],
            }));
            instructions.push(Inst::Return(Some(0)));
            program.roots.push(name.clone());
            program.functions.push(Function {
                name,
                params: vec![],
                locals: vec![],
                return_type: Some(ValueType::BYTE),
                values: vec![ValueType::BYTE],
                instructions,
            });
        }
        verify(&program).unwrap();
        let before: Vec<_> = program
            .functions
            .iter()
            .map(|f| f.instructions.len())
            .collect();
        assert!(inline(&mut program));
        verify(&program).unwrap();
        let growth: usize = program
            .functions
            .iter()
            .zip(before)
            .map(|(f, before)| {
                let growth = f.instructions.len() - before;
                assert!(growth <= MAX_FUNCTION_GROWTH);
                growth
            })
            .sum();
        assert!(growth <= MAX_PROGRAM_GROWTH);
        // More than sixteen callers could each consume the per-function cap:
        // this run must reach the separate whole-program cap, not merely stop
        // because every individual caller ran out of space.
        assert!(growth > MAX_PROGRAM_GROWTH - MAX_FUNCTION_GROWTH);
        assert!(program.functions.iter().any(|f| {
            f.instructions
                .iter()
                .any(|i| matches!(i, Inst::Call { .. }))
        }));
    }

    #[test]
    fn result_can_reuse_an_argument_value_id() {
        let entry = Function {
            name: "entry".into(),
            params: vec![],
            locals: vec![],
            return_type: Some(ValueType::BYTE),
            values: vec![ValueType::BYTE],
            instructions: vec![
                Inst::Const { dst: 0, value: 9 },
                Inst::Call {
                    dst: Some(0),
                    function: "leaf".into(),
                    args: vec![0],
                },
                Inst::Return(Some(0)),
            ],
        };
        let mut program = Program {
            functions: vec![increment_leaf(), entry],
            roots: vec!["entry".into()],
            ..Program::default()
        };
        optimize(&mut program).unwrap();
        assert_eq!(program.functions.len(), 1);
        assert!(matches!(
            program.functions[0].instructions.as_slice(),
            [Inst::Const { value: 10, .. }, Inst::Return(_)]
        ));
    }

    #[test]
    fn indirect_argument_mutation_does_not_replace_its_parameter_snapshot() {
        let leaf = Function {
            name: "leaf".into(),
            params: vec![0, 1],
            locals: vec![
                Local {
                    name: "snapshot".into(),
                    size: 1,
                    alignment: 1,
                    volatile: false,
                },
                Local {
                    name: "pointer".into(),
                    size: 2,
                    alignment: 1,
                    volatile: false,
                },
            ],
            return_type: Some(ValueType::BYTE),
            values: vec![
                ValueType::WORD,
                ValueType::WORD,
                ValueType::WORD,
                ValueType::BYTE,
                ValueType::BYTE,
            ],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Local(0),
                },
                Inst::Address {
                    dst: 1,
                    address: Address::Local(1),
                },
                Inst::Load {
                    dst: 2,
                    address: 1,
                    volatile: false,
                },
                Inst::Const { dst: 3, value: 99 },
                Inst::Store {
                    address: 2,
                    src: 3,
                    volatile: false,
                },
                Inst::Load {
                    dst: 4,
                    address: 0,
                    volatile: false,
                },
                Inst::Return(Some(4)),
            ],
        };
        let entry = Function {
            name: "entry".into(),
            params: vec![],
            locals: vec![],
            return_type: Some(ValueType::BYTE),
            values: vec![ValueType::BYTE, ValueType::WORD, ValueType::BYTE],
            instructions: vec![
                Inst::Const { dst: 0, value: 7 },
                Inst::Address {
                    dst: 1,
                    address: Address::Value(0),
                },
                Inst::Call {
                    dst: Some(2),
                    function: "leaf".into(),
                    args: vec![0, 1],
                },
                Inst::Return(Some(2)),
            ],
        };
        let mut program = Program {
            functions: vec![leaf, entry],
            roots: vec!["entry".into()],
            ..Program::default()
        };
        optimize(&mut program).unwrap();
        assert_eq!(program.functions.len(), 1);
        let instructions = &program.functions[0].instructions;
        assert!(!instructions.iter().any(|i| matches!(i, Inst::Call { .. })));
        let (pointer, argument) = instructions
            .iter()
            .find_map(|i| match i {
                Inst::Address {
                    dst,
                    address: Address::Value(value),
                } => Some((*dst, *value)),
                _ => None,
            })
            .unwrap();
        let local_addresses: HashMap<_, _> = instructions
            .iter()
            .filter_map(|i| match i {
                Inst::Address {
                    dst,
                    address: Address::Local(local),
                } => Some((*dst, *local)),
                _ => None,
            })
            .collect();
        let (snapshot_at, snapshot_local) = instructions
            .iter()
            .enumerate()
            .find_map(|(position, i)| match i {
                Inst::Store { address, src, .. } if *src == argument => {
                    local_addresses.get(address).map(|local| (position, *local))
                }
                _ => None,
            })
            .expect("argument must be copied before it can change through its address");
        let mutation_at = instructions
            .iter()
            .position(|i| matches!(i, Inst::Store { address, .. } if *address == pointer))
            .unwrap();
        let Some(Inst::Return(Some(result))) = instructions.last() else {
            panic!("missing returned parameter snapshot");
        };
        let (read_at, read_local) = instructions
            .iter()
            .enumerate()
            .find_map(|(position, i)| match i {
                Inst::Load { dst, address, .. } if dst == result => {
                    local_addresses.get(address).map(|local| (position, *local))
                }
                _ => None,
            })
            .expect("return must read the saved parameter, not its mutated argument");
        assert_eq!(snapshot_local, read_local);
        assert!(snapshot_at < mutation_at && mutation_at < read_at);
    }
}
