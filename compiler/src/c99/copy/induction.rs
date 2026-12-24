//! Bound a forward cursor in a counted loop.
//!
//! The bounds can prove accesses are within objects. They do not license reordering
//! loads, or assume the cursor cannot alias other globals. Both locals must
//! have one dominating initialization and one unconditional update per trip.
//! An unproved store anywhere in the function still rejects the whole proof.
use super::*;

/// The two stores and the exact load and arithmetic feeding the update.
pub(super) struct Recurrence {
    pub(super) local: LocalId,
    pub(super) init: usize,
    pub(super) read: usize,
    pub(super) binary: usize,
    pub(super) update: usize,
    pub(super) step: u32,
}

pub(super) struct Walk {
    /// Back edge target and first instruction of each executed trip.
    /// They coincide for a loop tested at its latch.
    pub(super) head: usize,
    pub(super) body: usize,
    pub(super) cursor: Recurrence,
    pub(super) last_offset: u32,
    pub(super) loads: Vec<usize>,
}

struct Counter {
    local: LocalId,
    init: usize,
    update: usize,
    body: usize,
    trips: u32,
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
    fn recurrence(&self, local: LocalId, op: Binary) -> Option<Recurrence> {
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
        Some(Recurrence {
            local,
            init,
            read,
            binary,
            update,
            step: self.constant(rhs)?,
        })
    }

    fn countdown(&self, condition: ValueId, ranges: &[Option<(u32, u32)>]) -> Option<Counter> {
        let code = &self.f.instructions;
        // The branch can consume --count directly or through a comparison
        // with zero. In either form the recurrence below must define the
        // tested value, and only the true edge may repeat the body.
        let definition = self.definitions[condition]?;
        let (lhs, test) = match code[definition] {
            Inst::Binary {
                op: Binary::Ne,
                lhs,
                rhs,
                ..
            } if definition < self.latch && self.constant(rhs)? == 0 => (lhs, definition),
            Inst::Binary {
                op: Binary::Sub, ..
            } => (condition, self.latch),
            _ => return None,
        };
        let Inst::Binary { lhs: old, .. } = code[self.definitions[lhs]?] else {
            return None;
        };
        let Inst::Load { address, .. } = code[self.definitions[old]?] else {
            return None;
        };
        let counter = self.local(address)?;
        let decrement = self.recurrence(counter, Binary::Sub)?;
        let init = decrement.init;
        if decrement.step != 1
            || self.definitions[lhs]? != decrement.binary
            || self.f.values[lhs].signed
            || decrement.binary >= test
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
        Some(Counter {
            local: counter,
            init,
            update: decrement.read,
            body: self.head,
            trips: hi,
        })
    }

    /// The header of an unsigned i < end loop executes one more time than
    /// the body. Never use the last in-bounds record to justify a read there.
    fn count_up(&self, edges: &[Vec<usize>]) -> Option<Counter> {
        let code = &self.f.instructions;
        let guard = (self.head..self.latch).find(|&at| edges[at] != [at + 1])?;
        let Inst::Branch { condition, .. } = code[guard] else {
            return None;
        };
        if edges[guard] != [guard + 1, self.latch + 1] {
            return None;
        }
        let test = self.definitions[condition]?;
        let Inst::Binary {
            op: Binary::Lt,
            lhs,
            rhs,
            ..
        } = code[test]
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
        if !(self.head < read && read < test && test < guard)
            || self.f.values[lhs] != ValueType::BYTE
            || self.f.values[rhs] != ValueType::BYTE
        {
            return None;
        }
        let local = self.local(address)?;
        let Recurrence {
            init,
            read: update,
            step,
            ..
        } = self.recurrence(local, Binary::Add)?;
        let Inst::Store { src, .. } = code[init] else {
            return None;
        };
        let start = u8::try_from(self.constant(src)?).ok()?;
        let end = u8::try_from(self.constant(rhs)?).ok()?;
        if start >= end || step != 1 || update <= guard {
            return None;
        }
        Some(Counter {
            local,
            init,
            update,
            body: guard + 1,
            trips: u32::from(end - start),
        })
    }

