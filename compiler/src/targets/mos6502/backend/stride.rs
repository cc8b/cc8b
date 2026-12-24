//! Price a private pointer recurrence or a shared subscript against
//! independent multiplies and indexed accesses.
//!
//! Rebuild the typed operations before choosing a frame. This lets local
//! forwarding, the byte-stride update and the native word selector all see
//! the recurrence, and charges any longer lifetimes to the candidate.
use super::*;
use crate::c99::{copy, cse, layout::Layout, opt, stride, verify};

pub(super) type Advances = BTreeMap<String, BTreeMap<usize, copy::ObjectWindow>>;

pub(super) struct Trial {
    pub program: Program,
    pub advances: Advances,
}

impl Trial {
    /// Inlining can delete functions or rewrite callers. Reuse a priced
    /// recurrence only if the entire input body is still identical. Its
    /// instruction-indexed bounds travel with that exact replacement.
    pub(super) fn apply_unchanged(
        &self,
        baseline: &Program,
        inlined: &mut Program,
    ) -> Option<Advances> {
        let replacements: BTreeMap<_, _> = baseline
            .functions
            .iter()
            .zip(&self.program.functions)
            .filter(|(before, after)| before != after)
            .map(|(before, after)| {
                debug_assert_eq!(before.name, after.name);
                (before.name.as_str(), (before, after))
            })
            .collect();
        let mut advances = None;
        for f in &mut inlined.functions {
            let Some(&(before, after)) = replacements.get(f.name.as_str()) else {
                continue;
            };
            if f != before {
                continue;
            }
            let updates = advances.get_or_insert_with(Advances::new);
            if let Some(bounds) = self.advances.get(&f.name) {
                updates.insert(f.name.clone(), bounds.clone());
            }
            f.clone_from(after);
        }
        advances
    }
}

/// Intersect the windows of the first and last records. The preheader
/// seed can be outside the object. Only the *updated* cursor has this
/// bound, even on the first trip or a path that immediately breaks.
fn extent(walk: &stride::Walk, objects: &[Object]) -> Option<copy::ObjectWindow> {
    let object = &objects[walk.object];
    if object.read_only {
        return None;
    }
    let stride = u16::from(walk.stride);
    let before = u16::try_from(i32::from(walk.initial) + i32::from(stride)).ok()?;
    let last = before.checked_add(stride * u16::from(walk.count.checked_sub(1)?))?;
    let after = u16::try_from(object.data.len().checked_sub(usize::from(last))?).ok()?;
    Some(copy::ObjectWindow { before, after })
}

/// Pruning and local forwarding renumber values and locals, but preserve
/// labels, order and the two stores to the cursor. The first store after
/// the body label is the advance by construction. Recheck the exact update
/// before associating its proof with an instruction in the final body.
fn advance_at(f: &Function, label: Label) -> Option<usize> {
    let start = f
        .instructions
        .iter()
        .position(|i| *i == Inst::Label(label))?
        + 1;
    let body = &f.instructions[start..];
    // The original counter read can still feed an early exit or the
    // inner body. Locate the advance from its store, not the first load.
    let store = body.iter().position(|i| matches!(i, Inst::Store { .. }))?;
    let first = store.checked_sub(2)?;
    if !body[..first].iter().all(|i| {
        matches!(
            i,
            Inst::Address { .. }
                | Inst::Const { .. }
                | Inst::Load {
                    volatile: false,
                    ..
                }
                | Inst::Binary {
                    op: Binary::Add,
                    ..
                }
        )
    }) {
        return None;
    }
    let [Inst::Load {
        address,
        dst,
        volatile: false,
    }, Inst::Binary {
        op: Binary::Add,
        lhs,
        dst: next,
        ..
    }, Inst::Store {
        address: slot,
        src,
        volatile: false,
    }] = body.get(first..first + 3)?
    else {
        return None;
    };
    (address == slot && lhs == dst && src == next).then_some(start + store)
}

