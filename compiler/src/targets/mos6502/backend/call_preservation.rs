//! Selected native bodies determine which CPU bytes a caller may keep.
//! Work in reverse activation order, so every summary describes the callee
//! that will actually ship, including its own new register allocations.
//! Later outlining only moves unchanged instruction sequences into leaves
//! and replaces JSR/RTS pairs by equivalent tail jumps.
use super::*;
use crate::machine::{Flow, MemoryEffect, StateSet};
use register_alloc::{Facts, Location};
use register_liveness::{Analysis, CallSummary};

fn summarize(live: &Analysis, facts: &Facts, base: usize) -> CallSummary {
    let mut preserved = StateSet::A | StateSet::X | StateSet::Y;
    let mut isolated = true;
    for effect in &live.effects {
        // Count even writes on alternative exits and instructions following
        // conditional branches. Missing targets or syntax invalidate all facts.
        if !effect.known {
            return CallSummary::default();
        }
        preserved = preserved.without(effect.writes);
        isolated &= if effect.flow == Flow::Call {
            effect.isolated_call
        } else if matches!(
            effect.memory,
            MemoryEffect::None | MemoryEffect::Stack { .. }
        ) {
            true
        } else {
            match facts.access(effect) {
                Some(Location::Frame(byte)) => byte >= base,
                Some(Location::Other) => true,
                // The frame proof covers the target. The two bytes
                // supplying the address must belong to this activation.
                None => facts.indirect_frame_pointer(effect).is_some(),
            }
        };
    }
    CallSummary {
        preserved,
        isolated,
        ..CallSummary::default()
    }
}

/// Analyze the emitted leaf, including its optional prefix. Every entry
/// uses the same suffix. Inputs depend on the point of entry, but registers
/// preserved by the entire kernel survive every call. With no frame facts
/// only compiler scratch and the hardware stack can establish isolation.
pub(super) fn call_effects(program: &Program) -> CallEffects {
    let mut calls = CallEffects {
        inputs: abi::call_inputs(program),
        ..Default::default()
    };
    if !program.functions.iter().any(|f| {
        f.instructions
            .iter()
            .any(|i| matches!(i, Inst::BcdAdd { .. }))
    }) {
        return calls;
    }
    let mut text = String::new();
    helpers::bcd_add_byte(&mut text, true);
    let body: Vec<_> = text.lines().map(str::to_owned).collect();
    let live = register_liveness::analyze(
        &body,
        &BTreeMap::new(),
        &calls.inputs,
        StateSet::A | StateSet::C | StateSet::D,
    );
    if live.effects.iter().all(|e| e.known) {
        let summary = summarize(&live, &Facts::default(), usize::MAX);
        for (at, line) in body.iter().enumerate() {
            if let Some(name @ ("__eb_bcd_increment" | "__eb_bcd_start" | "__eb_bcd_add_byte")) =
                line.strip_suffix(':')
            {
                calls
                    .inputs
                    .insert(name.into(), live.live_in[at] | StateSet::D);
                calls.summaries.insert(name.into(), summary);
            }
        }
    }
    calls
}

pub(super) fn optimize(
    program: &Program,
    frames: &[Frame],
    order: &[usize],
    calls: &CallEffects,
    bodies: &mut [selection::Choice],
    direct: &BTreeSet<String>,
) -> Option<BTreeMap<String, CallSummary>> {
    let mut changed = false;
    let mut summaries = calls.summaries.clone();
    for &id in order.iter().rev() {
        let f = &program.functions[id];
        let choice = &mut bodies[id];
        let refine = |body: &mut selection::Candidate| {
            optimize_body(
                program,
                f,
                &frames[id],
                body,
                &calls.inputs,
                &summaries,
                direct,
            )
        };
        let Some((mut summary, edited)) = refine(&mut choice.selected) else {
            continue;
        };
        changed |= edited;
        // A call can make the selector cheap to retain in a register.
        // Compare both lowerings with exactly the same callee facts. Only
        // the winning body's effects may propagate to its callers.
        if let Some(mut chain) = choice.linear.take() {
            if let Some((chain_summary, _)) = refine(&mut chain) {
                if matches!((chain.dispatch_bytes(direct), choice.selected.dispatch_bytes(direct)),
                    (Some(linear), Some(table)) if linear < table)
                {
                    choice.selected = chain;
                    summary = chain_summary;
                    changed = true;
                }
            }
        }
        summaries.insert(format!("__eb_fn_{}", f.name), summary);
    }
    changed.then_some(summaries)
}

