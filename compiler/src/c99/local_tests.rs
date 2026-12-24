//! Thread a byte test through a join of assignments, e.g. a flag set by
//! several short-circuited checks. One incoming edge already knows the answer.
//! On the other paths branch on the stored snapshot instead of reloading it.
use crate::c99::ir::{Address, Function, Inst, Label, LocalId, ValueId};
use crate::c99::verify::{private_value_counts, successors};
use std::collections::BTreeMap;

struct Test {
    local: LocalId,
    yes: Label,
    no: Label,
}

impl Test {
    /// No instruction may intervene between the store and the transfer.
    fn redirect(
        &self,
        code: &[Inst],
        direct: &[Option<LocalId>],
        from: usize,
        target: Label,
    ) -> Option<(ValueId, Label, Label)> {
        let store = match code[from] {
            Inst::Store { .. } => from,
            Inst::Jump(_) | Inst::Branch { .. } => from.checked_sub(1)?,
            _ => return None,
        };
        let Inst::Store {
            address,
            src,
            volatile: false,
        } = code[store]
        else {
            return None;
        };
        if direct[address] != Some(self.local) {
            return None;
        }
        let (yes, no) = match code[from] {
            Inst::Branch { condition, yes, no } if condition == src => (
                if yes == target { self.yes } else { yes },
                if no == target { self.no } else { no },
            ),
            Inst::Branch { .. } => return None,
            _ => (self.yes, self.no),
        };
        Some((src, yes, no))
    }
}

pub(super) fn thread(f: &mut Function) -> Result<bool, String> {
    let code = &f.instructions;
    if !code.windows(2).any(|pair| {
        matches!(pair, [Inst::Store { src, .. }, Inst::Branch {condition, ..}] if src == condition)
    }) {
        return Ok(false);
    }
    let counts = private_value_counts(f);
    let mut incoming = vec![Vec::new(); code.len()];
    let mut direct = vec![None; f.values.len()];
    for (at, edges) in successors(f)?.into_iter().enumerate() {
        for to in edges {
            incoming[to].push(at);
        }
        if let Inst::Address {
            dst,
            address: Address::Local(id),
        } = code[at]
        {
            if counts[dst].0 == 1 && f.locals[id].size == 1 && !f.locals[id].volatile {
                direct[dst] = Some(id);
            }
        }
    }
    let mut edits = BTreeMap::new();
    'join: for (at, window) in code.windows(4).enumerate() {
        let [Inst::Label(_), Inst::Address { dst: ptr, .. }, Inst::Load {
            dst,
            address,
            volatile: false,
        }, Inst::Branch { condition, yes, no }] = *window
        else {
            continue;
        };
        let Some(local) = direct[ptr] else {
            continue;
        };
        if ptr != address
            || dst != condition
            || counts[ptr] != (1, 1)
            || counts[dst] != (1, 1)
            || f.values[dst].size != 1
        {
            continue;
        }
        let test = Test { local, yes, no };
        let mut changes = BTreeMap::new();
        let mut known = false;
        let mut split = false;
        // Cover every alias of this label, excluding entry and backedges.
        // Allow at most one extra branch beyond an existing fallthrough.
        for label in (0..=at).rev() {
            let Inst::Label(target) = code[label] else {
                break;
            };
            if label == 0 {
                continue 'join;
            }
            for &from in &incoming[label] {
                if matches!(code[from], Inst::Label(_)) {
                    continue;
                }
                if from >= label || edits.contains_key(&from) || changes.contains_key(&from) {
                    continue 'join;
                }
                let Some((condition, yes, no)) = test.redirect(code, &direct, from, target) else {
                    continue 'join;
                };
                if f.values[condition].size != 1 || counts[condition].0 == 0 {
                    continue 'join;
                }
                match code[from] {
                    Inst::Jump(_) if split => continue 'join,
                    Inst::Jump(_) => split = true,
                    Inst::Branch { .. } => known = true,
                    _ => (),
                }
                changes.insert(from, Inst::Branch { condition, yes, no });
            }
        }
        if known && changes.len() >= 2 {
            edits.extend(changes);
        }
    }
    if edits.is_empty() {
        return Ok(false);
    }
    // Keep stores until ordinary dead-store elimination checks all other
    // readers, including aliases. A fallthrough needs a new terminator.
    let mut result = Vec::with_capacity(code.len());
    for (at, inst) in f.instructions.drain(..).enumerate() {
        if let Some(branch) = edits.remove(&at) {
            if matches!(inst, Inst::Store { .. }) {
                result.push(inst);
            }
            result.push(branch);
        } else {
            result.push(inst);
        }
    }
    f.instructions = result;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flag() -> Function {
        let mut p = crate::c99::frontend::parse(
            "unsigned char choose(unsigned char a, unsigned char b) {
                unsigned char flag = a & 7;
                if (!flag) flag = b;
                if (flag) return 42;
                return 23;
            }",
            &["choose".into()],
        )
        .unwrap();
        crate::c99::opt::simplify(&mut p).unwrap();
        p.functions.remove(0)
    }

    #[test]
    fn a_known_edge_and_fallthrough_must_both_write_the_tested_byte() {
        let original = flag();
        let mut threaded = original.clone();
        assert!(thread(&mut threaded).unwrap());
        let mut branches = threaded.instructions.iter().filter_map(|i| match i {
            Inst::Branch { yes, no, .. } => Some((*yes, *no)),
            _ => None,
        });
        let known = branches.next().unwrap();
        let fallback = branches.next().unwrap();
        assert_eq!(known.0, fallback.0);
        assert_ne!(known.1, fallback.1);
        assert_eq!(branches.next(), Some(fallback));

        let mut volatile = original.clone();
        let last = volatile
            .instructions
            .iter_mut()
            .rfind(|i| matches!(i, Inst::Load { .. }))
            .unwrap();
        if let Inst::Load { volatile, .. } = last {
            *volatile = true;
        }
        assert!(!thread(&mut volatile).unwrap());

        let mut blocked = original.clone();
        let at = blocked
            .instructions
            .iter()
            .rposition(|i| matches!(i, Inst::Store { .. }))
            .unwrap();
        blocked.instructions.insert(
            at + 1,
            Inst::Guard {
                condition: 0,
                site: 1,
            },
        );
        assert!(!thread(&mut blocked).unwrap());

        let mut redirected = original;
        let Inst::Store { address, .. } = redirected.instructions[at] else {
            unreachable!()
        };
        let def = redirected
            .instructions
            .iter_mut()
            .find(|i| matches!(i, Inst::Address {dst, ..} if *dst == address))
            .unwrap();
        *def = Inst::Address {
            dst: address,
            address: Address::Local(0),
        };
        assert!(!thread(&mut redirected).unwrap());
    }
}
