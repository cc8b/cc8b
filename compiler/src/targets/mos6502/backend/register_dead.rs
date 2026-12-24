//! Delete selected CPU computations whose complete results are dead.
//!
//! Only a direct load of a proved private, nonvolatile byte can lose
//! a memory effect. Preserve user reads, writes, stack traffic and control flow. Each
//! decision uses the original CFG liveness, so deleting several instructions
//! together is conservative. A caller can reanalyze to expose another layer.
use super::register_constants::immediate;
use super::register_liveness::{Analysis, LineEffects};
use crate::machine::{Cost, Flow, Instruction, MemoryEffect, Opcode, Operand, StateSet};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub instructions_removed: usize,
    pub bytes_saved: usize,
    /// Static instruction cycles; execution frequency is deliberately unknown.
    pub cycles_saved: usize,
}

pub(super) struct Output {
    pub lines: Vec<String>,
    pub stats: Stats,
}

impl Stats {
    fn removed(&mut self, cost: Cost) {
        self.instructions_removed += 1;
        self.bytes_saved += cost.bytes as usize;
        self.cycles_saved += cost.cycles.unwrap_or(0) as usize;
    }
}

/// Use the minimum size and timing for a private byte. A frame which
/// spills into absolute memory saves an additional byte and cycle.
fn cost(effect: &LineEffects) -> Option<Cost> {
    let opcode = effect.opcode?;
    let operand = if effect.memory != MemoryEffect::None {
        Operand::ZeroPage(0)
    } else if effect.operand.starts_with('#') {
        Operand::Immediate(0)
    } else if matches!(
        opcode,
        Opcode::Asl | Opcode::Lsr | Opcode::Rol | Opcode::Ror
    ) && (effect.operand.is_empty() || effect.operand == "a")
    {
        Operand::Accumulator
    } else if effect.operand.is_empty() {
        Operand::Implied
    } else {
        return None;
    };
    Instruction { opcode, operand }.cost().ok()
}

