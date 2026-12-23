//! Allocate compiler-private byte snapshots to otherwise dead X/Y registers.
//!
//! A range starts at one actual store, not at a frame address or an IR value:
//! both can be reused by later definitions. Ordinary A work may occur while
//! the snapshot lives in X/Y. Physical register liveness and reservations for
//! other selected ranges prevent interference. At a block boundary memory is
//! still canonical; only a complete range ending in a definite overwrite or
//! return can omit its original store. Unknown addressing always stops a range.
use super::register_liveness::{Analysis, LineEffects};
use super::{global_symbol, local_symbol, scratch_byte, Frame, Function, Program};
use crate::machine::{Flow, MemoryEffect, Opcode, State, StateSet};
use std::collections::{BTreeMap, BTreeSet};

const MAX_LINES: usize = 65_536;
const MAX_RANGE_LINES: usize = 256;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub allocated_ranges: usize,
    pub stores_removed: usize,
    pub loads_replaced: usize,
    pub bytes_saved: usize,
    /// Static, one-visit instruction savings, not a dynamic profile.
    pub cycles_saved: usize,
}

pub(super) struct Output {
    pub lines: Vec<String>,
    pub stats: Stats,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Location {
    Frame(usize),
    Other,
}

/// Each alias retains its own extent, so an out-of-object expression cannot
/// accidentally acquire the disjointness of its base symbol.
pub(super) struct Facts {
    frame_extent: usize,
    /// Bytes captured directly in the callee's frame by `abi::place_arguments`.
    /// They are disjoint from this frame, but never private to the caller.
    outgoing: BTreeSet<usize>,
    isolated_base: Option<usize>,
    aliases: BTreeMap<String, (usize, usize)>,
    globals: BTreeMap<String, (usize, bool)>,
}

impl Facts {
    pub(super) fn new(program: &Program, function: &Function, frame: &Frame) -> Self {
        let mut aliases = frame.callee_slots.clone();
        for (id, &offset) in frame.locals.iter().enumerate() {
            aliases.insert(
                local_symbol(function, id),
                (frame.base + offset, usize::from(function.locals[id].size)),
            );
        }
        for (id, offset) in frame.values.iter().enumerate() {
            if let Some(offset) = offset {
                aliases.insert(
                    format!("{}__value{id}", function.name),
                    (frame.base + offset, usize::from(function.values[id].size)),
                );
            }
        }
        aliases.extend(super::symbols::named_slots(function, frame));
        Self {
            frame_extent: frame.base + frame.size,
            outgoing: frame
                .outgoing
                .iter()
                .flat_map(|(&v, &start)| start..start + usize::from(function.values[v].size))
                .collect(),
            isolated_base: frame.isolated.then_some(frame.base),
            aliases,
            globals: program
                .objects
                .iter()
                .map(|object| {
                    (
                        global_symbol(program, &object.name),
                        (object.data.len(), object.read_only),
                    )
                })
                .collect(),
        }
    }

    /// The compiler can use an existing two-byte frame pointer directly
    /// as the operand of (zp),Y. The whole-program proof separates its
    /// target from the frame. Both pointer bytes are still implicit reads,
    /// even for STA. Keep this distinct from a direct, disjoint access.
    pub(super) fn indirect_frame_pointer(&self, effect: &LineEffects) -> Option<usize> {
        let base = self.isolated_base?;
        if !effect.known || !matches!(effect.opcode, Some(Opcode::Lda | Opcode::Sta)) {
            return None;
        }
        let offset = effect
            .operand
            .strip_prefix("(__eb_frames+")?
            .strip_suffix("),y")?
            .parse::<usize>()
            .ok()?;
        (offset >= base && offset.checked_add(2)? <= self.frame_extent).then_some(offset)
    }

    /// Direct operands have an exact physical home. An absolute indexed
    /// access is isolated only if *every* unsigned index stays inside one
    /// allocated global. Indirect stores require separate emitter evidence.
    pub(super) fn access(&self, effect: &LineEffects) -> Option<Location> {
        if effect.global_access {
            return Some(Location::Other);
        }
        let writes = memory_writes(effect.opcode);
        let arg = &effect.operand;
        if let Some(base) = arg.strip_suffix(",x").or_else(|| arg.strip_suffix(",y")) {
            return (self.location(base, writes) == Some(Location::Other)
                && self.location(&format!("{base}+255"), writes) == Some(Location::Other))
            .then_some(Location::Other);
        }
        self.location(arg, writes)
    }