fn layout(program: &Program, f: &Function) -> Frame {
    Frame {
        known: address_plan(f, program, &Default::default(), &[]).known,
        ..Frame::default()
    }
}

enum Seed<'a> {
    Pointer(&'a Object, i16),
    Offset(u8),
    Displacement(ValueId),
}

/// Schedule every change against the same input. In particular, an explicit
/// pointer and a computed subscript can occur in the same counted loop.
type Edit = (std::ops::Range<usize>, Vec<Inst>);

fn apply(f: &mut Function, mut edits: Vec<Edit>) -> Option<()> {
    edits.sort_by_key(|(range, _)| std::cmp::Reverse((range.start, range.end)));
    let mut limit = f.instructions.len();
    for (range, replacement) in edits {
        if range.end > limit {
            return None;
        }
        limit = range.start;
        f.instructions.splice(range, replacement);
    }
    Some(())
}

struct Recurrence {
    pointer: ValueId,
    init: Vec<Inst>,
    advance: Vec<Inst>,
}

fn recurrence(f: &mut Function, slot: LocalId, stride: u8, start: Seed<'_>) -> Recurrence {
    let mut fresh = |ty| {
        f.values.push(ty);
        f.values.len() - 1
    };
    let ty = match start {
        Seed::Pointer(..) => ValueType::WORD,
        Seed::Offset(_) | Seed::Displacement(_) => ValueType::BYTE,
    };
    let pointer = fresh(ValueType::WORD);
    let seed = fresh(ty);
    let step = fresh(ty);
    let current = fresh(ty);
    let next = fresh(ty);

    // Only the incoming fallthrough reaches the seed. A head update starts
    // one stride early. A latch update starts at the first record.
    let mut init = vec![Inst::Address {
        dst: pointer,
        address: Address::Local(slot),
    }];
    match start {
        Seed::Pointer(object, initial) => {
            let base = fresh(ty);
            let offset = fresh(ty);
            init.extend([
                Inst::Address {
                    dst: base,
                    address: Address::Global(object.name.clone()),
                },
                Inst::Const {
                    dst: offset,
                    value: u32::from(initial.unsigned_abs()),
                },
                Inst::Binary {
                    dst: seed,
                    op: if initial < 0 {
                        Binary::Sub
                    } else {
                        Binary::Add
                    },
                    lhs: base,
                    rhs: offset,
                },
            ]);
        }
        Seed::Offset(first) => init.push(Inst::Const {
            dst: seed,
            value: u32::from(first),
        }),
        Seed::Displacement(src) => {
            init.push(Inst::Cast {
                dst: seed,
                src,
                boolean: false,
            });
        }
    }
    init.extend([
        Inst::Store {
            address: pointer,
            src: seed,
            volatile: false,
        },
        Inst::Const {
            dst: step,
            value: u32::from(stride),
        },
    ]);

    let advance = vec![
        Inst::Load {
            dst: current,
            address: pointer,
            volatile: false,
        },
        Inst::Binary {
            dst: next,
            op: Binary::Add,
            lhs: current,
            rhs: step,
        },
        Inst::Store {
            address: pointer,
            src: next,
            volatile: false,
        },
    ];
    Recurrence {
        pointer,
        init,
        advance,
    }
}

fn indexed(f: &mut Function, walk: stride::Walk, seed: Seed<'_>) -> [Edit; 2] {
    let mut r = recurrence(f, walk.slot, walk.stride, seed);
    // The store consumes only the sum, permitting an in-place increment.
    // Recreate the original address result for every subsequent user.
    r.advance.push(Inst::Load {
        dst: walk.result,
        address: r.pointer,
        volatile: false,
    });
    [
        (walk.head..walk.head, r.init),
        (walk.address.start..walk.address.end + 1, r.advance),
    ]
}