    fn cursors(&self, counter: Counter, edges: &[Vec<usize>], non_recursive: bool) -> Vec<Walk> {
        let code = &self.f.instructions;
        let mut found = Vec::new();

        for local in 0..self.f.locals.len() {
            if local == counter.local || self.f.locals[local].size != 2 {
                continue;
            }
            let Some(cursor) = self.recurrence(local, Binary::Add) else {
                continue;
            };
            if !non_recursive
                && (counter.init.min(cursor.init)..=self.latch)
                    .any(|i| matches!(code[i], Inst::Call { .. }))
            {
                continue;
            }
            let tail = cursor.read.min(counter.update);
            if tail < counter.body {
                continue;
            }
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
            // The load feeding the increment still sees the current record.
            // Local forwarding can reuse that same value for a field access.
            let loads = (counter.body..=tail)
                .filter(|&i| {
                    matches!(code[i], Inst::Load { address, dst, volatile: false }
                    if self.local(address) == Some(local) && self.f.values[dst].size == 2)
                })
                .collect::<Vec<_>>();
            if !loads.is_empty() {
                if let Some(last_offset) = (counter.trips - 1).checked_mul(cursor.step) {
                    found.push(Walk {
                        head: self.head,
                        body: counter.body,
                        cursor,
                        last_offset,
                        loads,
                    });
                }
            }
        }
        found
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
    if !escaped.is_empty() || direct_parameters(f, &counts, &escaped).is_none() {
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
        let head = match inst {
            Inst::Jump(_) if edges[latch][0] < latch => edges[latch][0],
            Inst::Branch { .. } if edges[latch][0] < latch && edges[latch][1] > latch => {
                edges[latch][0]
            }
            _ => continue,
        };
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
        let counter = match inst {
            Inst::Branch { condition, .. } => region.countdown(*condition, ranges),
            _ => region.count_up(&edges),
        };
        if let Some(counter) = counter {
            result.extend(region.cursors(counter, &edges, non_recursive));
        }
    }
    result
}

/// An address can advance between its initializer and a load, or stay
/// fixed while another loop indexes through it. Both cases are bounded
/// by the largest displacement from the value stored at `init`.
pub(super) struct Span {
    init: usize,
    last_offset: u32,
    loads: Vec<usize>,
}

pub(super) fn spans(f: &Function, ranges: &[Option<(u32, u32)>], non_recursive: bool) -> Vec<Span> {
    let mut spans: Vec<_> = walks(f, ranges, non_recursive)
        .into_iter()
        .map(|walk| Span {
            init: walk.cursor.init,
            last_offset: walk.last_offset,
            loads: walk.loads,
        })
        .collect();
    if !non_recursive
        || !f.locals.iter().any(|l| l.size == 2)
        || !f
            .instructions
            .iter()
            .any(|i| matches!(i, Inst::Branch { .. } | Inst::Jump(_)))
    {
        return spans;
    }
    // A row initializer can run once per outer trip. A load in the
    // inner loop always sees that trip's row, even on a back edge. The
    // write proof rejects the whole function if an alias could change it.
    for snapshot in crate::c99::opt::initialized_locals(f).unwrap_or_default() {
        if f.values[snapshot.source] != ValueType::WORD {
            continue;
        }
        // The write analysis visits instructions in listing order.
        // It cannot supply an initializer fact to an earlier load.
        let loads: Vec<_> = snapshot
            .loads
            .into_iter()
            .map(|(at, _)| at)
            .filter(|&at| at > snapshot.store)
            .collect();
        if !loads.is_empty() {
            spans.push(Span {
                init: snapshot.store,
                last_offset: 0,
                loads,
            });
        }
    }
    spans
}

#[derive(Clone)]
pub(super) struct CursorFact {
    pub bounds: Option<Bounds>,
    pub range: Option<(u32, u32)>,
}

pub(super) fn apply(
    analysis: &mut Analysis<'_>,
    at: usize,
    spans: &[Span],
    cursors: &mut BTreeMap<usize, CursorFact>,
) {
    match analysis.f.instructions[at] {
        Inst::Store { src, .. } => {
            for span in spans.iter().filter(|s| s.init == at) {
                let src_fact = &analysis.values[src].fact;
                let bounds = src_fact.bounds.clone().and_then(|mut bounds| {
                    for (_, hi) in bounds.objects.values_mut() {
                        *hi = hi.checked_add(span.last_offset)?;
                    }
                    Some(bounds)
                });
                let range = (src_fact.min <= src_fact.max)
                    .then(|| src_fact.max.checked_add(span.last_offset))
                    .flatten()
                    .filter(|&end| end <= 0xffff)
                    .map(|end| (src_fact.min, end));
                if bounds.is_some() || range.is_some() {
                    let fact = CursorFact { bounds, range };
                    for &load in &span.loads {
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
    fn pretested_walks_bound_each_body_access_including_nonzero_starts() {
        let within = |length, body: &str| {
            let source = format!(
                "#include <stdint.h>
                uint8_t cells[{length}];
                void entry(uint8_t n) {{
                    uint8_t i;
                    uint8_t *p = cells;
                    for (i = 2; i < 10; ++i) {{
                        {body}
                        p += 2;
                    }}
                }}"
            );
            let program = crate::c99::compile(&source, &[], &["entry".into()], true).unwrap();
            ProofCache::default()
                .bounded_writes(&program)
                .contains("entry")
        };
        let body = "if (p[0] == n) break; p[1] = n;";
        assert!(within(16, body));
        assert!(!within(15, body));
        assert!(within(15, "p[0] = n;"));
        for altered in [
            "if (n) ++p; p[1] = n;",
            "if (n) --i; p[1] = n;",
            "if (n) p = cells + 15; p[1] = n;",
            "p[1] = n; if (n) continue;",
            "while (n) { p[1] = n; --n; }",
        ] {
            assert!(!within(16, altered), "{altered}");
        }
    }

    #[test]
    fn pretested_walks_exclude_the_final_header_and_exit() {
        let source = "#include <stdint.h>
            uint8_t cells[16];
            void entry(void) {
                uint8_t i;
                uint8_t *p = cells;
                for (i = 0; i < 8u; ++i) {
                    p[1] = i;
                    p += 2;
                }
                *p = 0;
            }";
        let program = crate::c99::compile(source, &[], &["entry".into()], true).unwrap();
        assert!(!ProofCache::default()
            .bounded_writes(&program)
            .contains("entry"));

        let mut f = program.functions[0].clone();
        let plans = walks(&f, &[], true);
        assert_eq!(plans.len(), 1);
        // Reuse the body cursor load as a separate header read, executed
        // even on the final failing test. Only the body read has a bound.
        let mut load = f.instructions[plans[0].loads[0]].clone();
        let Inst::Load { dst, address, .. } = &mut load else {
            unreachable!()
        };
        let mut addr = f
            .instructions
            .iter()
            .find(|i| verify::destination(i) == Some(*address))
            .unwrap()
            .clone();
        let Inst::Address { dst: base, .. } = &mut addr else {
            unreachable!()
        };
        *base = f.values.len();
        *address = *base;
        *dst = *base + 1;
        f.values.extend([ValueType::WORD; 2]);
        let head = f
            .instructions
            .iter()
            .position(|i| matches!(i, Inst::Label(_)))
            .unwrap();
        f.instructions.splice(head + 1..head + 1, [addr, load]);
        let updated = walks(&f, &[], true);
        assert_eq!(updated.len(), 1);
        assert!(!updated[0].loads.contains(&(head + 2)));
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
