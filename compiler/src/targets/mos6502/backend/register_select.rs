//! Select a commutative accumulator orientation before allocating X/Y ranges.
//!
//! A single physical byte can hold many definitions. We therefore remember
//! captured value identities, not variable names: a store records A's current
//! identity and every potentially aliasing effect invalidates that memory fact.
//! For a bounded sequence `LDA left; OP right`, compare the original with
//! `OP left` when A already holds right. Only private snapshots and numeric
//! immediates participate; no user or volatile access is removed or reordered.
use super::register_alloc::{Facts, Location};
use super::register_liveness::{Analysis, LineEffects};
use super::{Frame, Function, Program};
use crate::machine::{Flow, Instruction, MemoryEffect, Opcode, Operand, State};
use std::collections::{BTreeMap, BTreeSet};

const MAX_LINES: usize = 65_536;
const MAX_LOOKAHEAD: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub commuted_operations: usize,
    pub loads_removed: usize,
    pub bytes_saved: usize,
    /// Static one-visit instruction savings, before dead-store cleanup.
    pub cycles_saved: usize,
}

pub(super) struct Output {
    pub lines: Vec<String>,
    pub stats: Stats,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Atom {
    Constant(u8),
    Definition(u64),
}

#[derive(Clone, Copy)]
enum Source {
    Private(usize),
    Immediate(u8),
}

#[derive(Default)]
struct Values {
    accumulator: Option<Atom>,
    memory: BTreeMap<usize, Atom>,
    next: u64,
}

impl Values {
    fn fresh(&mut self) -> Atom {
        self.next += 1;
        Atom::Definition(self.next)
    }

    fn clear(&mut self) {
        self.accumulator = None;
        self.memory.clear();
    }

    fn known(&self, source: Source) -> Option<Atom> {
        match source {
            Source::Immediate(value) => Some(Atom::Constant(value)),
            Source::Private(byte) => self.memory.get(&byte).copied(),
        }
    }

    fn load(&mut self, source: Option<Source>) {
        self.accumulator = Some(match source {
            Some(Source::Immediate(value)) => Atom::Constant(value),
            Some(Source::Private(byte)) => match self.memory.get(&byte) {
                Some(&value) => value,
                None => {
                    let value = self.fresh();
                    self.memory.insert(byte, value);
                    value
                }
            },
            None => {
                // The access is still emitted. Its value becomes a new exact
                // snapshot, while its possible memory side effects are opaque.
                self.memory.clear();
                self.fresh()
            }
        });
    }

    fn arithmetic(&mut self, opcode: Opcode, source: Option<Source>) {
        let constant = self
            .accumulator
            .zip(source.and_then(|source| self.known(source)));
        self.accumulator = Some(match constant {
            Some((Atom::Constant(left), Atom::Constant(right))) => match opcode {
                Opcode::And => Atom::Constant(left & right),
                Opcode::Ora => Atom::Constant(left | right),
                Opcode::Eor => Atom::Constant(left ^ right),
                // Carry is deliberately not guessed for ADC/SBC.
                _ => self.fresh(),
            },
            _ => self.fresh(),
        });
    }