/// Keep a byte displacement beside the counter. Zero on entry, then
/// advance at the latch. Only the unused final update may wrap.
fn displacement(f: &mut Function, offset: stride::Offset) -> [Edit; 3] {
    let slot = f.locals.len();
    f.locals.push(Local {
        name: format!("offset{slot}"),
        size: 1,
        alignment: 1,
        volatile: false,
    });
    let r = recurrence(f, slot, offset.stride, Seed::Offset(0));
    let src = f.values.len();
    f.values.push(ValueType::BYTE);
    let read = vec![
        Inst::Load {
            dst: src,
            address: r.pointer,
            volatile: false,
        },
        // Carry the counted bound on the byte so the normal cast and
        // absolute-index proofs still see a single word consumer.
        Inst::Refine {
            value: src,
            lo: 0,
            hi: i64::from(offset.maximum),
        },
        Inst::Cast {
            dst: offset.product,
            src,
            boolean: false,
        },
    ];
    [
        (offset.head..offset.head, r.init),
        (offset.at..offset.at + 1, read),
        (offset.update..offset.update, r.advance),
    ]
}

fn explicit(f: &mut Function, cursor: copy::relative::Cursor) -> Vec<Edit> {
    if let Some(delta) = cursor.offset {
        // Retain the original seed and update positions for a dynamic
        // entry. The update after the last use may wrap, but the closed
        // cursor proof rules out any subsequent observation of its value.
        let r = recurrence(f, cursor.slot, cursor.stride, Seed::Displacement(delta));
        return vec![
            (cursor.init..cursor.init + 1, r.init),
            (cursor.update..cursor.update + 1, r.advance),
        ];
    }
    let r = recurrence(
        f,
        cursor.slot,
        cursor.stride,
        Seed::Offset(cursor.stride.wrapping_neg()),
    );
    // Only the private stores move. Compute the next offset on entry to
    // an executed trip so the index is available for its first field.
    // No exit or header test observes the slot. Leave any shared operands
    // at their original positions for the normal word rewrite and pruning.
    let entry = cursor.body + 1;
    vec![
        (cursor.init..cursor.init + 1, Vec::new()),
        (cursor.head..cursor.head, r.init),
        (entry..entry, r.advance),
        (cursor.update..cursor.update + 1, Vec::new()),
    ]
}

#[cfg(test)]
pub(super) fn candidate(program: &Program, proofs: &mut copy::ProofCache) -> Option<Trial> {
    candidate_with_stores(program, proofs, &[]).map(|(trial, _)| trial)
}

/// Shared products and byte offsets need no separate pointer bounds.
/// Price them as scalar forwarding, independently of pointer walks.
pub(super) fn alternatives(
    program: &Program,
    proofs: &mut copy::ProofCache,
    stores: &[Vec<bool>],
) -> (Option<Program>, Option<Trial>) {
    let Some((trial, walks)) = candidate_with_stores(program, proofs, stores) else {
        return (opt::forwarded_locals(program), None);
    };
    if walks.is_empty() {
        return (Some(trial.program), None);
    }
    let mut scalar = opt::forwarded_locals(program);
    // Share a scalar-only edit even if a different function has a
    // cursor. Pricing it twice can induce additional mixed layouts.
    for (id, f) in trial.program.functions.iter().enumerate() {
        if !walks.contains(&id) && f != &scalar.as_ref().unwrap_or(program).functions[id] {
            scalar.get_or_insert_with(|| program.clone()).functions[id].clone_from(f);
        }
    }
    (scalar, Some(trial))
}

