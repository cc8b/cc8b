//! Direct calls in caller-first order. A repeated call contributes a single
//! graph edge. The static ABI and scalar analysis share the same ordering.
use super::ir::{Inst, Program};
use std::collections::{BTreeSet, HashMap};

pub(crate) struct CallGraph {
    pub edges: Vec<BTreeSet<usize>>,
    pub order: Vec<usize>,
}

impl CallGraph {
    /// Cycles preclude a complete order. Each consumer decides whether to
    /// fall back to local reasoning or diagnose unsupported recursion.
    pub fn acyclic(program: &Program) -> Result<Option<Self>, String> {
        let names: HashMap<_, _> = program
            .functions
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.as_str(), i))
            .collect();
        let count = program.functions.len();
        let mut edges = vec![BTreeSet::new(); count];
        let mut incoming = vec![0; count];
        for (i, f) in program.functions.iter().enumerate() {
            for inst in &f.instructions {
                if let Inst::Call { function, .. } = inst {
                    let next = *names
                        .get(function.as_str())
                        .ok_or_else(|| format!("undefined function {function}"))?;
                    if edges[i].insert(next) {
                        incoming[next] += 1;
                    }
                }
            }
        }
        let mut ready: Vec<_> = (0..count).filter(|&i| incoming[i] == 0).collect();
        let mut order = Vec::with_capacity(count);
        while let Some(i) = ready.pop() {
            order.push(i);
            for &next in &edges[i] {
                incoming[next] -= 1;
                if incoming[next] == 0 {
                    ready.push(next);
                }
            }
        }
        Ok((order.len() == count).then_some(Self { edges, order }))
    }
}
