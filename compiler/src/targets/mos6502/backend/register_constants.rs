//! Retain exact CPU byte constants through control-flow joins and backedges.
//!
//! This tracks registers only: no user-memory read is removed or substituted.
//! Every rewrite preserves register values; loads disappear only when N/Z are
//! dead. Transfers and index steps preserve the original load's N/Z exactly.
use super::register_liveness::{Analysis, LineEffects};
use crate::machine::{Opcode, State, StateSet};
use std::collections::VecDeque;

const MAX_LINES: usize = 16_384;
const MAX_WORK: usize = 1_000_000;
type Values = [Option<u8>; 3];
const REGISTERS: [State; 3] = [State::A, State::X, State::Y];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub loads_removed: usize,
    pub transfers: usize,
    pub steps: usize,
    pub bytes_saved: usize,
    pub cycles_saved: usize,
}

pub(super) struct Output {
    pub lines: Vec<String>,
    pub stats: Stats,
}

pub(super) fn immediate(operand: &str) -> Option<u8> {
    let value = operand.strip_prefix('#')?;
    if let Some(hex) = value.strip_prefix('$') {
        u8::from_str_radix(hex, 16).ok()
    } else {
        value.parse().ok()
    }
}

fn load_register(opcode: Option<Opcode>) -> Option<usize> {
    match opcode {
        Some(Opcode::Lda) => Some(0),
        Some(Opcode::Ldx) => Some(1),
        Some(Opcode::Ldy) => Some(2),
        _ => None,
    }
}

fn transfer(input: Values, effect: &LineEffects) -> Values {
    if !effect.known {
        return [None; 3];
    }
    let mut result = input;
    for (at, register) in REGISTERS.iter().enumerate() {
        if effect.writes.contains(*register) {
            result[at] = None;
        }
    }
    if let Some(register) = load_register(effect.opcode) {
        result[register] = immediate(&effect.operand);
    } else {
        match effect.opcode {
            Some(Opcode::Tax) => result[1] = input[0],
            Some(Opcode::Tay) => result[2] = input[0],
            Some(Opcode::Txa) => result[0] = input[1],
            Some(Opcode::Tya) => result[0] = input[2],
            Some(Opcode::Inx) => result[1] = input[1].map(|v| v.wrapping_add(1)),
            Some(Opcode::Dex) => result[1] = input[1].map(|v| v.wrapping_sub(1)),
            Some(Opcode::Iny) => result[2] = input[2].map(|v| v.wrapping_add(1)),
            Some(Opcode::Dey) => result[2] = input[2].map(|v| v.wrapping_sub(1)),
            Some(Opcode::And | Opcode::Ora | Opcode::Eor) => {
                result[0] =
                    input[0]
                        .zip(immediate(&effect.operand))
                        .map(|(a, b)| match effect.opcode {
                            Some(Opcode::And) => a & b,
                            Some(Opcode::Ora) => a | b,
                            _ => a ^ b,
                        });
            }
            _ => {}
        }
    }
    result
}

/// Only the equal edge supplies a value. Branch targets are separate label
/// lines, so an instruction immediately before the branch is its sole
/// predecessor. Do not infer an edge when both outcomes reach the same line.
fn on_edge(mut values: Values, analysis: &Analysis, at: usize, next: usize) -> Values {
    use Opcode::*;
    let equal = match analysis.effects[at].opcode {
        Some(Beq) => next != at + 1,
        Some(Bne) => next == at + 1,
        _ => return values,
    };
    if !equal || at == 0 || analysis.successors[at].len() != 2 {
        return values;
    }
    let test = &analysis.effects[at - 1];
    let (registers, value) = match test.opcode {
        Some(Cmp | Cpx | Cpy) => (test.reads, immediate(&test.operand)),
        Some(Tax | Txa | Tay | Tya) => (test.reads | test.writes, Some(0)),
        // Decimal ADC/SBC on NMOS need not set Z from the adjusted result.
        Some(Adc | Sbc | Jsr) => return values,
        _ if test.writes.contains(State::Z) => (test.writes, Some(0)),
        _ => return values,
    };
    if let Some(byte) = value {
        for (i, &register) in REGISTERS.iter().enumerate() {
            if registers.contains(register) {
                values[i] = Some(byte);
            }
        }
    }
    values
}

