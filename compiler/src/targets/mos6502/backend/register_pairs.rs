//! Bypass private store/read pairs when the saved value fits a register or
//! the carry flag. Check the lifetime of each physical byte on every exit.
//!
//! Keep the second input byte in X while computing the first result in A,
//! then keep that result in Y while computing the second. Read the optional
//! right operand directly in the ALU. In particular, *both* inputs have been
//! read before either output is stored, even for overlapping user objects.
use super::super::register_globals::{LOAD_MARKER, STORE_MARKER};
use super::*;

struct Bypass {
    start: usize,
    end: usize,
    replacement: Vec<String>,
    // Only these reads are removed. A retained operand may itself be a
    // private byte written by an earlier candidate.
    reads: std::ops::Range<usize>,
    slots: usize,
    bytes_saved: usize,
    cycles_saved: usize,
}

struct Code<'a> {
    lines: &'a [String],
    analysis: &'a Analysis,
    facts: &'a Facts,
    sources: &'a [Source],
    bounded: &'a [bool],
}

impl Code<'_> {
    fn global(&self, at: usize, op: Opcode) -> Option<&str> {
        let effect = self.analysis.effects.get(at)?;
        let marker = if op == Opcode::Lda {
            LOAD_MARKER
        } else {
            STORE_MARKER
        };
        (effect.opcode == Some(op)
            && self.bounded[at]
            && effect.operand.starts_with("__eb_obj_")
            && !effect.operand.contains(',')
            && self.lines[at].split_once(';')?.1.trim() == marker)
            .then_some(&effect.operand)
    }

    fn slot(&self, at: usize, op: Opcode) -> Option<usize> {
        match self.sources.get(at)? {
            Source::Byte(byte) if self.analysis.effects[at].opcode == Some(op) => Some(*byte),
            _ => None,
        }
    }

    /// Materializing C as a byte, shifting another byte left and inserting
    /// the bit is exactly ROL. The original ASL and the new ROL both leave
    /// the old high bit in C. The merge and the ROL set identical N/Z.
    fn insert_bit(&self, start: usize) -> Option<Bypass> {
        use Opcode::*;
        let end = start + 6;
        let [zero, bit, _, input, shift, merge] = self.analysis.effects.get(start..end)? else {
            return None;
        };
        if zero.opcode != Some(Lda)
            || !matches!(self.sources[start], Source::Constant(0))
            || bit.opcode != Some(Rol)
            || !matches!(bit.operand.as_str(), "" | "a")
            || shift.opcode != Some(Asl)
            || !matches!(shift.operand.as_str(), "" | "a")
            || !matches!(merge.opcode, Some(Ora | Eor))
        {
            return None;
        }
        let spill = self.slot(start + 2, Sta)?;
        if self.slot(end - 1, merge.opcode?)? != spill {
            return None;
        }
        // Preserve the input read and require that it cannot depend on
        // the omitted store. No other operation may change carry here.
        let read = start + 3;
        match input.opcode? {
            Txa | Tya => (),
            Lda => {
                // The accumulator may share a physical byte with the
                // function result. Its read stays in place, so it needs
                // disjointness from the spill, not private ownership.
                let frame = self.facts.location(&input.operand, false);
                if !matches!(frame, Some(Location::Frame(id)) if id != spill)
                    && !matches!(self.sources[read], Source::Constant(_))
                    && self.global(read, Lda).is_none()
                {
                    return None;
                }
            }
            _ => return None,
        }
        Some(Bypass {
            start,
            end,
            replacement: vec![self.lines[read].clone(), "    rol a".into()],
            reads: end - 1..end,
            slots: 1,
            // Remove LDA #0, ROL A, STA and ORA/EOR. ASL becomes ROL.
            bytes_saved: 9,
            cycles_saved: 12,
        })
    }

    fn two_bytes(&self, start: usize) -> Option<Bypass> {
        use Opcode::*;
        self.global(start, Lda)?;
        let second = self.global(start + 2, Lda)?;
        let binary = self.global(start + 4, Lda).is_some();
        let inputs = if binary { 4 } else { 2 };
        let mut slots = [0; 6];
        let mut at = start;
        for slot in &mut slots[..inputs] {
            self.global(at, Lda)?;
            *slot = self.slot(at + 1, Sta)?;
            at += 2;
        }

        let mut replacement = vec![self.lines[start].clone(), format!("    ldx {second}")];
        for lane in 0..2 {
            if lane == 1 {
                replacement.extend(["    tay".to_owned(), "    txa".to_owned()]);
            }
            // The emitter can set carry on either side of the private reload.
            // Keep every flag-setting operation, in order, including each CLC.
            let effects = &self.analysis.effects;
            if matches!(effects.get(at)?.opcode, Some(Clc | Sec)) {
                replacement.push(self.lines[at].clone());
                at += 1;
            }
            if self.slot(at, Lda)? != slots[lane] {
                return None;
            }
            at += 1;
            let mut needs_rhs = binary;
            loop {
                let effect = effects.get(at)?;
                match effect.opcode? {
                    Sta => break,
                    Clc | Sec => (),
                    Asl | Lsr if matches!(effect.operand.as_str(), "" | "a") => (),
                    op @ (Adc | Sbc | And | Ora | Eor) => match self.sources[at] {
                        Source::Constant(_) => (),
                        Source::Byte(slot) if needs_rhs && slot == slots[lane + 2] => {
                            let rhs = self.global(start + 4 + 2 * lane, Lda)?;
                            replacement.push(format!("    {} {rhs}", op.mnemonic()));
                            needs_rhs = false;
                            at += 1;
                            continue;
                        }
                        _ => return None,
                    },
                    _ => return None,
                }
                replacement.push(self.lines[at].clone());
                at += 1;
            }
            if needs_rhs {
                return None;
            }
            slots[inputs + lane] = self.slot(at, Sta)?;
            at += 1;
        }

        // Match physical bytes, not the spelling of their aliases. Reject
        // coalesced inputs/results rather than reasoning about partial reuse.
        let slots = &slots[..inputs + 2];
        for (i, slot) in slots.iter().enumerate() {
            if slots[..i].contains(slot) {
                return None;
            }
        }
        if self.slot(at, Lda)? != slots[inputs]
            || self.slot(at + 2, Lda)? != slots[inputs + 1]
            || self
                .analysis
                .live_out
                .get(at + 3)?
                .intersects(StateSet::X | StateSet::Y)
        {
            return None;
        }
        let low = self.global(at + 1, Sta)?;
        self.global(at + 3, Sta)?;
        replacement.push(format!("    sty {low}"));
        replacement.push(self.lines[at + 3].clone());
        Some(Bypass {
            start,
            end: at + 4,
            replacement,
            reads: start..at + 4,
            slots: slots.len(),
            // One absolute write/read pair per slot, less TAY and TXA.
            bytes_saved: 6 * slots.len() - 2,
            cycles_saved: 8 * slots.len() - 4,
        })
    }
}

