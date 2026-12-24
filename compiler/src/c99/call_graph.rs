//! Direct calls in caller-first order. A repeated call contributes a single
//! graph edge. The static ABI and scalar analysis share the same ordering.
use super::ir::{Inst, Program};
use std::collections::{BTreeSet, HashMap};

pub(crate) struct CallGraph {
    pub edges: Vec<BTreeSet<usize>>,
    pub order: Vec<usize>,
    /// Count repeated calls on the same edge without another IR walk.
    pub sites: Vec<CallSites>,
    pub private: Vec<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallSites {
    None,
    One(usize),
    // Four is the largest threshold used to select argument registers.
    Many(u8),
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
        let mut sites = vec![CallSites::None; count];
        for (i, f) in program.functions.iter().enumerate() {
            for inst in &f.instructions {
                if let Inst::Call { function, .. } = inst {
                    let next = *names
                        .get(function.as_str())
                        .ok_or_else(|| format!("undefined function {function}"))?;
                    sites[next] = match sites[next] {
                        CallSites::None => CallSites::One(i),
                        CallSites::One(_) => CallSites::Many(2),
                        CallSites::Many(n) => CallSites::Many((n + 1).min(4)),
                    };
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
        if order.len() != count {
            return Ok(None);
        }
        let private = program.private_functions();
        Ok(Some(Self {
            edges,
            order,
            sites,
            private,
        }))
    }
}