fn constants(analysis: &Analysis) -> Option<Vec<Option<Values>>> {
    let n = analysis.effects.len();
    let mut incoming = vec![None; n];
    incoming[0] = Some([None; 3]);
    let mut queue = VecDeque::from([0]);
    let mut queued = vec![false; n];
    queued[0] = true;
    let mut work = 0;
    while let Some(at) = queue.pop_front() {
        work += 1;
        if work > MAX_WORK {
            return None;
        }
        queued[at] = false;
        let output = transfer(incoming[at]?, &analysis.effects[at]);
        for &next in &analysis.successors[at] {
            let output = on_edge(output, analysis, at, next);
            let merged = incoming[next].map_or(output, |previous| {
                std::array::from_fn(|register| {
                    previous[register].filter(|value| output[register] == Some(*value))
                })
            });
            if incoming[next] != Some(merged) {
                incoming[next] = Some(merged);
                if !queued[next] {
                    queued[next] = true;
                    queue.push_back(next);
                }
            }
        }
    }
    Some(incoming)
}

pub(super) fn optimize(lines: &[String], analysis: &Analysis) -> Output {
    let mut output = Output {
        lines: lines.to_vec(),
        stats: Stats::default(),
    };
    let n = lines.len();
    if n == 0 || n > MAX_LINES || analysis.effects.len() != n
        || analysis.successors.len() != n || analysis.live_out.len() != n
        || analysis.successors.iter().flatten().any(|&next| next >= n)
        // Unknown edges could enter a nominally unreachable label with other
        // values. No facts are used from an incomplete selected-instruction CFG.
        || analysis.effects.iter().any(|effect| !effect.known)
    {
        return output;
    }
    let Some(values) = constants(analysis) else {
        return output;
    };
    output.lines.clear();
    for (at, line) in lines.iter().enumerate() {
        let effect = &analysis.effects[at];
        let candidate = load_register(effect.opcode)
            .zip(immediate(&effect.operand))
            .zip(values[at]);
        if let Some(((register, desired), before)) = candidate {
            if before[register] == Some(desired)
                && !analysis.live_out[at].intersects(StateSet::N | StateSet::Z)
            {
                output.stats.loads_removed += 1;
                output.stats.bytes_saved += 2;
                output.stats.cycles_saved += 2;
                continue;
            }
            let replacement = match register {
                0 if before[1] == Some(desired) => Some(("txa", false)),
                0 if before[2] == Some(desired) => Some(("tya", false)),
                1 if before[0] == Some(desired) => Some(("tax", false)),
                2 if before[0] == Some(desired) => Some(("tay", false)),
                1 if before[1].is_some_and(|v| v.wrapping_add(1) == desired) => Some(("inx", true)),
                1 if before[1].is_some_and(|v| v.wrapping_sub(1) == desired) => Some(("dex", true)),
                2 if before[2].is_some_and(|v| v.wrapping_add(1) == desired) => Some(("iny", true)),
                2 if before[2].is_some_and(|v| v.wrapping_sub(1) == desired) => Some(("dey", true)),
                _ => None,
            };
            if let Some((mnemonic, step)) = replacement {
                output.lines.push(format!("    {mnemonic}"));
                output.stats.bytes_saved += 1;
                output.stats.steps += usize::from(step);
                output.stats.transfers += usize::from(!step);
                continue;
            }
        }
        output.lines.push(line.clone());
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
        optimize(&lines, &analysis)
    }

    #[test]
    fn equal_edges_refine_loads_transfers_and_immediate_comparisons() {
        for (test, reload) in [
            ("lda data", "lda #0"),
            ("and #7", "lda #0"),
            ("lsr a", "lda #0"),
            ("tax", "lda #0"),
            ("tya", "ldy #0"),
            ("dex", "ldx #0"),
            ("cmp #$ff", "lda #255"),
            ("cpx #3", "ldx #3"),
            ("cpy #7", "ldy #7"),
        ] {
            for branch in ["beq same\nrts\nsame:", "bne other"] {
                let source = format!("{test}\n{branch}\n{reload}\nother:\nrts");
                let out = run(&source, StateSet::A | StateSet::X | StateSet::Y);
                assert_eq!(
                    out.lines.join("\n"),
                    source.replace(&format!("{reload}\n"), "")
                );
            }
        }
    }

    #[test]
    fn zero_requires_the_right_producer_edge_and_all_predecessors() {
        for test in [
            "bit data",
            "inc data",
            "asl data",
            "plp",
            "jsr leaf",
            "cmp data",
            "adc #0",
            "sbc #0",
            "lda data\nentry:",
        ] {
            let source = format!("{test}\nbeq same\nrts\nsame:\nlda #0\nrts");
            assert_eq!(run(&source, StateSet::A).lines.join("\n"), source);
        }
        for source in [
            "lda data\nbne same\nrts\nsame:\nlda #0\nrts",
            "lda data\nbne same\nsame:\nlda #0\nrts",
            "lda data\nbeq same\nsame:\nlda #0\nrts",
            "bcs same\nlda data\nbeq same\nrts\nsame:\nlda #0\nrts",
            "lda data\nbeq same\nrts\nsame:\nlda #0\niny\ntya\nbne same\nrts",
            "cmp #7\nbeq same\nrts\nsame:\nlda #7\nphp\nrts",
        ] {
            assert_eq!(run(source, StateSet::A).lines.join("\n"), source);
        }
    }

    #[test]
    fn both_sides_of_diamond_must_agree_and_dead_flags_are_required() {
        let prefix = "beq left\nldx #7\njmp join\nleft:\nldx #7\njoin:\n";
        let output = run(
            &format!("{prefix}ldx #7\nlda data\nsta data+1\nrts"),
            StateSet::X,
        );
        assert_eq!(output.stats.loads_removed, 1);
        let live = run(&format!("{prefix}ldx #7\nphp\nrts"), StateSet::X);
        assert_eq!(live.stats.loads_removed, 0);
        let disagree = run(
            "beq left\nldx #7\njmp join\nleft:\nldx #8\njoin:\nldx #7\nlda data\nrts",
            StateSet::X,
        );
        assert_eq!(disagree.stats.loads_removed, 0);
    }

    #[test]
    fn loop_backedges_preserve_invariants_but_not_mutating_counters() {
        let kept = run(
            "ldx #7\nloop:\nldx #7\nlda data\nbeq loop\nrts",
            StateSet::X,
        );
        assert_eq!(kept.stats.loads_removed, 1);
        let changed = run(
            "ldx #7\nloop:\nldx #7\nlda data\ninx\nbeq loop\nrts",
            StateSet::X,
        );
        assert_eq!(changed.stats.loads_removed, 0);
        let entry = run("loop:\nldx #7\nlda data\nbeq loop\nrts", StateSet::X);
        assert_eq!(entry.stats.loads_removed, 0);
    }

    #[test]
    fn transfers_and_steps_keep_live_status_including_wraparound() {
        for (source, expected) in [
            ("ldx #255\nldx #0\nphp\nrts", "inx"),
            ("ldy #0\nldy #255\nphp\nrts", "dey"),
            ("lda #3\nldx #3\nphp\nrts", "tax"),
            ("ldx #3\nlda #3\nphp\nrts", "txa"),
            ("lda #3\nldy #3\nphp\nrts", "tay"),
            ("ldy #3\nlda #3\nphp\nrts", "tya"),
        ] {
            let output = run(source, StateSet::A | StateSet::X | StateSet::Y);
            assert!(
                output.lines.iter().any(|line| line.trim() == expected),
                "{source}"
            );
            assert_eq!(output.stats.bytes_saved, 1);
            assert_eq!(output.stats.cycles_saved, 0);
        }
    }

    #[test]
    fn memory_reads_unknown_assembly_and_call_clobbers_are_never_assumed() {
        for source in [
            "ldx #7\njsr callee\nldx #7\nlda data\nrts",
            "ldx #7\n.byte $aa\nldx #7\nlda data\nrts",
            "ldx #7\njmp missing\nldx #7\nlda data\nrts",
            "ldx #7\nldx data\nlda data\nrts",
            "ldx #7\nldx #<symbol\nlda data\nrts",
        ] {
            let output = run(source, StateSet::X);
            assert_eq!(output.lines.join("\n"), source);
        }
    }

    #[test]
    fn stores_and_volatile_memory_do_not_change_register_constants() {
        let output = run(
            "ldy #3\nlda data\nsta (pointer),y\njoin:\nldy #3\nlda (pointer),y\nrts",
            StateSet::A,
        );
        assert_eq!(output.stats.loads_removed, 1);
        assert!(output.lines.contains(&"sta (pointer),y".into()));
        assert!(output.lines.contains(&"lda (pointer),y".into()));
    }

    #[test]
    fn deleting_a_load_does_not_authorize_stale_flag_based_deletions() {
        let source = "ldx #0\nlda data\nldx #0\nldy #0\nphp\nrts";
        let output = run(source, StateSet::X | StateSet::Y);
        assert_eq!(output.stats.loads_removed, 1);
        assert!(output.lines.contains(&"ldy #0".into()));
    }

    #[test]
    fn unreachable_paths_do_not_invent_constants_at_the_entry() {
        let output = run(
            "jmp live\nldx #3\nlive:\nldx #3\nlda data\nrts",
            StateSet::X,
        );
        assert_eq!(output.stats.loads_removed, 0);
    }

    #[test]
    fn incomplete_or_invalid_analysis_fails_closed() {
        let lines = ["ldx #3", "ldx #3"].map(str::to_owned);
        let mut analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), StateSet::EMPTY);
        analysis.successors[0] = vec![lines.len()];
        assert_eq!(optimize(&lines, &analysis).lines, lines);
    }
}
