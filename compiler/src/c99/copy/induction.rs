//! Bound a forward cursor in a post-tested countdown loop.
//!
//! This only feeds the transitive write proof. It does not license reordering
//! loads, or assume the cursor cannot alias other globals. Both locals must
//! have one dominating initialization and one unconditional update per trip.
//! An unproved store anywhere in the function still rejects the whole proof.
use super::*;

pub(super) struct Walk {
    init: usize,
    last_offset: u32,
    loads: Vec<usize>,
}

struct Loop<'a> {
    f: &'a Function,
    definitions: &'a [Option<usize>],
    head: usize,
    latch: usize,
    setup: usize,
}

impl Loop<'_> {
    fn local(&self, address: ValueId) -> Option<LocalId> {
        match self.f.instructions[self.definitions[address]?] {
            Inst::Address {
                address: Address::Local(local),
                ..
            } => Some(local),
            _ => None,
        }
    }

    fn constant(&self, value: ValueId) -> Option<u32> {
        match self.f.instructions[self.definitions[value]?] {
            Inst::Const { value, .. } => Some(value),
            _ => None,
        }
    }

    // Return the initializer and the start of a single local += const
    // (or -= const) update. Reject even partial or volatile assignments.
    fn recurrence(&self, local: LocalId, op: Binary) -> Option<(usize, usize, ValueId, u32)> {
        let code = &self.f.instructions;
        let width = self.f.locals[local].size;
        if self.f.locals[local].volatile {
            return None;
        }
        let mut writes = (self.setup..self.latch).filter(|&i| {
            matches!(code[i], Inst::Store { address, .. } if self.local(address) == Some(local))
        });
        let init = writes.next()?;
        let update = writes.next()?;
        if init >= self.head || update <= self.head || writes.next().is_some() {
            return None;
        }
        let Inst::Store {
            src: initial,
            volatile: false,
            ..
        } = code[init]
        else {
            return None;
        };
        let Inst::Store {
            src,
            volatile: false,
            ..
        } = code[update]
        else {
            return None;
        };
        let binary = self.definitions[src]?;
        let Inst::Binary {
            op: actual,
            lhs,
            rhs,
            ..
        } = code[binary]
        else {
            return None;
        };
        let read = self.definitions[lhs]?;
        let Inst::Load {
            address,
            volatile: false,
            ..
        } = code[read]
        else {
            return None;
        };
        if actual != op
            || self.local(address) != Some(local)
            || !(self.head < read && read < binary && binary < update)
            || [initial, src, lhs, rhs]
                .iter()
                .any(|&v| self.f.values[v].size != width)
        {
            return None;
        }
        Some((init, read, src, self.constant(rhs)?))
    }

    fn walk(
        &self,
        condition: ValueId,
        ranges: &[Option<(u32, u32)>],
        edges: &[Vec<usize>],
        non_recursive: bool,
    ) -> Vec<Walk> {
        let Some(walks) = self.walk_inner(condition, ranges, edges, non_recursive) else {
            return Vec::new();
        };
        walks
    }

    fn walk_inner(
        &self,
        condition: ValueId,
        ranges: &[Option<(u32, u32)>],
        edges: &[Vec<usize>],
        non_recursive: bool,
    ) -> Option<Vec<Walk>> {
        let code = &self.f.instructions;
        let test = self.definitions[condition]?;
        let Inst::Binary {
            op: Binary::Ne,
            lhs,
            rhs,
            ..
        } = code[test]
        else {
            return None;
        };
        if self.constant(rhs)? != 0 || test >= self.latch {
            return None;
        }
        let Inst::Binary { lhs: old, .. } = code[self.definitions[lhs]?] else {
            return None;
        };
        let Inst::Load { address, .. } = code[self.definitions[old]?] else {
            return None;
        };
        let counter = self.local(address)?;
        let (init, decrement, result, amount) = self.recurrence(counter, Binary::Sub)?;
        if amount != 1
            || result != lhs
            || self.f.values[lhs].signed
            || self.definitions[lhs]? >= test
        {
            return None;
        }
        let Inst::Store { src, .. } = code[init] else {
            return None;
        };
        let def = self.definitions[src]?;
        if !(self.setup..init).contains(&def) {
            return None;
        }
        let (lo, hi) = ranges
            .get(def)
            .copied()
            .flatten()
            .or_else(|| self.constant(src).map(|c| (c, c)))?;
        // A zero initial value would traverse an entire unsigned modulus.
        if lo == 0 || hi < lo {
            return None;
        }
        let cnt_init = init;
        let mut found = Vec::new();

        for local in 0..self.f.locals.len() {
            if local == counter || self.f.locals[local].size != 2 {
                continue;
            }
            let Some((init, advance, _, stride)) = self.recurrence(local, Binary::Add) else {
                continue;
            };
            if !non_recursive
                && (cnt_init.min(init)..=self.latch).any(|i| matches!(code[i], Inst::Call { .. }))
            {
                continue;
            }
            let tail = advance.min(decrement);
            // Only forward edges in the body. Exactly one entry via setup.
            // Paths may leave early, but no edge can skip part of the latch.
            let mut cfg_ok = true;
            for (from, targets) in edges.iter().enumerate() {
                for &to in targets {
                    if from == self.latch && to == self.head {
                        continue;
                    }
                    if (self.setup..self.latch).contains(&from)
                        && (from < self.head || from >= tail)
                        && to != from + 1
                    {
                        cfg_ok = false;
                        break;
                    }
                    if (self.setup + 1..=self.latch).contains(&to)
                        && to != from + 1
                        && !(self.head < from && from < to && to <= tail)
                    {
                        cfg_ok = false;
                        break;
                    }
                }
                if !cfg_ok {
                    break;
                }
            }
            if !cfg_ok {
                continue;
            }
            let loads = (self.head..tail)
                .filter(|&i| {
                    matches!(code[i], Inst::Load { address, dst, volatile: false }
                    if self.local(address) == Some(local) && self.f.values[dst].size == 2)
                })
                .collect::<Vec<_>>();
            if !loads.is_empty() {
                if let Some(last_offset) = (hi - 1).checked_mul(stride) {
                    found.push(Walk {
                        init,
                        last_offset,
                        loads,
                    });
                }
            }
        }
        (!found.is_empty()).then_some(found)
    }
}