    fn step(&mut self, effect: &LineEffects, source: Option<Source>) {
        if !effect.known || effect.barrier || effect.flow != Flow::Next {
            self.clear();
            // An indirect/volatile LDA still produces an actual A value. A
            // subsequent private store can name that captured value safely.
            if effect.known && effect.flow == Flow::Next && effect.opcode == Some(Opcode::Lda) {
                self.load(None);
            }
            return;
        }
        match effect.opcode {
            Some(Opcode::Lda) => self.load(source),
            Some(Opcode::Sta) => {
                if let Some(Source::Private(byte)) = source {
                    let value = self.accumulator.unwrap_or_else(|| self.fresh());
                    self.accumulator = Some(value);
                    self.memory.insert(byte, value);
                } else if !effect.global_access {
                    self.memory.clear();
                }
            }
            Some(Opcode::Adc | Opcode::Sbc | Opcode::And | Opcode::Ora | Opcode::Eor) => {
                if source.is_none() {
                    self.memory.clear();
                }
                self.arithmetic(effect.opcode.unwrap(), source);
            }
            _ => {
                let writes_memory = matches!(
                    effect.opcode,
                    Some(
                        Opcode::Stx
                            | Opcode::Sty
                            | Opcode::Inc
                            | Opcode::Dec
                            | Opcode::Asl
                            | Opcode::Lsr
                            | Opcode::Rol
                            | Opcode::Ror
                    )
                ) && !matches!(effect.memory, MemoryEffect::None);
                if writes_memory {
                    if let Some(Source::Private(byte)) = source {
                        self.memory.remove(&byte);
                    } else {
                        self.memory.clear();
                    }
                } else if !matches!(effect.memory, MemoryEffect::None) && source.is_none() {
                    self.memory.clear();
                }
                if effect.writes.contains(State::A) {
                    self.accumulator = Some(self.fresh());
                }
            }
        }
    }
}

fn source(operand: &str, private: &BTreeSet<usize>, facts: &Facts) -> Option<Source> {
    if let Some(value) = operand.strip_prefix('#') {
        let value = if let Some(value) = value.strip_prefix('$') {
            i64::from_str_radix(value, 16).ok()?
        } else {
            value.parse::<i64>().ok()?
        };
        return (-128..=255)
            .contains(&value)
            .then_some(Source::Immediate(value as u8));
    }
    match facts.location(operand, false)? {
        Location::Frame(byte) if private.contains(&byte) => Some(Source::Private(byte)),
        _ => None,
    }
}

fn cost(opcode: Opcode, source: Source) -> Option<(usize, usize)> {
    let operand = match source {
        Source::Private(_) => Operand::Absolute(0x200),
        Source::Immediate(value) => Operand::Immediate(value),
    };
    let cost = Instruction { opcode, operand }.cost().ok()?;
    Some((cost.bytes as usize, cost.cycles? as usize))
}

fn commutative(opcode: Option<Opcode>) -> bool {
    matches!(
        opcode,
        Some(Opcode::Adc | Opcode::And | Opcode::Ora | Opcode::Eor)
    )
}

/// The two alternatives preserve C/V/N/Z/D: LDA changes only N/Z, which the
/// final operation replaces; ADC's incoming carry is untouched and binary
/// addition's complete arithmetic flags are symmetric in the two operands.
pub(super) fn optimize(
    lines: &[String],
    private: &BTreeSet<usize>,
    analysis: &Analysis,
    program: &Program,
    function: &Function,
    frame: &Frame,
) -> Output {
    select(
        lines,
        private,
        analysis,
        &Facts::new(program, function, frame),
    )
}

fn select(
    lines: &[String],
    private: &BTreeSet<usize>,
    analysis: &Analysis,
    facts: &Facts,
) -> Output {
    let mut output = Output {
        lines: Vec::new(),
        stats: Stats::default(),
    };
    if lines.len() > MAX_LINES
        || analysis.effects.len() != lines.len()
        || analysis.successors.len() != lines.len()
    {
        output.lines = lines.to_vec();
        return output;
    }
    let sources: Vec<_> = analysis
        .effects
        .iter()
        .map(|effect| source(&effect.operand, private, facts))
        .collect();
    let mut values = Values::default();
    let mut at = 0;
    while at < lines.len() {
        let effect = &analysis.effects[at];
        let mut choice = None;
        if effect.known && !effect.barrier && effect.opcode == Some(Opcode::Lda) {
            if let Some(left) = sources[at] {
                for (next, &right) in sources
                    .iter()
                    .enumerate()
                    .take(lines.len().min(at.saturating_add(MAX_LOOKAHEAD)))
                    .skip(at + 1)
                {
                    if analysis.successors[next - 1].as_slice() != [next] {
                        break;
                    }
                    let op = &analysis.effects[next];
                    if !op.known || op.barrier || op.flow != Flow::Next {
                        break;
                    }
                    if commutative(op.opcode) {
                        if let Some(right) = right {
                            if values.accumulator.is_some()
                                && values.accumulator == values.known(right)
                            {
                                let opcode = op.opcode.unwrap();
                                if let (Some(load), Some(old_op), Some(new_op)) = (
                                    cost(Opcode::Lda, left),
                                    cost(opcode, right),
                                    cost(opcode, left),
                                ) {
                                    let old = (load.0 + old_op.0, load.1 + old_op.1);
                                    if new_op.0 < old.0 && new_op.1 <= old.1 {
                                        choice = Some((
                                            next,
                                            opcode,
                                            left,
                                            old.0 - new_op.0,
                                            old.1 - new_op.1,
                                        ));
                                    }
                                }
                            }
                        }
                        break;
                    }
                    // These do not observe A or N/Z. Retain them in exactly
                    // their existing positions and never cross another read.
                    if !matches!(
                        op.opcode,
                        None | Some(Opcode::Clc | Opcode::Sec | Opcode::Nop)
                    ) {
                        break;
                    }
                }
            }
        }
        if let Some((next, opcode, left, bytes, cycles)) = choice {
            output.lines.extend_from_slice(&lines[at + 1..next]);
            output
                .lines
                .push(format!("    {} {}", opcode.mnemonic(), effect.operand));
            values.arithmetic(opcode, Some(left));
            output.stats.commuted_operations += 1;
            output.stats.loads_removed += 1;
            output.stats.bytes_saved += bytes;
            output.stats.cycles_saved += cycles;
            at = next + 1;
        } else {
            output.lines.push(lines[at].clone());
            values.step(effect, sources[at]);
            at += 1;
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::super::frame;
    use super::super::register_liveness::analyze;
    use super::*;
    use crate::c99::ir::{Local, ValueType};

    fn run(text: &str) -> Output {
        let function = Function {
            name: "test".into(),
            params: vec![0, 1],
            locals: vec![
                Local {
                    name: "a".into(),
                    size: 1,
                    alignment: 1,
                    volatile: false,
                },
                Local {
                    name: "b".into(),
                    size: 1,
                    alignment: 1,
                    volatile: false,
                },
            ],
            values: vec![ValueType::BYTE, ValueType::BYTE],
            return_type: Some(ValueType::BYTE),
            instructions: Vec::new(),
        };
        let program = Program {
            functions: vec![function],
            ..Program::default()
        };
        let function = &program.functions[0];
        let mut frame = frame(function, &program).unwrap();
        frame.values = vec![Some(8), Some(9)];
        frame.size = 16;
        let lines: Vec<_> = text.lines().map(str::to_owned).collect();
        let analysis = analyze(
            &lines,
            &BTreeMap::new(),
            &BTreeMap::new(),
            crate::machine::StateSet::EMPTY,
        );
        select(
            &lines,
            &BTreeSet::from([8, 9]),
            &analysis,
            &Facts::new(&program, function, &frame),
        )
    }

    const CAPTURES: &str =
        "lda test__arg0\neor #129\nsta __eb_frames+8\nlda test__arg1\neor #66\nsta __eb_frames+9\n";

    #[test]
    fn trusted_global_store_preserves_private_capture_identities_only() {
        for opcode in ["adc", "and", "ora", "eor"] {
            let input = format!("{CAPTURES}sta (__eb_dst),y ; cc8b:global-store\nclc\nlda __eb_frames+8\n{opcode} __eb_frames+9\nrts");
            let output = run(&input);
            assert_eq!(output.stats.commuted_operations, 1);
            assert!(output
                .lines
                .iter()
                .any(|line| line == "sta (__eb_dst),y ; cc8b:global-store"));
            assert!(output
                .lines
                .contains(&format!("    {opcode} __eb_frames+8")));
        }
        for instruction in [
            "sta (__eb_dst),y",
            "sta (__eb_dst),y ; cc8b:global-store extra",
            "sta ($40),y ; cc8b:global-store",
            "sta $8000,y ; cc8b:global-store",
            "jsr unknown ; cc8b:global-store",
            "stx __eb_frames+9 ; cc8b:global-store",
        ] {
            let input =
                format!("{CAPTURES}{instruction}\nclc\nlda __eb_frames+8\nadc __eb_frames+9\nrts");
            assert_eq!(run(&input).stats.commuted_operations, 0, "{instruction}");
        }
    }

    #[test]
    fn all_supported_operations_choose_the_resident_rhs_without_changing_user_reads() {
        for opcode in ["adc", "and", "ora", "eor"] {
            let input = format!(
                "{CAPTURES}clc\nlda __eb_frames+8\n{opcode} __eb_frames+9\nsta test__result\nrts"
            );
            let output = run(&input);
            assert_eq!(
                output.stats,
                Stats {
                    commuted_operations: 1,
                    loads_removed: 1,
                    bytes_saved: 3,
                    cycles_saved: 4
                }
            );
            assert_eq!(
                output.lines.join("\n"),
                format!("{CAPTURES}clc\n    {opcode} __eb_frames+8\nsta test__result\nrts")
            );
        }
    }

    #[test]
    fn actual_immediate_and_absolute_costs_choose_the_profitable_orientation() {
        let output = run("lda #5\nlda __eb_frames+8\nadc #5\nrts");
        assert_eq!(
            output.lines.join("\n"),
            "lda #5\n    adc __eb_frames+8\nrts"
        );
        assert_eq!(
            (output.stats.bytes_saved, output.stats.cycles_saved),
            (2, 2)
        );
        let output = run("lda test__arg0\nsta __eb_frames+9\nlda #7\nand __eb_frames+9\nrts");
        assert_eq!(
            (output.stats.bytes_saved, output.stats.cycles_saved),
            (3, 4)
        );
        assert!(output.lines.contains(&"    and #7".into()));
    }

    #[test]
    fn carry_setups_are_kept_but_accumulator_and_flag_observers_block_the_choice() {
        for middle in ["clc", "sec", "nop\nsec", "; comment\n\nclc"] {
            let output = run(&format!(
                "{CAPTURES}lda __eb_frames+8\n{middle}\nadc __eb_frames+9\nrts"
            ));
            assert_eq!(output.stats.commuted_operations, 1, "{middle}");
            assert!(output.lines.join("\n").contains(middle));
        }
        for middle in [
            "php",
            "cmp #4",
            "sta test__result",
            "beq done\ndone:",
            "tax",
            "jsr unknown",
        ] {
            let output = run(&format!(
                "{CAPTURES}lda __eb_frames+8\n{middle}\nadc __eb_frames+9\nrts"
            ));
            assert_eq!(output.stats.commuted_operations, 0, "{middle}");
        }
    }

    #[test]
    fn alias_writes_and_redefinitions_never_reuse_stale_value_identities() {
        for change in [
            "stx test__value1",
            "sty __eb_frames+9",
            "inc test__value1",
            "asl __eb_frames+9",
            "lda #44",
            "sta $1234",
            "sta ($40),y",
            "lda test__arg0",
            "jsr unknown",
            "join:",
            "lda #<(__eb_frames+9)",
        ] {
            let output = run(&format!(
                "{CAPTURES}{change}\nlda __eb_frames+8\nadc test__value1\nrts"
            ));
            assert_eq!(output.stats.commuted_operations, 0, "{change}");
        }
        let output = run(&format!(
            "{CAPTURES}lda #44\nsta test__value1\nlda __eb_frames+8\nadc __eb_frames+9\nrts"
        ));
        assert_eq!(output.stats.commuted_operations, 1);
    }

    #[test]
    fn user_memory_operands_are_never_removed_or_commuted() {
        for (left, right) in [
            ("test__arg0", "__eb_frames+9"),
            ("($40),y", "__eb_frames+9"),
            ("__eb_frames+8", "test__arg1"),
            ("$1234", "__eb_frames+9"),
            ("__eb_frames+8", "test__value1+1"),
        ] {
            let input = format!("{CAPTURES}lda {left}\nadc {right}\nrts");
            let output = run(&input);
            assert_eq!(output.stats.commuted_operations, 0);
            assert_eq!(output.lines.join("\n"), input);
        }
    }

    #[test]
    fn volatile_input_reads_can_be_captured_without_moving_their_accesses() {
        let input = "lda ($40),y\nsta __eb_frames+8\nlda ($42),y\nsta __eb_frames+9\nclc\nlda __eb_frames+8\nadc __eb_frames+9\nrts";
        let output = run(input);
        assert_eq!(output.stats.commuted_operations, 1);
        assert_eq!(output.lines.join("\n"), "lda ($40),y\nsta __eb_frames+8\nlda ($42),y\nsta __eb_frames+9\nclc\n    adc __eb_frames+8\nrts");
    }

    #[test]
    fn invalidating_one_of_two_captured_aliases_keeps_the_other_identity() {
        for write in ["stx test__value1", "sty __eb_frames+9", "inc test__value1"] {
            let prefix = format!("lda test__arg0\nsta __eb_frames+8\nsta __eb_frames+9\n{write}\n");
            let kept = run(&format!("{prefix}lda #7\nadc test__value0\nrts"));
            assert_eq!(kept.stats.commuted_operations, 1, "{write}");
            let killed = run(&format!("{prefix}lda #7\nadc test__value1\nrts"));
            assert_eq!(killed.stats.commuted_operations, 0, "{write}");
        }
    }

    #[test]
    fn subtract_and_long_or_malformed_sequences_keep_the_original_code() {
        for middle in [
            "sbc __eb_frames+9".to_owned(),
            format!("{}adc __eb_frames+9", "nop\n".repeat(MAX_LOOKAHEAD)),
            "unknown\nadc __eb_frames+9".to_owned(),
        ] {
            let input = format!("{CAPTURES}lda __eb_frames+8\n{middle}\nrts");
            let output = run(&input);
            assert_eq!(output.stats.commuted_operations, 0);
            assert_eq!(output.lines.join("\n"), input);
        }
    }
}