fn optimize_body(
    program: &Program,
    f: &Function,
    frame: &Frame,
    body: &mut selection::Candidate,
    inputs: &BTreeMap<String, StateSet>,
    summaries: &BTreeMap<String, CallSummary>,
    direct: &BTreeSet<String>,
) -> Option<(CallSummary, bool)> {
    let mut changed = false;
    let name = format!("__eb_fn_{}", f.name);
    let start = body.text.find(&format!("{name}:\n"))?;
    let analyze = |lines: &[String]| {
        register_liveness::analyze_with_calls(
            lines,
            &body.switches.edges,
            inputs,
            summaries,
            abi::return_live(program, f),
        )
    };
    let mut original: Vec<_> = body.text[start..].lines().map(str::to_owned).collect();
    let mut live = analyze(&original);
    // Orient index ranges before extending lifetimes across calls. The
    // register that a callee actually preserves can then hold a caller
    // snapshot, even when it was previously used for indexing.
    let saved = register_indices::optimize(&mut original, &live, direct);
    let start = if saved == 0 {
        start
    } else {
        live = analyze(&original);
        body.text.truncate(start);
        writeln!(
            body.text,
            "; index-placement {}: {saved} bytes saved before outlining",
            f.name
        )
        .unwrap();
        let offset = body.text.len();
        writeln!(body.text, "{}", original.join("\n")).unwrap();
        changed = true;
        offset
    };
    let facts = Facts::new(program, f, frame);
    if live.effects.iter().any(|e| {
        e.flow == Flow::Call && (e.isolated_call || e.call_sets_nz || e.writes != StateSet::ALL)
    }) {
        let private = register_flow::eligible_bytes(&peephole::private_bytes(f, frame), f, frame);
        let mut lines = original.clone();
        // Recompute liveness after every rewrite. Retaining a private byte
        // across a call also requires proof of a disjoint activation.
        let update = |next: Vec<String>, live: &mut Analysis, lines: &mut Vec<String>| {
            let text = peephole::optimize(&next.join("\n"), f, frame, &body.switches.edges);
            *lines = text.lines().map(str::to_owned).collect();
            *live = analyze(lines);
        };
        let forward = |lines: &mut Vec<String>, live: &mut Analysis| {
            let retained = register_flow::optimize(lines, &private, live, program, f, frame);
            if retained.stats.bytes_saved != 0 {
                update(retained.lines, live, lines);
            }
        };
        if live.effects.iter().any(|e| e.isolated_call) {
            forward(&mut lines, &mut live);
        }
        let promoted = register_promotion::optimize(&lines, &private, &live, program, f, frame);
        if promoted.stats.bytes_promoted != 0 {
            update(promoted.lines, &mut live, &mut lines);
        }
        let allocated = register_alloc::optimize(&lines, &private, &live, program, f, frame);
        if allocated.stats.allocated_ranges != 0 {
            update(allocated.lines, &mut live, &mut lines);
        }
        let constants = register_constants::optimize(&lines, &live);
        if constants.stats.bytes_saved != 0 {
            update(constants.lines, &mut live, &mut lines);
        }
        if lines != original || live.effects.iter().any(|e| e.call_sets_nz) {
            selection::cleanup_registers(
                &mut lines,
                &mut live,
                &|arg| facts.private_byte(arg, &private),
                update,
            );
        }
        if let Some(folded) = register_countdown::optimize(
            &lines,
            &live,
            &private,
            &|e| facts.access(e),
            register_globals::ordinary_loads(f),
        ) {
            update(folded, &mut live, &mut lines);
            // Carrying the counter in X/Y can remove its last frame read.
            // Recompute private byte liveness before pricing the new loop.
            forward(&mut lines, &mut live);
        }
        if lines != original {
            let before = body.bytes();
            let previous = body.text.split_off(start);
            body.text.push_str(&lines.join("\n"));
            body.text.push('\n');
            match (before, body.bytes()) {
                (Some(old), Some(new)) if new < old => {
                    body.text.insert_str(
                        start,
                        &format!(
                            "; call-preservation {}: {} bytes saved before outlining\n",
                            f.name,
                            old - new
                        ),
                    );
                    changed = true;
                }
                _ => {
                    body.text.truncate(start);
                    body.text.push_str(&previous);
                    live = analyze(&original);
                }
            }
        }
    }
    let mut summary = summarize(&live, &facts, frame.base);
    if inputs
        .get(&name)
        .is_some_and(|mask| mask.intersects(StateSet::A))
    {
        summary.copies_of_a = register_forward::argument_copies(&live);
    }
    summary.accumulator_flags = abi::register_result(program, f) == Some(1)
        && register_forward::returns_accumulator_flags(&live);
    Some((summary, changed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_add_inputs_depend_on_the_selected_entry() {
        let p = crate::c99::compile(
            "#include <cc8b.h>\nuint16_t add(uint16_t n){return eb_bcd_add16(n,1u);}",
            &[],
            &["add".into()],
            true,
        )
        .unwrap();
        let calls = call_effects(&p);
        for (name, inputs) in [
            ("__eb_bcd_increment", StateSet::A),
            ("__eb_bcd_start", StateSet::A | StateSet::X),
            ("__eb_bcd_add_byte", StateSet::A | StateSet::X | StateSet::C),
        ] {
            assert_eq!(
                calls.inputs[name].without(StateSet::SP | StateSet::I),
                inputs | StateSet::D,
                "{name}"
            );
            assert_eq!(calls.summaries[name].preserved, StateSet::Y);
            assert!(calls.summaries[name].isolated);
        }
    }

    fn analysis(source: &str, calls: &BTreeMap<String, CallSummary>) -> Analysis {
        register_liveness::analyze_with_calls(
            &source.lines().map(str::to_owned).collect::<Vec<_>>(),
            &BTreeMap::new(),
            &BTreeMap::from([("leaf".into(), StateSet::A | StateSet::D)]),
            calls,
            StateSet::A,
        )
    }

    fn summary(source: &str, calls: &BTreeMap<String, CallSummary>) -> CallSummary {
        let p = crate::c99::compile("void entry(void){}", &[], &["entry".into()], false).unwrap();
        let frame = Frame {
            base: 8,
            size: 4,
            ..Frame::default()
        };
        summarize(
            &analysis(source, calls),
            &Facts::new(&p, &p.functions[0], &frame),
            frame.base,
        )
    }

    #[test]
    fn index_argument_is_proved_from_the_selected_code_on_every_path() {
        use StateSet as S;
        let proof = |source| register_forward::argument_copies(&analysis(source, &BTreeMap::new()));
        assert_eq!(proof("tax\nlda #1\nrts"), S::X);
        assert_eq!(proof("tax\nlda #1\ntxa\ntay\nrts"), S::X | S::Y);
        assert_eq!(proof("bcc other\ntay\nrts\nother:\ntax\ntay\nrts"), S::Y);
        for stale in [
            "tax\ninx\nrts",
            "tax\njsr leaf\nrts",
            "tax\nbcc done\ninx\ndone:\nrts",
            "tax\nbcs loop\nrts\nloop:\ninx\nrts",
            "tax\nagain:\nbcc done\ninx\nbne again\ndone:\nrts",
            "tax\nbne missing\nrts",
            "ldx #1\ntxa\nrts",
        ] {
            assert_eq!(proof(stale), S::EMPTY, "{stale}");
        }
        let leaf = CallSummary {
            copies_of_a: S::X,
            ..CallSummary::default()
        };
        let through = analysis(
            "jsr leaf\ntxa\ntay\nrts",
            &BTreeMap::from([("leaf".into(), leaf)]),
        );
        assert_eq!(register_forward::argument_copies(&through), S::X | S::Y);
    }

    #[test]
    fn byte_result_flags_require_every_normal_return() {
        let proof = |source| {
            register_forward::returns_accumulator_flags(&analysis(source, &BTreeMap::new()))
        };
        for body in [
            "lda #0\nrts",
            "bmi right\nlda #0\nrts\nright:\ntxa\nrts",
            "beq left\nlda #3\njmp done\nleft:\nlda #0\ndone:\nsta __eb_frames+8\nrts",
            "lda #4\nnext:\nsec\nsbc #1\nbne next\nrts",
            "lda #0\ncmp #7\ntay\nrts",
        ] {
            assert!(proof(body), "{body}");
        }
        for body in [
            "rts",
            "lda #4\ncmp #7\nrts",
            "bne other\nlda #1\nrts\nother:\nldx #2\nrts",
            "lda #1\nbeq here\nldx #0\nhere:\nrts",
            "lda #0\nnext:\nbeq done\ndex\nbne next\ndone:\nrts",
            "sed\nlda #$99\nclc\nadc #1\ncld\nrts",
            "plp\nadc #1\nrts",
            "lda #0\njsr unknown\nrts",
            "lda #0\nbne missing\nrts",
            "lda #0\njmp missing",
            "lda #0\nrts\nrts",
            "lda #0\nbrk",
        ] {
            assert!(!proof(body), "{body}");
        }
    }

    #[test]
    fn returned_flags_come_from_the_callee_not_the_pre_call_value() {
        let source = "lda #0\njsr leaf\nrts";
        let mut calls = BTreeMap::from([(
            "leaf".into(),
            CallSummary {
                preserved: StateSet::A | StateSet::Y,
                isolated: true,
                ..CallSummary::default()
            },
        )]);
        assert!(!register_forward::returns_accumulator_flags(&analysis(
            source, &calls
        )));
        calls.insert(
            "leaf".into(),
            CallSummary {
                accumulator_flags: true,
                ..CallSummary::default()
            },
        );
        assert!(register_forward::returns_accumulator_flags(&analysis(
            source, &calls
        )));
        assert!(!register_forward::returns_accumulator_flags(&analysis(
            "jsr leaf\nldx #0\nrts",
            &calls
        )));
        assert!(!register_forward::returns_accumulator_flags(&analysis(
            "jsr other\nrts",
            &calls
        )));
    }

    #[test]
    fn indirect_arguments_need_both_pointer_bytes_in_the_isolated_callee() {
        let p = crate::c99::compile("void entry(void){}", &[], &["entry".into()], false).unwrap();
        let frame = Frame {
            base: 8,
            size: 4,
            isolated: true,
            ..Frame::default()
        };
        let facts = Facts::new(&p, &p.functions[0], &frame);
        for (lo, safe) in [(7, false), (8, true), (10, true), (11, false)] {
            let text = format!("lda (__eb_frames+{lo}),y\nsta (__eb_frames+{lo}),y\nrts");
            let result = summarize(&analysis(&text, &BTreeMap::new()), &facts, frame.base);
            assert_eq!(result.isolated, safe, "{text}");
            assert_eq!(result.preserved, StateSet::X | StateSet::Y);
            assert!(!summary(&text, &BTreeMap::new()).isolated);
            let calls = BTreeMap::from([("leaf".into(), result)]);
            assert_eq!(summary("jsr leaf\nrts", &calls).isolated, safe);
        }
    }

    #[test]
    fn only_proved_global_accesses_exclude_ancestor_frames_across_nested_calls() {
        for (instruction, proof) in [
            ("sta (__eb_dst),y", "cc8b:global-store"),
            ("lda (__eb_src),y", "cc8b:global-load"),
            ("sta __eb_obj_table+1,x", "cc8b:global-store"),
            ("lda __eb_obj_table+2,y", "cc8b:global-load"),
        ] {
            let analyze = |suffix: &str| {
                let leaf = summary(&format!("{instruction}{suffix}\nrts"), &BTreeMap::new());
                summary("jsr leaf\nrts", &BTreeMap::from([("leaf".into(), leaf)]))
            };
            let proved = analyze(&format!(" ; {proof}"));
            assert!(proved.isolated, "{instruction}");
            for suffix in ["", &format!(" ; {proof} extra")] {
                let unknown = analyze(suffix);
                assert!(!unknown.isolated, "{instruction}{suffix}");
                assert_eq!(unknown.preserved, proved.preserved);
            }
        }
    }

    #[test]
    fn alternative_exits_nested_calls_and_abi_reads_constrain_live_registers() {
        let leaf = summary("bne other\nrts\nother:\niny\nrts", &BTreeMap::new());
        assert_eq!(leaf.preserved, StateSet::A | StateSet::X);
        assert!(leaf.isolated);
        let calls = BTreeMap::from([("leaf".into(), leaf)]);
        let middle = summary("jsr leaf\nlda #5\nrts", &calls);
        assert_eq!(middle.preserved, StateSet::X);
        assert!(middle.isolated);
        let live = analysis("jsr leaf\ntxa\nrts", &calls);
        assert_eq!(
            live.live_in[0],
            StateSet::A | StateSet::X | StateSet::SP | StateSet::D
        );
        assert!(live.effects[0].barrier);
        assert_eq!(live.effects[0].memory, MemoryEffect::Unknown);
        assert_eq!(
            live.effects[0].writes,
            StateSet::ALL.without(StateSet::A | StateSet::X)
        );
    }

    #[test]
    fn unknown_control_or_helpers_and_possible_ancestor_aliases_fail_closed() {
        for source in [
            "jsr helper\nrts",
            "jmp missing",
            "jmp (__eb_dst)",
            ".byte $99\nrts",
        ] {
            let effects = summary(source, &BTreeMap::new());
            assert_eq!(effects.preserved, StateSet::EMPTY, "{source}");
            assert!(!effects.isolated, "{source}");
        }
        for source in [
            "sta (__eb_dst),y",
            "sta $0200",
            "sta __eb_frames+7",
            "lda __eb_frames+12",
        ] {
            let effects = summary(&format!("{source}\nrts"), &BTreeMap::new());
            assert!(effects.preserved.intersects(StateSet::X), "{source}");
            assert!(!effects.isolated, "{source}");
            let outer = summary("jsr leaf\nrts", &BTreeMap::from([("leaf".into(), effects)]));
            assert!(!outer.isolated);
        }
        assert!(summary("sta __eb_frames+8\nrts", &BTreeMap::new()).isolated);
    }
}