pub(in super::super) fn optimize(
    lines: &[String],
    eligible: &BTreeSet<usize>,
    analysis: &Analysis,
    program: &Program,
    function: &Function,
    frame: &Frame,
) -> Option<Output> {
    // The last original LDA set N/Z from the result. Binary ADC/SBC do
    // likewise, but NMOS decimal arithmetic doesn't guarantee that relation.
    let n = lines.len();
    if n > MAX_LINES
        || eligible.is_empty()
        || eligible.len() > MAX_TRACKED_BYTES
        || analysis.effects.len() != n
        || analysis.successors.len() != n
        || analysis.live_out.len() != n
        || analysis
            .effects
            .iter()
            .any(|e| !e.known || matches!(e.opcode, Some(Opcode::Sed | Opcode::Plp)))
        || !(lines.iter().any(|line| line.ends_with(STORE_MARKER))
            || analysis
                .effects
                .iter()
                .any(|e| e.opcode == Some(Opcode::Rol)))
    {
        return None;
    }
    let facts = Facts::new(program, function, frame);
    let (sources, bounded) = address_info(eligible, analysis, &facts);
    let code = Code {
        lines,
        analysis,
        facts: &facts,
        sources: &sources,
        bounded: &bounded,
    };
    let mut candidates = Vec::new();
    let mut at = 0;
    while at < n {
        if let Some(pair) = code.two_bytes(at).or_else(|| code.insert_bit(at)) {
            at = pair.end;
            candidates.push(pair);
        } else {
            at += 1;
        }
    }
    if candidates.is_empty() {
        return None;
    }

    // Every omitted private read is dominated by its own store in the same
    // straight-line region. Even if a later candidate is rejected, its reads
    // cannot observe a preceding candidate's stores. Solve all regions once.
    let mut removed = vec![false; n];
    for pair in &candidates {
        for at in pair.reads.clone() {
            removed[at] = matches!(sources[at], Source::Byte(_))
                && analysis.effects[at].opcode != Some(Opcode::Sta);
        }
    }
    let dead = dead_stores(analysis, &sources, &bounded, eligible, &removed)?;
    let mut output = Output {
        lines: Vec::with_capacity(n),
        stats: Stats::default(),
    };
    let mut cursor = 0;
    for pair in candidates {
        if dead[pair.start..pair.end]
            .iter()
            .filter(|&&dead| dead)
            .count()
            != pair.slots
        {
            continue;
        }
        output.lines.extend_from_slice(&lines[cursor..pair.start]);
        output.lines.extend(pair.replacement);
        cursor = pair.end;
        output.stats.loads_removed += pair.slots;
        output.stats.stores_removed += pair.slots;
        output.stats.bytes_saved += pair.bytes_saved;
        output.stats.cycles_saved += pair.cycles_saved;
    }
    if cursor == 0 {
        return None;
    }
    output.lines.extend_from_slice(&lines[cursor..]);
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::super::super::{register_globals::annotate, register_liveness::analyze};
    use super::*;
    use crate::c99::ir::Object;

    const BODY: &str = "\
lda __eb_obj_data
sta __eb_frames+0
lda __eb_obj_data+1
sta __eb_frames+1
lda __eb_obj_data+2
sta __eb_frames+2
lda __eb_obj_data+3
sta __eb_frames+3
clc
lda __eb_frames+0
adc __eb_frames+2
sta __eb_frames+4
clc
lda __eb_frames+1
adc __eb_frames+3
sta __eb_frames+5
lda __eb_frames+4
sta __eb_obj_data+2
lda __eb_frames+5
sta __eb_obj_data+3";

    fn run(text: &str, eligible: usize) -> Option<Output> {
        let function = Function {
            name: "test".into(),
            params: vec![],
            return_type: None,
            locals: vec![],
            values: vec![],
            instructions: vec![],
        };
        let program = Program {
            objects: vec![Object {
                placement: Default::default(),
                name: "data".into(),
                data: vec![0; 4],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            }],
            ..Program::default()
        };
        let lines: Vec<_> = annotate(text, &function)
            .lines()
            .map(str::to_owned)
            .collect();
        let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), StateSet::A);
        optimize(
            &lines,
            &(0..eligible).collect(),
            &analysis,
            &program,
            &function,
            &Frame {
                size: 6,
                ..Frame::default()
            },
        )
    }

    #[test]
    fn a_saved_carry_can_feed_a_rotate_if_the_spill_is_dead() {
        const BITS: &str =
            "lda #0\nrol a\nsta __eb_frames+1\nlda __eb_frames+0\nasl a\nora __eb_frames+1";
        for op in ["ora", "eor"] {
            for input in ["txa", "tya", "lda __eb_frames+0", "lda #$fc"] {
                let text = BITS.replace("ora", op).replace("lda __eb_frames+0", input);
                let result = run(&format!("{text}\nrts"), 2).unwrap();
                assert_eq!(result.lines, [input, "    rol a", "rts"]);
                assert_eq!(
                    (result.stats.bytes_saved, result.stats.cycles_saved),
                    (9, 12)
                );
            }
        }
        assert!(run(&format!("{BITS}\nrts"), 1).is_none());
        for text in [
            BITS.replace("lda #0", "lda #1"),
            BITS.replace("rol a", "rol __eb_frames+0"),
            BITS.replace("asl a", "asl __eb_frames+0"),
            BITS.replace("lda __eb_frames+0", "lda __eb_frames+1"),
            BITS.replace("lda __eb_frames+0", "lda ($40),y"),
            BITS.replace("asl a", "entry:\nasl a"),
            BITS.replace("ora", "adc"),
            BITS.replace("ora __eb_frames+1", "ora __eb_frames+0"),
            format!("{BITS}\nbcc done\nldx __eb_frames+1\ndone:"),
        ] {
            assert!(run(&format!("{text}\nrts"), 2).is_none(), "{text}");
        }
    }

    #[test]
    fn preserves_both_carry_setups_and_matches_physical_aliases() {
        let source = BODY.replace("adc __eb_frames+3", "adc __eb_frames+2+1");
        let result = run(&source, 6).unwrap();
        assert_eq!(
            (result.stats.bytes_saved, result.stats.cycles_saved),
            (34, 44)
        );
        let ops: Vec<_> = result
            .lines
            .iter()
            .map(|line| line.split_whitespace().next().unwrap())
            .collect();
        assert_eq!(
            ops,
            ["lda", "ldx", "clc", "adc", "tay", "txa", "clc", "adc", "sty", "sta"]
        );
    }

    #[test]
    fn retains_live_spills_and_registers_on_any_successor() {
        for live in [
            "txa",
            "tya",
            "lda __eb_frames+0",
            "lda __eb_frames+5",
            "lda (__eb_src),y",
            "lda #<__eb_frames",
            "jsr unknown",
        ] {
            let text = format!("{BODY}\nbeq exit\n{live}\nexit:\nrts");
            assert!(run(&text, 6).is_none(), "{live}");
        }
        assert!(run(
            &format!("{BODY}\nbeq exit\nlda #3\nsta __eb_frames+0\nlda __eb_frames+0\nexit:\nrts"),
            6
        )
        .is_some());
    }

    #[test]
    fn requires_ordinary_access_provenance_distinct_private_bytes_and_binary_mode() {
        assert!(run(BODY, 5).is_none());
        for text in [
            BODY.replace("lda __eb_obj_data+2", "lda __eb_obj_data+2 ; volatile"),
            BODY.replace("sta __eb_obj_data+3", "sta __eb_obj_data+3 ; volatile"),
            BODY.replace("lda __eb_obj_data+3", "lda __eb_obj_data+4"),
            BODY.replace("lda __eb_obj_data+1", "lda __eb_obj_data+1,x"),
            BODY.replace("__eb_frames+5", "__eb_frames+0+1"),
            BODY.replace("adc __eb_frames+2", "adc __eb_frames+3"),
            BODY.replace("lda __eb_frames+1", "join:\nlda __eb_frames+1"),
            BODY.replace("adc __eb_frames+2", "inc __eb_frames+2\nadc __eb_frames+2"),
            format!("sed\n{BODY}"),
            format!("plp\n{BODY}"),
        ] {
            assert!(run(&text, 6).is_none(), "{text}");
        }
    }

    #[test]
    fn a_later_rejected_region_still_defines_all_its_own_inputs() {
        let text = format!("{BODY}\n{BODY}\nlda __eb_frames+4\nrts");
        let result = run(&text, 6).unwrap();
        assert_eq!(result.stats.stores_removed, 6);
        assert!(result.lines.iter().any(|line| line == "sta __eb_frames+4"));
    }
}