fn candidate_with_stores(
    program: &Program,
    proofs: &mut copy::ProofCache,
    stores: &[Vec<bool>],
) -> Option<(Trial, BTreeSet<usize>)> {
    let mut trial = None;
    let mut labels = Vec::new();
    let mut bounded = None;
    let mut cursors = BTreeSet::new();
    for (id, f) in program.functions.iter().enumerate() {
        let products = f
            .instructions
            .iter()
            .filter(|i| stride::is_product(i))
            .count();
        if products == 0 || !copy::direct_locals(f) {
            continue;
        }
        let global = stores.get(id).filter(|s| s.len() == f.instructions.len());
        let (mut walks, mut offsets) = stride::plans(
            program,
            f,
            &layout(program, f),
            global.map_or(&[], Vec::as_slice),
        );
        // The counter and the cursor must survive every instruction in
        // the loop, including indirect writes in any reachable callee.
        let isolated = bounded
            .get_or_insert_with(|| proofs.bounded_writes(program))
            .contains(&f.name);
        if !isolated {
            walks.clear();
            if global.is_none() {
                continue;
            }
        }
        // A byte step in zero page costs ten cycles (CLC/LDA/ADC/STA).
        // Prefer cheap shifts and keep a single scalar lowering per loop.
        offsets.retain(|o| {
            walks.is_empty() && 2 * o.stride.ilog2() + 3 * (o.stride.count_ones() - 1) > 10
        });
        if walks.is_empty() && products < 2 && offsets.is_empty() {
            continue;
        }
        let mut out = f.clone();
        let has_walk = !walks.is_empty();
        if has_walk {
            cursors.insert(id);
            let mut edits = Vec::new();
            for walk in walks.into_iter().rev() {
                if let Some(bound) = extent(&walk, &program.objects) {
                    labels.push((id, walk.body, bound));
                }
                let seed = Seed::Pointer(&program.objects[walk.object], walk.initial);
                edits.extend(indexed(&mut out, walk, seed));
            }
            apply(&mut out, edits)?;
        }
        // Local rewrites change instruction positions. Use per-site
        // proofs only when no walk has been substituted.
        let shared = products > 1
            && cse::reuse_products(program, &mut out, |at| {
                isolated || !has_walk && global.is_some_and(|g| g[at])
            });
        // Product sharing preserves positions. Apply these scalar edits
        // together without scheduling another walk or layout alternative.
        let mut edits = Vec::new();
        for offset in offsets {
            if !matches!(out.instructions[offset.at], Inst::Copy { .. }) {
                edits.extend(displacement(&mut out, offset));
            }
        }
        if !edits.is_empty() {
            apply(&mut out, edits)?;
        } else if !has_walk && !shared {
            continue;
        }
        opt::prune_values(&mut out).ok()?;
        trial.get_or_insert_with(|| program.clone()).functions[id] = out;
    }
    let trial = trial?;
    verify::verify(&trial).ok()?;
    let program = opt::forwarded_locals(&trial).unwrap_or(trial);
    let mut advances = Advances::new();
    for (id, label, bound) in labels {
        let f = &program.functions[id];
        if let Some(at) = advance_at(f, label) {
            advances
                .entry(f.name.clone())
                .or_default()
                .insert(at, bound);
        }
    }
    Some((Trial { program, advances }, cursors))
}