pub(super) fn walks(f: &Function, ranges: &[Option<(u32, u32)>], non_recursive: bool) -> Vec<Walk> {
    if (ranges.is_empty() && f.instructions.is_empty())
        || !f
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Branch { .. }))
        || f.instructions
            .iter()
            .any(|i| matches!(i, Inst::FarStore { .. } | Inst::Vram { .. }))
    {
        return vec![];
    }
    let (counts, escaped) = metadata(f);
    if !escaped.is_empty() || !bounded_local_accesses(f, &counts, &escaped) {
        return vec![];
    }
    let Ok(edges) = verify::successors(f) else {
        return vec![];
    };
    let mut definitions = vec![None; f.values.len()];
    for (at, inst) in f.instructions.iter().enumerate() {
        if let Some(dst) = verify::destination(inst) {
            if counts[dst] == 1 {
                definitions[dst] = Some(at);
            }
        }
    }
    let mut result = vec![];
    for (latch, inst) in f.instructions.iter().enumerate() {
        let Inst::Branch { condition, .. } = inst else {
            continue;
        };
        let head = edges[latch][0];
        if head >= latch || edges[latch][1] <= latch {
            continue;
        }
        let setup = f.instructions[..head]
            .iter()
            .rposition(|i| {
                matches!(
                    i,
                    Inst::Label(_)
                        | Inst::Jump(_)
                        | Inst::Branch { .. }
                        | Inst::Return(_)
                        | Inst::Trap { .. }
                )
            })
            .map_or(0, |i| i + 1);
        let region = Loop {
            f,
            definitions: &definitions,
            setup,
            head,
            latch,
        };
        result.extend(region.walk(*condition, ranges, &edges, non_recursive));
    }
    result
}

#[derive(Clone)]
pub(super) struct CursorFact {
    pub bounds: Option<Bounds>,
    pub range: Option<(u32, u32)>,
}

pub(super) fn apply(
    analysis: &mut Analysis<'_>,
    at: usize,
    walks: &[Walk],
    cursors: &mut BTreeMap<usize, CursorFact>,
) {
    match analysis.f.instructions[at] {
        Inst::Store { src, .. } => {
            for walk in walks.iter().filter(|w| w.init == at) {
                let src_fact = &analysis.values[src].fact;
                let bounds = src_fact.bounds.clone().and_then(|mut bounds| {
                    for (_, hi) in bounds.objects.values_mut() {
                        *hi = hi.checked_add(walk.last_offset)?;
                    }
                    Some(bounds)
                });
                let range = (src_fact.min <= src_fact.max)
                    .then(|| src_fact.max.checked_add(walk.last_offset))
                    .flatten()
                    .filter(|&end| end <= 0xffff)
                    .map(|end| (src_fact.min, end));
                if bounds.is_some() || range.is_some() {
                    let fact = CursorFact { bounds, range };
                    for &load in &walk.loads {
                        cursors.insert(load, fact.clone());
                    }
                }
            }
        }
        Inst::Load { dst, .. } => {
            if let Some(cursor) = cursors.get(&at) {
                if let Some(bounds) = &cursor.bounds {
                    analysis.values[dst].fact.bounds = Some(bounds.clone());
                }
                if let Some((lo, hi)) = cursor.range {
                    analysis.values[dst].fact.min = lo;
                    analysis.values[dst].fact.max = hi;
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounded(length: u16, guard: &str, body: &str) -> bool {
        let source = format!(
            "#include <stdint.h>
            uint8_t cells[{length}];
            void entry(uint8_t n) {{
                {guard}
                uint8_t left = (uint8_t)(9u - n);
                uint8_t *p = cells;
                do {{
                    {body}
                    p += 2;
                }} while (--left != 0u);
            }}"
        );
        let program = crate::c99::compile(&source, &[], &["entry".into()], true).unwrap();
        ProofCache::default()
            .bounded_writes(&program)
            .contains("entry")
    }

    #[test]
    fn count_zero_wrap_and_last_store_width_are_checked() {
        let guard = "if (n >= 9u) return;";
        assert!(bounded(18, guard, "if (*p != 0u) p[1] = n;"));
        assert!(bounded(17, guard, "if (*p != 0u) *p = n;"));
        assert!(!bounded(17, guard, "if (*p != 0u) p[1] = n;"));
        assert!(!bounded(16, guard, "if (*p != 0u) *p = n;"));
        assert!(!bounded(18, "if (n > 9u) return;", "*p = n;"));
    }

    #[test]
    fn extra_assignments_and_secondary_loop_entries_cannot_supply_a_trip_bound() {
        for body in [
            "if (n) ++p; *p = n;",
            "if (n) ++left; *p = n;",
            "if (n) left = 0u; *p = n;",
            "if (n) p = cells + 17u; *p = n;",
            "while (n) { ++p; --n; } *p = n;",
        ] {
            assert!(!bounded(18, "if (n >= 9u) return;", body), "{body}");
        }
    }
}