pub(super) fn optimize(
    lines: &[String],
    analysis: &Analysis,
    private: &impl Fn(&str) -> bool,
) -> Output {
    let mut output = Output {
        lines: lines.to_vec(),
        stats: Stats::default(),
    };
    let n = lines.len();
    if analysis.effects.len() != n
        || analysis.successors.len() != n
        || analysis.live_in.len() != n
        || analysis.live_out.len() != n
        || analysis.successors.iter().flatten().any(|&next| next >= n)
    {
        return output;
    }
    output.lines.clear();
    let binary = analysis.binary_arithmetic();
    let mut flags = StateSet::EMPTY;
    for (at, line) in lines.iter().enumerate() {
        let effect = &analysis.effects[at];
        // A neutral mask leaves A intact. A transfer still writes its
        // destination, but neither operation changes N/Z if those flags
        // already describe the source. Use only retained producers.
        use Opcode::*;
        let (mut changed, source) = match (effect.opcode, immediate(&effect.operand)) {
            (Some(Ora | Eor), Some(0)) | (Some(And), Some(255)) => {
                (effect.writes.without(StateSet::A), StateSet::A)
            }
            (Some(Tax | Tay), _) => (effect.writes, StateSet::A),
            (Some(Txa), _) => (effect.writes, StateSet::X),
            (Some(Tya), _) => (effect.writes, StateSet::Y),
            _ => (effect.writes, StateSet::EMPTY),
        };
        if flags.intersects(source) {
            changed = changed.without(StateSet::N | StateSet::Z);
        }
        let removable = effect.known
            && effect.flow == Flow::Next
            && !effect.writes.is_empty()
            // CLI/SEI affect interrupt delivery between instructions. Their
            // effects are externally visible even before another I write.
            // Keep stack-state writes independently of the memory guard too.
            && !effect.writes.intersects(StateSet::I | StateSet::SP)
            && !changed.intersects(analysis.live_out[at])
            && (effect.memory == MemoryEffect::None
                // Symbolic addresses have an Unknown memory effect until
                // the layout resolves the exact physical frame byte.
                || (matches!(effect.opcode, Some(Opcode::Lda | Opcode::Ldx | Opcode::Ldy))
                    && !effect.global_access
                    && private(&effect.operand)));
        if let Some(cost) = removable.then(|| cost(effect)).flatten() {
            output.stats.removed(cost);
        } else {
            flags = effect.fallthrough_flags(flags, binary);
            output.lines.push(line.clone());
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::super::register_liveness::analyze;
    use super::*;
    use std::collections::BTreeMap;

    fn run(source: &str, returns: StateSet) -> Output {
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), returns);
        optimize(&lines, &analysis, &|_| false)
    }

    #[test]
    fn discard_only_direct_private_loads_with_dead_register_and_flags() {
        let input = "lda saved\nldx saved\nldy port\nlda #1\nldx #0\nrts";
        let lines: Vec<_> = input.lines().map(str::to_owned).collect();
        let analysis = analyze(
            &lines,
            &BTreeMap::new(),
            &BTreeMap::new(),
            StateSet::A | StateSet::X,
        );
        let out = optimize(&lines, &analysis, &|op| op == "saved");
        assert_eq!(out.lines, ["ldy port", "lda #1", "ldx #0", "rts"]);
        assert_eq!((out.stats.bytes_saved, out.stats.cycles_saved), (4, 6));
        for flag in [StateSet::A, StateSet::N, StateSet::Z] {
            let lines = vec!["lda saved".into(), "rts".into()];
            let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), flag);
            assert_eq!(optimize(&lines, &analysis, &|_| true).lines, lines);
        }
    }

    #[test]
    fn redundant_flag_refresh_requires_dead_destination_and_matching_status() {
        let status = StateSet::N | StateSet::Z;
        for (load, transfer, dest) in [
            ("lda $9000", "tax", StateSet::X),
            ("lda $9000", "tay", StateSet::Y),
            ("ldx $9000", "txa", StateSet::A),
            ("ldy $9000", "tya", StateSet::A),
        ] {
            let source = format!("{load}\nsta $9001\n{transfer}\nrts");
            let out = run(&source, status);
            assert_eq!(out.lines, [load, "sta $9001", "rts"]);
            assert_eq!((out.stats.bytes_saved, out.stats.cycles_saved), (1, 2));
            assert_eq!(run(&source, status | dest).lines.join("\n"), source);
            for gap in ["cmp #1", "plp", "entry:", "jsr unknown"] {
                let source = format!("{load}\n{gap}\n{transfer}\nrts");
                let out = run(&source, status | StateSet::C);
                assert!(out.lines.iter().any(|line| line == transfer), "{source}");
            }
        }
        assert_eq!(
            run("sed\nadc #1\ntax\nrts", status)
                .stats
                .instructions_removed,
            0
        );
        assert_eq!(
            run("lda $9000\nora #0\ntay\nrts", status).lines,
            ["lda $9000", "rts"]
        );
    }

    fn carry(source: &str, returns: StateSet) -> super::super::register_constants::Output {
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), returns);
        super::super::register_constants::optimize(&lines, &analysis)
    }

    #[test]
    fn unsigned_branch_proves_both_carry_outcomes_through_flag_neutral_work() {
        for (branch, fall, taken) in [("bcc", "sec", "clc"), ("bcs", "clc", "sec")] {
            let source =
                format!("{branch} skip\nlda #2\n{fall}\nrts\nskip:\nsta $8000\n{taken}\nrts");
            let result = carry(&source, StateSet::A | StateSet::C);
            assert_eq!(result.stats.bytes_saved, 2, "{source}");
            assert_eq!(result.stats.cycles_saved, 4);
            assert!(result.lines.iter().all(|s| s != fall && s != taken));
            let opposite = format!("{branch} skip\n{taken}\nrts\nskip:\n{fall}\nrts");
            assert_eq!(carry(&opposite, StateSet::C).stats.bytes_saved, 0);
        }
    }

    #[test]
    fn carry_at_a_join_requires_agreement_on_every_path() {
        let diamond = "bcc left\ncmp #4\nbcs exit\njmp join\nleft:\nlda #7\njoin:\nclc\nexit:\nrts";
        assert_eq!(
            carry(diamond, StateSet::A | StateSet::C).stats.bytes_saved,
            1
        );
        for source in [
            &diamond.replace("bcs exit\n", ""),
            "bcc next\nnext:\nclc\nrts",
            "top:\nclc\nadc #1\nbcc top\nrts",
            "bcc exit\nsec\nexit:\njmp missing",
        ] {
            assert_eq!(
                carry(source, StateSet::ALL).stats.bytes_saved,
                0,
                "{source}"
            );
        }
    }

    #[test]
    fn carry_proof_stops_at_a_writer_even_if_that_writer_is_also_dead() {
        for gap in ["adc #1", "cmp #128", "rol a", "plp", "jsr unknown"] {
            let text = format!("bcs exit\n{gap}\nclc\nexit:\nrts");
            assert!(
                carry(&text, StateSet::C).lines.iter().any(|s| s == "clc"),
                "{gap}"
            );
        }
    }

    #[test]
    fn neutral_byte_masks_can_still_supply_live_flags() {
        for op in ["ora #0", "eor #$00", "and #255"] {
            let text = format!("{op}\nrts");
            assert_eq!(run(&text, StateSet::A).lines, ["rts"]);
            for flag in [StateSet::N, StateSet::Z] {
                assert_eq!(run(&text, StateSet::A | flag).lines, [op, "rts"]);
            }
        }
        for op in ["ora #1", "eor #$ff", "and #254", "adc #0", "ora $2000"] {
            assert_eq!(run(&format!("{op}\nrts"), StateSet::A).lines, [op, "rts"]);
        }
    }

    #[test]
    fn overwritten_immediates_and_transfers_report_exact_static_cost() {
        let output = run(
            "lda #1\ntax\nldx #2\nlda #3\nrts",
            StateSet::A | StateSet::D,
        );
        assert_eq!(output.lines, ["lda #1", "lda #3", "rts"]);
        assert_eq!(
            output.stats,
            Stats {
                instructions_removed: 2,
                bytes_saved: 3,
                cycles_saved: 4,
            }
        );
        // The first LDA was used by TAX in the original graph. Removing it is
        // left to fresh analysis rather than reusing stale dependency facts.
        let second = run(&output.lines.join("\n"), StateSet::A | StateSet::D);
        assert_eq!(second.lines, ["lda #3", "rts"]);
    }

    #[test]
    fn each_status_output_keeps_its_definition_live() {
        for (instruction, observed) in [
            ("lda #0", StateSet::N),
            ("ldx #0", StateSet::Z),
            ("cmp #1", StateSet::C),
            ("adc #1", StateSet::V),
            ("sed", StateSet::D),
            ("clv", StateSet::V),
        ] {
            let source = format!("{instruction}\nrts");
            assert_eq!(run(&source, observed).lines.join("\n"), source);
        }
    }

    #[test]
    fn adc_remains_when_only_overflow_is_observed_after_register_overwrite() {
        let output = run("adc #1\nlda #0\nbvs yes\nyes:\nrts", StateSet::A);
        assert!(output.lines.iter().any(|line| line == "adc #1"));
    }

    #[test]
    fn branch_uses_survive_even_when_destination_register_is_dead() {
        for branch in ["bne", "beq", "bmi", "bpl"] {
            let source = format!("ldx #0\n{branch} yes\nyes:\nlda #1\nrts");
            assert_eq!(run(&source, StateSet::A).lines.join("\n"), source);
        }
    }

    #[test]
    fn register_values_live_on_either_diamond_arm_remain() {
        let source = "ldx #3\nbeq other\ntxa\nrts\nother:\nlda #2\nrts";
        assert_eq!(run(source, StateSet::A).lines.join("\n"), source);
    }

    #[test]
    fn loop_carried_updates_and_exit_value_remain() {
        let source = "ldx #3\nloop:\ndex\nbne loop\ntxa\nrts";
        assert_eq!(run(source, StateSet::A).lines.join("\n"), source);
    }

    #[test]
    fn dead_register_updates_inside_loop_can_disappear() {
        let source = "ldx #3\nloop:\nldy #9\ndex\nbne loop\ntxa\nrts";
        assert!(!run(source, StateSet::A)
            .lines
            .iter()
            .any(|line| line == "ldy #9"));
    }

    #[test]
    fn self_feeding_dead_cycles_remain_conservative() {
        let source = "ldx #3\nloop:\niny\ndex\nbne loop\ntxa\nrts";
        assert_eq!(run(source, StateSet::A).lines.join("\n"), source);
    }

    #[test]
    fn all_memory_reads_stores_and_rmw_remain_observable() {
        for instruction in [
            "lda $9000",
            "ldx __eb_frames+7",
            "ldy volatile_cell",
            "lda (__eb_src),y",
            "adc io,x",
            "sta cell",
            "stx cell",
            "sty cell",
            "inc cell",
            "dec cell",
            "ror cell",
            "bit cell",
        ] {
            let source = format!("{instruction}\nlda #0\nclc\nclv\nrts");
            assert_eq!(run(&source, StateSet::EMPTY).lines[0], instruction);
        }
    }

    #[test]
    fn stack_interrupt_control_padding_and_traps_are_preserved() {
        for instruction in ["pha", "pla", "php", "plp", "cli", "sei", "nop", "brk"] {
            let source = format!("{instruction}\nlda #0\nclc\nclv\nsei\nrts");
            assert_eq!(run(&source, StateSet::EMPTY).lines[0], instruction);
        }
    }

    #[test]
    fn php_observes_all_flags_even_when_computed_register_is_dead() {
        for instruction in ["adc #1", "and #0", "rol a", "clc", "clv", "sed"] {
            let source = format!("{instruction}\nphp\npla\ncld\nrts");
            assert_eq!(
                run(&source, StateSet::A | StateSet::D).lines[0],
                instruction
            );
        }
    }

    #[test]
    fn known_call_inputs_and_unknown_calls_preserve_contracts() {
        let lines: Vec<_> = "lda #1\nldx #2\nldy #3\njsr callee\nrts"
            .lines()
            .map(str::to_owned)
            .collect();
        let calls = BTreeMap::from([("callee".into(), StateSet::X | StateSet::D)]);
        let analysis = analyze(&lines, &BTreeMap::new(), &calls, StateSet::A | StateSet::D);
        let result = optimize(&lines, &analysis, &|_| false);
        assert_eq!(result.lines, ["ldx #2", "jsr callee", "rts"]);
        assert_eq!(run(&lines.join("\n"), StateSet::A).lines, lines);
    }

    #[test]
    fn accumulator_shifts_and_flag_writes_may_be_removed_when_fully_dead() {
        for instruction in ["asl a", "lsr", "rol a", "ror a", "clc", "sec", "clv"] {
            let source = format!("{instruction}\nlda #1\nclc\nclv\nrts");
            assert!(!run(&source, StateSet::A)
                .lines
                .iter()
                .any(|line| line == instruction));
        }
    }

    #[test]
    fn decimal_mode_consumption_and_return_contract_are_preserved() {
        let source = "sed\nadc #1\ncld\nrts";
        assert_eq!(
            run(source, StateSet::A | StateSet::D).lines.join("\n"),
            source
        );
        let output = run("sed\ncld\nlda #1\nrts", StateSet::A | StateSet::D);
        assert_eq!(output.lines, ["cld", "lda #1", "rts"]);
    }

    #[test]
    fn unresolved_control_and_unknown_syntax_fail_closed() {
        for instruction in ["jmp missing", "jmp (vector)", "unrecognized", ".byte $ff"] {
            let source = format!("lda #7\n{instruction}");
            assert_eq!(run(&source, StateSet::EMPTY).lines.join("\n"), source);
        }
    }

    #[test]
    fn malformed_analysis_is_ignored() {
        let lines = vec!["lda #1".into(), "rts".into()];
        let original = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), StateSet::EMPTY);
        for field in 0..5 {
            let mut analysis = original.clone();
            match field {
                0 => {
                    analysis.effects.pop();
                }
                1 => {
                    analysis.successors.pop();
                }
                2 => {
                    analysis.live_in.pop();
                }
                3 => {
                    analysis.live_out.pop();
                }
                _ => analysis.successors[0].push(lines.len()),
            }
            let output = optimize(&lines, &analysis, &|_| false);
            assert_eq!(output.lines, lines);
            assert_eq!(output.stats, Stats::default());
        }
    }
}