/// Narrow the call interface and the matching record walks together.
/// An unrelated function retains its chosen body and instruction-specific
/// bounds. Rewriting either invalidates those instruction positions.
pub(super) fn relative_arguments(
    program: &Program,
    proofs: &mut copy::ProofCache,
    windows: &global_writes::ProgramBounds,
    selected: Option<(&Program, &Advances)>,
) -> Option<Trial> {
    let graph = call_graph(program).ok()?;
    let isolated = windows.isolated(program, &graph);
    let plan = copy::relative::Plan::analyze(program, proofs, &isolated, &graph.private);
    let facts = proofs.selection_facts(program, None);
    let mut trial = None;
    let mut affected = BTreeSet::new();
    for (id, source) in program.functions.iter().enumerate() {
        let mut frame = None;
        let existing = if isolated[id] {
            plan.existing_cursors(source, facts, |value| {
                let frame = frame.get_or_insert_with(|| layout(program, source));
                let (object, offset) = frame.object_address(program, value)?;
                Some((object, u16::try_from(offset).ok()?))
            })
        } else {
            Vec::new()
        };
        if existing.is_empty() && !plan.affects(source) {
            continue;
        }
        affected.insert(id);
        let f = &mut trial.get_or_insert_with(|| program.clone()).functions[id];
        let mut cursors = BTreeMap::new();
        let mut edits = Vec::new();
        if source.instructions.iter().any(stride::is_product) {
            let frame = frame.get_or_insert_with(|| layout(program, source));
            for walk in stride::walks(program, source, frame).into_iter().rev() {
                if let Some(base) = plan.cursor(source, &walk) {
                    if cursors.insert(walk.slot, base).is_some() {
                        return None;
                    }
                    let seed = Seed::Offset(walk.stride.wrapping_neg());
                    edits.extend(indexed(f, walk, seed));
                }
            }
        }
        for cursor in existing {
            if cursors.insert(cursor.slot, cursor.region).is_some() {
                return None;
            }
            edits.extend(explicit(f, cursor));
        }
        apply(f, edits)?;
        plan.rewrite(f, cursors)?;
        opt::prune_values(f).ok()?;
    }
    let trial = trial?;
    verify::verify(&trial).ok()?;
    let mut program = opt::forwarded_locals(&trial).unwrap_or(trial);
    let mut advances = Advances::new();
    if let Some((previous, bounds)) = selected {
        advances.clone_from(bounds);
        for (id, (f, old)) in program
            .functions
            .iter_mut()
            .zip(&previous.functions)
            .enumerate()
        {
            if affected.contains(&id) {
                advances.remove(&f.name);
            } else {
                f.clone_from(old);
            }
        }
    }
    Some(Trial { program, advances })
}