    pub(super) fn private_byte(&self, operand: &str, private: &BTreeSet<usize>) -> bool {
        matches!(self.location(operand, false), Some(Location::Frame(byte)) if private.contains(&byte))
    }

    pub(super) fn location(&self, operand: &str, writes: bool) -> Option<Location> {
        if scratch_byte(operand).is_some() {
            return Some(Location::Other);
        }
        let split = operand.find(['+', '-']).unwrap_or(operand.len());
        let (name, mut suffix) = operand.split_at(split);
        let mut offset = 0i64;
        while !suffix.is_empty() {
            let sign = suffix.as_bytes()[0];
            suffix = &suffix[1..];
            let end = suffix.find(['+', '-']).unwrap_or(suffix.len());
            let amount = suffix[..end].parse::<i64>().ok()?;
            if amount < 0 {
                return None;
            }
            offset = match sign {
                b'+' => offset.checked_add(amount)?,
                b'-' => offset.checked_sub(amount)?,
                _ => return None,
            };
            suffix = &suffix[end..];
        }
        let offset = usize::try_from(offset).ok()?;
        if name == "__eb_frames" {
            return (offset < self.frame_extent || self.outgoing.contains(&offset))
                .then_some(Location::Frame(offset));
        }
        if let Some(&(base, extent)) = self.aliases.get(name) {
            return (offset < extent)
                .then(|| base.checked_add(offset))
                .flatten()
                .map(Location::Frame);
        }
        let &(extent, readonly) = self.globals.get(name)?;
        (offset < extent && !(writes && readonly)).then_some(Location::Other)
    }
}

#[derive(Clone)]
struct Candidate {
    start: usize,
    reads: Vec<usize>,
    register: usize,
    remove_store: bool,
    bytes_saved: usize,
    cycles_saved: usize,
}

pub(super) fn memory_writes(opcode: Option<Opcode>) -> bool {
    matches!(
        opcode,
        Some(
            Opcode::Sta
                | Opcode::Stx
                | Opcode::Sty
                | Opcode::Inc
                | Opcode::Dec
                | Opcode::Asl
                | Opcode::Lsr
                | Opcode::Rol
                | Opcode::Ror
        )
    )
}

/// N/Z can be live at a defining STA: TAX/TAY is safe there only if those
/// flags already describe A. Store instructions themselves never establish it.
fn accumulator_flags(analysis: &Analysis) -> Vec<bool> {
    let mut known = false;
    analysis
        .effects
        .iter()
        .map(|effect| {
            let before = known;
            if !effect.known
                || effect.flow != Flow::Next
                || effect.opcode.is_none() && effect.barrier
            {
                known = false;
            } else if effect.writes.intersects(StateSet::N | StateSet::Z) {
                known = effect.writes.contains(State::A)
                    || matches!(effect.opcode, Some(Opcode::Tax | Opcode::Tay));
            } else if effect.writes.contains(State::A) {
                known = false;
            }
            before
        })
        .collect()
}

fn candidates(
    lines: &[String],
    private: &BTreeSet<usize>,
    analysis: &Analysis,
    facts: &Facts,
) -> Vec<Candidate> {
    let locations: Vec<_> = analysis
        .effects
        .iter()
        .map(|effect| facts.access(effect))
        .collect();
    let a_flags = accumulator_flags(analysis);
    let mut result = Vec::new();
    for (start, effect) in analysis.effects.iter().enumerate() {
        if !effect.known || effect.opcode != Some(Opcode::Sta) || effect.barrier {
            continue;
        }
        let Some(Location::Frame(byte)) = locations[start] else {
            continue;
        };
        if !private.contains(&byte)
            || !a_flags[start] && analysis.live_out[start].intersects(StateSet::N | StateSet::Z)
        {
            continue;
        }
        for (register, state) in [State::X, State::Y].into_iter().enumerate() {
            if analysis.live_in[start].contains(state) || analysis.live_out[start].contains(state) {
                continue;
            }
            let mut reads = Vec::new();
            let mut remove_store = false;
            for (at, location) in locations
                .iter()
                .enumerate()
                .take(lines.len().min(start.saturating_add(MAX_RANGE_LINES)))
                .skip(start + 1)
            {
                let next = &analysis.effects[at];
                // An isolated call or bounded (zp),Y target cannot
                // observe the spill. Do not move either pointer byte
                // into a register, or overwrite an input such as Y.
                let disjoint = next.isolated_call
                    || facts
                        .indirect_frame_pointer(next)
                        .is_some_and(|lo| !(lo..=lo + 1).contains(&byte));
                if disjoint
                    && next.known
                    && !next.reads.contains(state)
                    && !next.writes.contains(state)
                    && analysis.successors[at].as_slice() == [at + 1]
                {
                    continue;
                }
                if next.barrier || !next.known {
                    // Private, non-address-taken temporaries are not part of
                    // the return ABI. Registers still obey return liveness.
                    remove_store = next.known && next.opcode == Some(Opcode::Rts);
                    break;
                }
                if analysis.successors[at].as_slice() != [at + 1] {
                    // A range must be one straight-line execution path even
                    // if a future producer supplies a stronger CFG edge.
                    break;
                }
                let same = *location == Some(Location::Frame(byte));
                if same && matches!(next.opcode, Some(Opcode::Sta | Opcode::Stx | Opcode::Sty)) {
                    remove_store = true;
                    break;
                }
                if next.reads.contains(state) || next.writes.contains(state) {
                    break;
                }
                if same {
                    if next.opcode == Some(Opcode::Lda) {
                        reads.push(at);
                        continue;
                    }
                    // Arithmetic/RMW memory operands need a real memory byte.
                    // Keep the original spill if earlier reloads can improve.
                    break;
                }
                if !matches!(next.memory, MemoryEffect::None | MemoryEffect::Stack { .. })
                    && location.is_none()
                {
                    // Numeric, indexed, indirect, malformed and out-of-object
                    // memory could observe or change a deferred frame byte.
                    break;
                }
            }
            if reads.is_empty() {
                continue;
            }
            // Frame accesses are absolute (three bytes/four cycles); each
            // transfer is one byte/two cycles. A retained spill costs TAX/TAY.
            let bytes_saved = reads.len() * 2 + if remove_store { 2 } else { 0 };
            let bytes_saved = if remove_store {
                bytes_saved
            } else {
                bytes_saved - 1
            };
            let cycles_saved = reads.len() * 2 + if remove_store { 2 } else { 0 };
            let cycles_saved = if remove_store {
                cycles_saved
            } else {
                cycles_saved - 2
            };
            result.push(Candidate {
                start,
                reads,
                register,
                remove_store,
                bytes_saved,
                cycles_saved,
            });
        }
    }
    result
}

/// One deterministic, bounded allocation pass. Reservations include every
/// newly allocated register range, rather than trusting original liveness
/// after another transformation has introduced new physical register uses.
pub(super) fn optimize(
    lines: &[String],
    private: &BTreeSet<usize>,
    analysis: &Analysis,
    program: &Program,
    function: &Function,
    frame: &Frame,
) -> Output {
    allocate(
        lines,
        private,
        analysis,
        &Facts::new(program, function, frame),
    )
}

fn allocate(
    lines: &[String],
    private: &BTreeSet<usize>,
    analysis: &Analysis,
    facts: &Facts,
) -> Output {
    let mut output = Output {
        lines: lines.to_vec(),
        stats: Stats::default(),
    };
    if lines.len() > MAX_LINES
        || analysis.effects.len() != lines.len()
        || analysis.successors.len() != lines.len()
        || analysis.live_in.len() != lines.len()
        || analysis.live_out.len() != lines.len()
    {
        return output;
    }
    let mut choices = candidates(lines, private, analysis, facts);
    choices.sort_by_key(|candidate| {
        (
            std::cmp::Reverse(candidate.bytes_saved),
            std::cmp::Reverse(candidate.cycles_saved),
            candidate.reads.last().unwrap() - candidate.start,
            candidate.start,
            candidate.register,
        )
    });
    let mut reserved = vec![[false; 2]; lines.len()];
    let mut claimed = BTreeSet::new();
    let mut replacements = BTreeMap::new();
    let mut additions = BTreeMap::new();
    for candidate in choices {
        let end = *candidate.reads.last().unwrap();
        if claimed.contains(&candidate.start)
            || reserved[candidate.start..=end]
                .iter()
                .any(|slots| slots[candidate.register])
        {
            continue;
        }
        claimed.insert(candidate.start);
        for slots in &mut reserved[candidate.start..=end] {
            slots[candidate.register] = true;
        }
        let save = ["    tax", "    tay"][candidate.register].to_owned();
        if candidate.remove_store {
            replacements.insert(candidate.start, save);
            output.stats.stores_removed += 1;
        } else {
            additions.insert(candidate.start, save);
        }
        for &read in &candidate.reads {
            replacements.insert(read, ["    txa", "    tya"][candidate.register].to_owned());
        }
        output.stats.allocated_ranges += 1;
        output.stats.loads_replaced += candidate.reads.len();
        output.stats.bytes_saved += candidate.bytes_saved;
        output.stats.cycles_saved += candidate.cycles_saved;
    }
    output.lines.clear();
    for (at, line) in lines.iter().enumerate() {
        output
            .lines
            .push(replacements.remove(&at).unwrap_or_else(|| line.clone()));
        if let Some(extra) = additions.remove(&at) {
            output.lines.push(extra);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::super::register_liveness::analyze;
    use super::*;

    fn run(source: &str, return_live: StateSet) -> Output {
        trial(source, return_live, None)
    }

    fn trial(source: &str, return_live: StateSet, isolated_base: Option<usize>) -> Output {
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let facts = Facts {
            frame_extent: 32,
            outgoing: BTreeSet::new(),
            isolated_base,
            aliases: BTreeMap::from([
                ("test__value0".into(), (8, 1)),
                ("test__arg0".into(), (0, 1)),
            ]),
            globals: BTreeMap::from([("__eb_obj_data".into(), (4, false))]),
        };
        let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), return_live);
        allocate(&lines, &BTreeSet::from([8, 9, 10]), &analysis, &facts)
    }

    #[test]
    fn isolated_pointer_access_can_only_cross_an_unrelated_x_snapshot() {
        for op in ["lda", "sta"] {
            for (pointer, allowed) in [(6, 0), (7, 0), (8, 0), (9, 1), (31, 0)] {
                let source = format!(
                    "lda #2\nsta test__value0\nlda #7\n{op} (__eb_frames+{pointer}),y\nlda __eb_frames+8\nrts"
                );
                let result = trial(&source, StateSet::A, Some(7));
                assert_eq!(result.stats.stores_removed, allowed, "{source}");
                assert_eq!(run(&source, StateSet::A).stats.stores_removed, 0);
                let busy = trial(&source, StateSet::A | StateSet::X, Some(7));
                assert_eq!(busy.stats.stores_removed, 0);
            }
        }
    }

    #[test]
    fn a_snapshot_lives_in_x_across_unrelated_accumulator_work() {
        let result = run("lda test__arg0\nsta __eb_frames+8\nlda __eb_obj_data+1\neor #66\nsta __eb_frames+2\nlda test__value0\nsta __eb_frames+3\nrts", StateSet::EMPTY);
        assert_eq!(
            result.stats,
            Stats {
                allocated_ranges: 1,
                stores_removed: 1,
                loads_replaced: 1,
                bytes_saved: 4,
                cycles_saved: 4
            }
        );
        assert_eq!(result.lines.join("\n"), "lda test__arg0\n    tax\nlda __eb_obj_data+1\neor #66\nsta __eb_frames+2\n    txa\nsta __eb_frames+3\nrts");
    }

    #[test]
    fn global_store_metadata_allows_ranges_without_weakening_unknown_alias_barriers() {
        for target in ["(__eb_dst),y", "__eb_obj_data+1,y"] {
            let source = format!("lda test__arg0\nsta __eb_frames+8\nlda #42\nsta {target} ; cc8b:global-store\nlda __eb_frames+8\nsta __eb_frames+2\nrts");
            let output = run(&source, StateSet::EMPTY);
            assert_eq!(output.stats.allocated_ranges, 1);
            assert_eq!(output.stats.stores_removed, 1);
            assert!(output.lines.contains(&"    tax".into()));
            assert!(
                !output.lines.contains(&"    tay".into()),
                "Y is an addressing input"
            );
            assert!(
                output
                    .lines
                    .iter()
                    .any(|line| line.contains("cc8b:global-store")),
                "the actual global write remains"
            );
        }
        for instruction in [
            "sta (__eb_dst),y",
            "sta ($40),y ; cc8b:global-store",
            "sta $8000,y ; cc8b:global-store",
            "jsr unknown ; cc8b:global-store",
            "inc __eb_obj_data,x ; cc8b:global-store",
        ] {
            let source = format!("lda test__arg0\nsta __eb_frames+8\nlda #42\n{instruction}\nlda __eb_frames+8\nsta __eb_frames+2\nrts");
            assert_eq!(
                run(&source, StateSet::EMPTY).stats.allocated_ranges,
                0,
                "{instruction}"
            );
        }
    }

    #[test]
    fn block_boundaries_and_memory_only_uses_keep_the_canonical_spill() {
        for tail in [
            "adc __eb_frames+8\nrts",
            "bne done\ndone:\nlda __eb_frames+8\nrts",
            "jsr unknown\nrts",
            "lda ($40),y\nrts",
        ] {
            let source =
                format!("lda test__arg0\nsta __eb_frames+8\nlda #42\nlda __eb_frames+8\n{tail}");
            let result = run(&source, StateSet::EMPTY);
            if tail.starts_with("jsr") {
                // An unknown call may observe X/Y, so neither is free.
                assert_eq!(result.stats.allocated_ranges, 0);
            } else {
                assert_eq!(result.stats.stores_removed, 0, "{tail}");
                assert!(result.lines.iter().any(|line| line == "sta __eb_frames+8"));
            }
        }
    }

    #[test]
    fn live_flags_are_preserved_and_sta_does_not_invent_accumulator_flags() {
        let unsafe_flags =
            "lda test__arg0\ncmp #7\nsta __eb_frames+8\nphp\nlda #42\nlda __eb_frames+8\nrts";
        assert_eq!(run(unsafe_flags, StateSet::EMPTY).stats.allocated_ranges, 0);
        let safe_flags = unsafe_flags.replace("cmp #7", "adc #7");
        assert_eq!(run(&safe_flags, StateSet::EMPTY).stats.stores_removed, 1);
        let dead_flags = unsafe_flags.replace("php", "lda #12");
        assert_eq!(run(&dead_flags, StateSet::EMPTY).stats.stores_removed, 1);
    }

    #[test]
    fn physical_register_liveness_clobbers_and_return_contracts_constrain_choices() {
        let busy = "ldx #11\nldy #22\nlda test__arg0\nsta __eb_frames+8\nlda #42\nlda __eb_frames+8\nstx __eb_frames+2\nsty __eb_frames+3\nrts";
        assert_eq!(run(busy, StateSet::EMPTY).stats.allocated_ranges, 0);
        let clobber = "lda test__arg0\nsta __eb_frames+8\nldx #11\nlda #42\nlda __eb_frames+8\nrts";
        assert!(run(clobber, StateSet::EMPTY)
            .lines
            .contains(&"    tay".into()));
        let returned = "lda test__arg0\nsta __eb_frames+8\nlda #42\nlda __eb_frames+8\nrts";
        let result = run(returned, StateSet::A | StateSet::X);
        assert!(result.lines.contains(&"    tay".into()));
        assert!(!result.lines.contains(&"    tax".into()));
    }

    #[test]
    fn overlapping_new_ranges_reserve_both_registers_and_reused_slots_get_new_definitions() {
        let source = "lda test__arg0\nsta __eb_frames+8\nlda __eb_obj_data\nsta __eb_frames+9\nlda #42\nlda __eb_frames+8\nsta __eb_frames+2\nlda __eb_frames+9\nsta __eb_frames+3\nlda #33\nsta __eb_frames+8\nlda #44\nlda __eb_frames+8\nrts";
        let result = run(source, StateSet::EMPTY);
        assert_eq!(result.stats.allocated_ranges, 3);
        assert_eq!(result.stats.stores_removed, 3);
        assert!(result.lines.contains(&"    tax".into()));
        assert!(result.lines.contains(&"    tay".into()));
    }

    #[test]
    fn unknown_numeric_indexed_and_out_of_object_accesses_stop_ranges() {
        for access in [
            "sta $1234",
            "lda ($40),y",
            "lda __eb_obj_data,y",
            "lda __eb_obj_data+4",
            "sta __eb_frames+32",
            "lda test__arg0+1",
            "lda __eb_obj_data-1",
            "lda __eb_obj_data+9223372036854775807+1",
            "lda #<(__eb_frames+8)",
            "mystery",
        ] {
            let source = format!(
                "lda test__arg0\nsta __eb_frames+8\n{access}\nlda #42\nlda __eb_frames+8\nrts"
            );
            assert_eq!(
                run(&source, StateSet::EMPTY).stats.allocated_ranges,
                0,
                "{access}"
            );
        }
    }

    #[test]
    fn ordinary_byte_redefinition_closes_a_range_but_rmw_does_not() {
        let base = "lda test__arg0\nsta __eb_frames+8\nlda #42\nlda __eb_frames+8\n";
        let overwritten = run(&format!("{base}sta test__value0\nrts"), StateSet::EMPTY);
        assert_eq!(overwritten.stats.stores_removed, 1);
        let updated = run(&format!("{base}inc test__value0\nrts"), StateSet::EMPTY);
        assert_eq!(updated.stats.stores_removed, 0);
    }

    #[test]
    fn register_store_redefinition_still_observes_its_original_register_input() {
        for (setup, store, allowed, forbidden) in [
            ("ldx #37", "stx", "    tay", "    tax"),
            ("ldy #37", "sty", "    tax", "    tay"),
        ] {
            let source = format!("{setup}\nlda test__arg0\nsta __eb_frames+8\nlda #42\nlda __eb_frames+8\n{store} __eb_frames+8\nrts");
            let result = run(&source, StateSet::EMPTY);
            assert_eq!(result.stats.stores_removed, 1);
            assert!(result.lines.contains(&allowed.into()));
            assert!(!result.lines.contains(&forbidden.into()));
            assert!(result.lines.contains(&format!("{store} __eb_frames+8")));
        }
    }

    #[test]
    fn three_simultaneous_snapshots_leave_one_in_memory() {
        let source = "lda test__arg0\nsta __eb_frames+8\nlda __eb_obj_data\nsta __eb_frames+9\nlda __eb_obj_data+1\nsta __eb_frames+10\nlda __eb_frames+8\nsta __eb_frames+2\nlda __eb_frames+9\nsta __eb_frames+3\nlda __eb_frames+10\nrts";
        let result = run(source, StateSet::EMPTY);
        assert_eq!(result.stats.allocated_ranges, 2);
        assert_eq!(result.stats.stores_removed, 2);
        assert!(result.lines.iter().any(|line| line == "sta __eb_frames+10"));
        assert!(result.lines.iter().any(|line| line == "lda __eb_frames+10"));
    }

    #[test]
    fn analysis_budget_never_discards_a_live_canonical_spill() {
        let source = format!("lda test__arg0\nsta __eb_frames+8\nlda #42\nlda __eb_frames+8\n{}lda __eb_frames+8\nrts", "nop\n".repeat(MAX_RANGE_LINES));
        let result = run(&source, StateSet::EMPTY);
        assert_eq!(result.stats.allocated_ranges, 1);
        assert_eq!(result.stats.loads_replaced, 1);
        assert_eq!(result.stats.stores_removed, 0);
        assert!(result.lines.iter().any(|line| line == "sta __eb_frames+8"));
        assert!(result.lines.iter().any(|line| line == "lda __eb_frames+8"));
    }
}
