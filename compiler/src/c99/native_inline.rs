//! Clone native inlining candidates, including branches and early returns.
//! Each call has its own parameter snapshots, local storage and label range.
//! Use the optimizer's normal value remapping so new IR operands have the
//! same meaning after cloning as they have after compaction.
use super::{copy, ir::*, opt};
use std::collections::BTreeMap;

fn next_label(f: &Function) -> Result<Label, String> {
    let mut max: Option<Label> = None;
    let mut see = |l: Label| {
        max = Some(max.map_or(l, |cur| cur.max(l)));
    };
    for inst in &f.instructions {
        match *inst {
            Inst::Label(l) | Inst::Jump(l) => see(l),
            Inst::Branch { yes, no, .. } => {
                see(yes);
                see(no);
            }
            _ => {}
        }
    }
    max.map_or(Some(0), |l| l.checked_add(1))
        .ok_or_else(|| "inline label overflow".to_owned())
}

fn expand_call(
    caller: &mut Function,
    call_index: usize,
    callee: &Function,
    tag: usize,
) -> Result<(), String> {
    let Inst::Call {
        dst: call_dst,
        args,
        ..
    } = caller.instructions[call_index].clone()
    else {
        unreachable!()
    };
    let local_base = caller.locals.len();
    let value_base = caller.values.len();
    let label_base = next_label(caller)?;
    let exit_label = label_base
        .checked_add(next_label(callee)?)
        .ok_or("inline label overflow")?;

    caller
        .locals
        .extend(callee.locals.iter().cloned().map(|mut local| {
            local.name = format!("{}__in{tag}_{}", callee.name, local.name);
            local
        }));
    caller.values.extend_from_slice(&callee.values);

    let mut expanded = Vec::with_capacity(callee.instructions.len() + callee.params.len() * 3 + 2);
    // Reuse an immutable word parameter's entry snapshot across the
    // cloned branches. This keeps a relocated address directly usable
    // when a caller's other locals have field accesses. The snapshot is
    // a fresh value even when a call redefines its own argument.
    let immutable = callee
        .params
        .iter()
        .any(|&p| callee.locals[p].size == 2)
        .then(|| copy::immutable_words(callee))
        .flatten();
    let mut snapshots = BTreeMap::new();
    for (&param_local, &arg) in callee.params.iter().zip(&args) {
        let snap_id = caller.values.len();
        caller.values.push(caller.values[arg]);
        expanded.push(Inst::Copy {
            dst: snap_id,
            src: arg,
        });
        if immutable.is_some() && callee.locals[param_local].size == 2 {
            snapshots.insert(param_local, snap_id);
        }
        let addr_id = caller.values.len();
        caller.values.push(ValueType::WORD);
        expanded.push(Inst::Address {
            dst: addr_id,
            address: Address::Local(local_base + param_local),
        });
        expanded.push(Inst::Store {
            address: addr_id,
            src: snap_id,
            volatile: false,
        });
    }

    let locals: Vec<_> = (local_base..caller.locals.len()).collect();
    let values: Vec<_> = (value_base..value_base + callee.values.len()).collect();
    let mut need_exit = false;
    for (idx, mut inst) in callee.instructions.iter().cloned().enumerate() {
        if let (
            Some(lookup),
            Inst::Load {
                dst,
                address,
                volatile: false,
            },
        ) = (&immutable, &inst)
        {
            if let Some(&snap) = lookup(*address)
                .and_then(|id| snapshots.get(&id))
                .filter(|&&v| caller.values[v] == callee.values[*dst])
            {
                expanded.push(Inst::Copy {
                    dst: values[*dst],
                    src: snap,
                });
                continue;
            }
        }

        opt::remap(&mut inst, &values, &locals);
        match &mut inst {
            Inst::Label(label) | Inst::Jump(label) => *label += label_base,
            Inst::Branch { yes, no, .. } => {
                *yes += label_base;
                *no += label_base;
            }
            Inst::Return(result) => {
                if let (Some(dst), Some(src)) = (call_dst, *result) {
                    expanded.push(if caller.values[dst] == caller.values[src] {
                        Inst::Copy { dst, src }
                    } else {
                        Inst::Cast {
                            dst,
                            src,
                            boolean: false,
                        }
                    });
                }
                if idx + 1 != callee.instructions.len() {
                    expanded.push(Inst::Jump(exit_label));
                    need_exit = true;
                }
                continue;
            }
            _ => {}
        }
        expanded.push(inst);
    }
    if need_exit {
        expanded.push(Inst::Label(exit_label));
    }
    caller
        .instructions
        .splice(call_index..=call_index, expanded);
    Ok(())
}

/// Replace calls selected by the target on a verified, acyclic call graph.
/// Targets have private linkage, nonvolatile locals and resolved contracts.
/// The target sets its budget before expanding and prices the resulting code.
pub(crate) fn inline_into_caller(
    caller: &mut Function,
    targets: &BTreeMap<String, Function>,
    tag: &mut usize,
) -> Result<bool, String> {
    let mut changed = false;
    while let Some(pos) = caller.instructions.iter().position(
        |inst| matches!(inst, Inst::Call { function, .. } if targets.contains_key(function)),
    ) {
        let name = match &caller.instructions[pos] {
            Inst::Call { function, .. } => function.clone(),
            _ => unreachable!(),
        };
        *tag += 1;
        expand_call(caller, pos, &targets[&name], *tag)?;
        changed = true;
    }
    if changed {
        opt::clean_inlined_function(caller)?;
    }
    Ok(changed)
}