/// Mix only function bodies. The call graph and signatures of these
/// alternatives agree, but frame layout and generated code do not.
pub(super) fn retain_smaller(
    walks: &mut Trial,
    baseline: &Program,
    sizes: &[Option<usize>],
    original: &[Option<usize>],
) -> bool {
    let mut kept = false;
    let mut restored = false;
    for ((f, old), (&size, &prior)) in walks
        .program
        .functions
        .iter_mut()
        .zip(&baseline.functions)
        .zip(sizes.iter().zip(original))
    {
        debug_assert_eq!(f.name, old.name);
        if f == old {
            continue;
        }
        if matches!((size, prior), (Some(a), Some(b)) if a <= b) {
            kept = true;
        } else {
            walks.advances.remove(&f.name);
            *f = old.clone();
            restored = true;
        }
    }
    kept && restored
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative(source: &str, roots: &[&str]) -> Option<Program> {
        let roots: Vec<_> = roots.iter().map(|s| s.to_string()).collect();
        let p = crate::c99::compile(source, &[], &roots, true).unwrap();
        let mut proofs = copy::ProofCache::default();
        let windows = global_writes::ProgramBounds::analyze(&p, &mut proofs);
        let result = relative_arguments(&p, &mut proofs, &windows, None)?;
        verify::verify(&result.program).unwrap();
        Some(result.program)
    }

    #[test]
    fn byte_steps_share_scalar_forwarding_and_need_a_closed_bounded_loop() {
        let source = include_str!("../../../../tests/fixtures/record_step.c");
        let check = |source: &str, prove: bool, expected: Option<i64>| {
            let p = crate::c99::compile(source, &[], &["place".into()], true).unwrap();
            let frames = super::super::frames(&p).unwrap();
            let stores: Vec<_> = global_writes::test_plans(&p, &frames)
                .into_iter()
                .map(|a| a.stores)
                .collect();
            let (scalar, pointers) = alternatives(
                &p,
                &mut copy::ProofCache::default(),
                if prove { &stores } else { &[] },
            );
            assert!(
                pointers.is_none(),
                "scalar steps must not add a pointer trial"
            );
            let lowered = scalar.as_ref().unwrap_or(&p);
            verify::verify(lowered).unwrap();
            let step = lowered.functions[0]
                .instructions
                .iter()
                .find_map(|i| match i {
                    Inst::Refine { lo: 0, hi, .. } => Some(*hi),
                    _ => None,
                });
            assert_eq!(step, expected, "{source}");
        };
        check(source, true, Some(252)); // The unused final step wraps to 17.
        check(source, false, None);
        check(&source.replace("13", "14"), true, None);
        check(&source.replace("gap[19]", "gap[6]"), true, None);
        for effect in ["++i;", "if (seed == i) break;", "*alias = i;"] {
            let changed = source
                .replace("place(uint8_t seed)", "place(uint8_t seed, uint8_t *alias)")
                .replace("i - seed;", &format!("i - seed; {effect}"));
            check(&changed, true, None);
        }
    }

    #[test]
    fn every_call_must_share_one_private_byte_interval() {
        for (later, before, update, accepted) in [
            ("rows + 510", "", "", true),
            ("rows + 511", "", "", false),
            ("other + 255", "", "", false),
            ("rows + 510", "if (*raw) return 0;", "", false),
            ("rows + 510", "", "if (*p) p = rows;", false),
            ("rows + 510", "", "if (((uint8_t *)&p)[1]) return 0;", false),
            (
                "rows + 510",
                "",
                "if (*(volatile uint8_t *)p) return 0;",
                false,
            ),
        ] {
            let source = format!(
                r#"
                #include <stdint.h>
                uint8_t rows[512], other[512];
                uint8_t lookup(uint8_t *p) {{
                    {update}
                    return (uint8_t)(p[0] + p[1]);
                }}
                uint8_t scan(uint8_t i, const uint8_t *raw) {{
                    {before}
                    if (i) return lookup(rows + 255);
                    return lookup({later});
                }}
                "#
            );
            let trial = relative(&source, &["scan"]);
            assert_eq!(trial.is_some(), accepted, "{source}");
            if let Some(program) = trial {
                let lookup = program
                    .functions
                    .iter()
                    .find(|f| f.name == "lookup")
                    .unwrap();
                assert_eq!(lookup.locals[lookup.params[0]].size, 1);
                let scan = program.functions.iter().find(|f| f.name == "scan").unwrap();
                assert_eq!(scan.locals[scan.params[1]].size, 2);
                assert!(relative(&source, &["scan", "lookup"]).is_none());
            }
        }
    }

    #[test]
    fn byte_cursors_require_every_slot_read_to_follow_the_update() {
        let source = include_str!("../../../../tests/fixtures/record_arguments.c");
        let shared = source
            .replace("uint8_t sum = 0;", "uint8_t sum = 0; record_t *p;")
            .replace("record_t *p = ", "p = ");
        // Comparing the final pointer observes the slot without introducing
        // an unproved memory access after the loop.
        let observed = shared.replace("return sum;", "return sum ^ (p == &samples.records[15]);");
        for (variant, width) in [(&shared, 1), (&observed, 2)] {
            let program = relative(variant, &["scan"]).unwrap();
            let scan = program.functions.iter().find(|f| f.name == "scan").unwrap();
            let slot = scan.locals.iter().find(|local| local.name == "p").unwrap();
            assert_eq!(slot.size, width, "{variant}");
        }
        // A conditional reassignment also loses the all-callers bound.
        let reassigned = shared.replace(
            "if (!p->valid)",
            "if (mask == i) p = samples.records; if (!p->valid)",
        );
        assert!(relative(&reassigned, &["scan"]).is_none());
    }

    #[test]
    fn private_pointer_steps_require_a_closed_byte_interval() {
        for (step, trips, body, exit, narrowed) in [
            // The last observed offsets are 255 and 256 respectively.
            (17, 16, "", "", true),
            (16, 17, "", "", false),
            (17, 16, "if (i == flag) break;", "", true),
            (17, 16, "if (i == flag) continue;", "", true),
            (17, 16, "", "sum ^= *p;", false),
            (17, 16, "if (flag) p = data;", "", false),
            (17, 16, "sum ^= *unknown;", "", false),
            (17, 16, "sum ^= ((uint8_t *)&p)[1];", "", false),
        ] {
            let source = format!(
                r#"
                #include <stdint.h>
                uint8_t data[300];
                uint8_t entry(uint8_t flag, const uint8_t *unknown) {{
                    uint8_t i, sum = 0;
                    const uint8_t *p = data + 5;
                    for (i = 0; i < {trips}u; p += {step}u, ++i) {{
                        {body}
                        sum ^= *p;
                    }}
                    {exit}
                    return sum;
                }}
                "#
            );
            let trial = relative(&source, &["entry"]);
            assert_eq!(trial.is_some(), narrowed, "{source}");
            if let Some(trial) = trial {
                let f = &trial.functions[0];
                assert!(f
                    .instructions
                    .iter()
                    .any(|i| { matches!(i, Inst::Refine { lo: 0, hi: 255, .. }) }));
                assert!(f.locals.iter().any(|l| l.name == "p" && l.size == 1));
            }
        }
    }

    #[test]
    fn dynamic_start_requires_a_full_displacement_and_trip_bound() {
        for (start, count, after, accepted) in [
            (15, 16, "", true),
            (30, 16, "", false), // 30 + 15 * 16 = 270
            (15, 17, "", false),
            (15, 16, "sum ^= *p;", false),
        ] {
            let source = format!(
                "#include <stdint.h>\nuint8_t rows[512];\n\
                 uint8_t scan(uint8_t offset, uint8_t n) {{\
                    uint8_t sum = 0; uint8_t *p;\
                    if (offset > {start}u || n == 0u || n > {count}u) return 0;\
                    uint8_t remaining = n; p = &rows[227] + offset;\
                    do {{ sum ^= *p; p += 16; }} while (--remaining != 0u);\
                    {after} return sum; }}"
            );
            let trial = relative(&source, &["scan"]);
            let narrowed = trial.as_ref().is_some_and(|p| {
                p.functions[0]
                    .locals
                    .iter()
                    .any(|l| l.name == "p" && l.size == 1)
            });
            assert_eq!(narrowed, accepted, "{source}");
        }
    }

    #[test]
    fn independent_cursors_can_share_a_countdown_header() {
        let source = r#"
            #include <stdint.h>
            uint8_t data[512];
            uint8_t entry(void) {
                const uint8_t *p = data, *q = data + 300;
                uint8_t left = 16, sum = 0;
                do {
                    if (*p) sum ^= *q;
                    p += 17;
                    q += 5;
                } while (--left != 0u);
                return sum;
            }
        "#;
        let program = relative(source, &["entry"]).unwrap();
        let f = &program.functions[0];
        for name in ["p", "q"] {
            let slot = f.locals.iter().find(|l| l.name == name).unwrap();
            assert_eq!(slot.size, 1, "{name}");
        }
        for span in [255, 75] {
            assert!(f
                .instructions
                .iter()
                .any(|inst| { matches!(inst, Inst::Refine { lo: 0, hi, .. } if *hi == span) }));
        }
    }

    #[test]
    fn bank_window_belongs_only_to_the_updated_cursor() {
        let source = include_str!("../../../../tests/fixtures/record_scan.c");
        let p = crate::c99::compile(source, &[], &["scan".into()], true).unwrap();
        let mut trial = candidate(&p, &mut copy::ProofCache::default()).unwrap();
        let stores = &trial.advances["scan"];
        assert_eq!(stores.len(), 1);
        let (&at, &window) = stores.first_key_value().unwrap();
        assert_eq!(
            window,
            copy::ObjectWindow {
                before: 0,
                after: 23
            }
        );
        let f = &trial.program.functions[0];
        assert!(matches!(f.instructions[at], Inst::Store { .. }));
        let frames = super::super::frames(&trial.program).unwrap();
        let fields = |available| {
            let mut advances = trial.advances.clone();
            advances
                .get_mut("scan")
                .unwrap()
                .get_mut(&at)
                .unwrap()
                .after = available;
            let bounds = global_writes::AccessBounds {
                program: &Default::default(),
                advances: &advances,
            };
            let accesses = global_writes::bounded_accesses(&trial.program, &frames, &bounds);
            accesses[0]
                .iter()
                .filter_map(|&id| match frames[0].known[id] {
                    Some(Known::Offset(_, displacement)) => Some(displacement),
                    _ => None,
                })
                .collect::<BTreeSet<_>>()
        };
        // The key is displaced 22 from the record. The payload access
        // uses displacement 15 from data, whose base is one byte later.
        assert_eq!(fields(23), BTreeSet::from([15, 22]));
        assert_eq!(fields(22), BTreeSet::from([15]));
        assert_eq!(fields(17), BTreeSet::from([15]));
        assert!(fields(16).is_empty());

        // Reverting a larger body must also drop its instruction-indexed facts.
        assert!(!retain_smaller(&mut trial, &p, &[Some(2)], &[Some(1)]));
        assert!(trial.advances.is_empty());
        assert_eq!(trial.program, p);
    }

    #[test]
    fn inlining_keeps_only_unchanged_bodies_and_their_own_cursor_bounds() {
        let source = include_str!("../../../../tests/fixtures/row_walk.c");
        let baseline = crate::c99::compile(source, &[], &["transform".into()], true).unwrap();
        let trial = candidate(&baseline, &mut copy::ProofCache::default()).unwrap();
        let mut inlined = baseline.clone();
        let advances = trial.apply_unchanged(&baseline, &mut inlined).unwrap();
        assert_eq!(inlined, trial.program);
        assert_eq!(advances, trial.advances);
        assert_eq!(advances["transform"].values().next().unwrap().after, 16);
        // A rewritten caller with exactly the same name must not acquire
        // updates or instruction indices from the original body.
        let mut changed = baseline.clone();
        changed.functions[0]
            .instructions
            .insert(0, Inst::Label(500));
        let prior = changed.clone();
        assert!(trial.apply_unchanged(&baseline, &mut changed).is_none());
        assert_eq!(changed, prior);
        changed.functions.clear();
        assert!(trial.apply_unchanged(&baseline, &mut changed).is_none());
    }

    #[test]
    fn only_an_uninterrupted_recurrence_can_overwrite_the_cursor() {
        for (limit, before, body, accepted) in [
            ("11u", "", "if (flag) break;", true),
            ("11u", "", "if (!p->tag) continue;", true),
            ("0u", "", "", false),
            ("flag", "", "", false),
            ("11u", "if (flag) continue;", "", false),
            ("11u", "", "if (flag) i += 1u;", false),
            ("11u", "", "if (flag) p = rows;", false),
            ("11u", "", "((uint8_t *)&p)[1] = flag;", false),
            ("11u", "", "*unknown = flag;", false),
            ("11u", "", "eb_poke_far(0u, (uint16_t)unknown, i);", false),
        ] {
            let source = format!(
                r#"
                #include <cc8b.h>
                typedef struct {{ uint8_t tag, payload[22]; }} Row;
                Row rows[11];
                uint8_t entry(uint8_t flag, uint8_t *unknown) {{
                    uint8_t i, total = 0;
                    Row *p;
                    for (i = 0; i < {limit}; ++i) {{
                        {before}
                        p = &rows[i];
                        {body}
                        total ^= p->payload[15];
                    }}
                    return total;
                }}
            "#
            );
            let p = crate::c99::compile(&source, &[], &["entry".into()], true).unwrap();
            let trial = candidate(&p, &mut copy::ProofCache::default());
            assert_eq!(trial.is_some(), accepted, "{source}");
        }
    }
}
