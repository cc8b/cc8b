//! Retain the current accumulator value of an ordinary allocated global byte.
//!
//! Qualification comes from trusted emitter metadata, not a symbol's spelling.
//! Relations follow fallthrough paths and never cross a possible second entry.
//! Stores remain observable; only a redundant, explicitly ordinary LDA can go.
use super::register_alloc::{memory_writes, Facts, Location};
use super::register_liveness::Analysis;
use super::{Frame, Function, Inst, Program};
use crate::machine::{Flow, MemoryEffect, Opcode, State, StateSet};
use std::fmt::Write;

pub(super) const LOAD_MARKER: &str = "cc8b:ordinary-global-load";
pub(super) const STORE_MARKER: &str = "cc8b:ordinary-global-store";
const MAX_LINES: usize = 65_536;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub loads_removed: usize,
    pub bytes_saved: usize,
    pub cycles_saved: usize,
}

pub(super) struct Output {
    pub lines: Vec<String>,
    pub stats: Stats,
}

/// Reject mixed volatile/ordinary access functions. This also covers deferred
/// Known::Storage operands, which can originate only from ordinary IR loads.
pub(super) fn ordinary_loads(function: &Function) -> bool {
    !function.instructions.iter().any(|inst| {
        matches!(
            inst,
            Inst::Load { volatile: true, .. } | Inst::FarLoad { .. }
        )
    })
}

/// Called only on raw compiler emission, before assembly rewrites.
pub(super) fn annotate(source: &str, function: &Function) -> String {
    let ordinary_loads = ordinary_loads(function);
    let ordinary_stores = !function.instructions.iter().any(|inst| {
        matches!(
            inst,
            Inst::Store { volatile: true, .. } | Inst::FarStore { .. }
        )
    });
    let mut output = String::with_capacity(source.len());
    for line in source.lines() {
        let marker = if !line.contains(';') {
            let text = line.trim();
            text.split_once(char::is_whitespace)
                .and_then(|(op, operand)| {
                    let operand = operand.trim();
                    if !operand.starts_with("__eb_obj_") || operand.contains([',', '(', ')']) {
                        return None;
                    }
                    match op {
                        "lda" if ordinary_loads => Some(LOAD_MARKER),
                        "sta" if ordinary_stores => Some(STORE_MARKER),
                        _ => None,
                    }
                })
        } else {
            None
        };
        if let Some(marker) = marker {
            writeln!(output, "{line} ; {marker}").unwrap();
        } else {
            writeln!(output, "{line}").unwrap();
        }
    }
    output
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GlobalByte {
    object: String,
    offset: usize,
}

/// Facts checks the named object's own extent and write permission, before
/// normalization can merge alternate addend spellings. No numeric, indexed,
/// function, frame, scratch or out-of-object operand can acquire this identity.
fn global_byte(operand: &str, write: bool, facts: &Facts) -> Option<GlobalByte> {
    if !operand.starts_with("__eb_obj_") || facts.location(operand, write) != Some(Location::Other)
    {
        return None;
    }
    let end = operand.find(['+', '-']).unwrap_or(operand.len());
    let (name, mut rest) = operand.split_at(end);
    let mut offset = 0i64;
    while !rest.is_empty() {
        let sign = rest.as_bytes()[0];
        rest = &rest[1..];
        let end = rest.find(['+', '-']).unwrap_or(rest.len());
        let amount = rest[..end].parse::<i64>().ok()?;
        offset = if sign == b'+' {
            offset.checked_add(amount)?
        } else {
            offset.checked_sub(amount)?
        };
        rest = &rest[end..];
    }
    Some(GlobalByte {
        object: name.to_owned(),
        offset: usize::try_from(offset).ok()?,
    })
}

fn marked(line: &str, expected: &str) -> bool {
    line.split_once(';')
        .is_some_and(|(_, comment)| comment.trim() == expected)
}

pub(super) fn optimize(
    lines: &[String],
    analysis: &Analysis,
    program: &Program,
    function: &Function,
    frame: &Frame,
) -> Output {
    let mut output = Output {
        lines: lines.to_vec(),
        stats: Stats::default(),
    };
    let n = lines.len();
    if n > MAX_LINES
        || analysis.effects.len() != n
        || analysis.successors.len() != n
        || analysis.live_in.len() != n
        || analysis.live_out.len() != n
        || analysis.successors.iter().flatten().any(|&next| next >= n)
        || analysis.effects.iter().any(|effect| !effect.known)
    {
        return output;
    }
    let facts = Facts::new(program, function, frame);
    let mut accumulator = None;
    let mut nz_matches_a = false;
    // The entry ABI is binary. A function without SED/PLP stays binary across
    // every compiler-generated edge/call; otherwise joins conservatively lose
    // that fact. This avoids treating NMOS decimal ADC/SBC flags as adjusted A.
    let binary_only = !analysis
        .effects
        .iter()
        .any(|effect| matches!(effect.opcode, Some(Opcode::Sed | Opcode::Plp)));
    let mut binary = true;
    output.lines.clear();
    for (at, line) in lines.iter().enumerate() {
        let effect = &analysis.effects[at];
        let write = memory_writes(effect.opcode);
        let global = global_byte(&effect.operand, write, &facts);
        let ordinary_load = effect.opcode == Some(Opcode::Lda) && marked(line, LOAD_MARKER);
        let ordinary_store = effect.opcode == Some(Opcode::Sta) && marked(line, STORE_MARKER);
        if ordinary_load
            && global.is_some()
            && global == accumulator
            && (nz_matches_a || !analysis.live_out[at].intersects(StateSet::N | StateSet::Z))
        {
            output.stats.loads_removed += 1;
            output.stats.bytes_saved += 3;
            output.stats.cycles_saved += 4;
            // The omitted load does not establish a new N/Z definition.
            continue;
        }
        output.lines.push(line.clone());
        // A conditional branch preserves A, memory and status on its
        // fallthrough edge. Its target label is still an entry barrier.
        if !matches!(effect.flow, Flow::Next | Flow::Branch)
            || effect.opcode.is_none() && effect.barrier
        {
            accumulator = None;
            nz_matches_a = false;
            binary = binary_only || at == 0;
            continue;
        }
        if !matches!(
            effect.memory,
            MemoryEffect::None | MemoryEffect::Stack { .. }
        ) {
            let private = matches!(
                facts.location(&effect.operand, write),
                Some(Location::Frame(_))
            ) || super::scratch_byte(&effect.operand).is_some();
            if !private && (write || global.is_none()) {
                // Even a bounded indirect global write can hit the held byte.
                // Only an ordinary direct STA proves a new exact A relation.
                accumulator = if ordinary_store { global.clone() } else { None };
            }
        }
        if effect.writes.contains(State::A) {
            accumulator = if ordinary_load { global } else { None };
        }
        if effect.writes.intersects(StateSet::N | StateSet::Z) {
            nz_matches_a = (effect.writes.contains(State::A)
                && (!matches!(effect.opcode, Some(Opcode::Adc | Opcode::Sbc)) || binary))
                || matches!(effect.opcode, Some(Opcode::Tax | Opcode::Tay));
        } else if effect.writes.contains(State::A) {
            nz_matches_a = false;
        }
        if effect.writes.contains(State::D) {
            binary = effect.opcode == Some(Opcode::Cld);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::super::register_liveness::analyze;
    use super::*;
    use crate::c99::ir::{Object, ValueType};
    use std::collections::BTreeMap;

    fn context() -> (Program, Function, Frame) {
        let function = Function {
            name: "test".into(),
            params: vec![],
            return_type: Some(ValueType::BYTE),
            locals: vec![],
            values: vec![],
            instructions: vec![],
        };
        let program = Program {
            functions: vec![function.clone()],
            roots: vec![],
            objects: [false, true]
                .into_iter()
                .map(|read_only| Object {
                    placement: Default::default(),
                    name: if read_only { "rom" } else { "data" }.into(),
                    data: vec![0; 8],
                    relocations: vec![],
                    read_only,
                    alignment: 1,
                })
                .collect(),
        };
        (
            program,
            function,
            Frame {
                size: 32,
                ..Frame::default()
            },
        )
    }
    fn run(source: &str) -> Output {
        let (program, function, frame) = context();
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let analysis = analyze(
            &lines,
            &BTreeMap::new(),
            &BTreeMap::new(),
            StateSet::A | StateSet::D,
        );
        optimize(&lines, &analysis, &program, &function, &frame)
    }
    fn load(operand: &str) -> String {
        format!("lda {operand} ; {LOAD_MARKER}")
    }
    fn store(operand: &str) -> String {
        format!("sta {operand} ; {STORE_MARKER}")
    }

    #[test]
    fn ordinary_load_store_and_alias_spellings_have_exact_cost() {
        let source = format!(
            "{}\nsta __eb_frames+3\ntax\n{}\nrts",
            load("__eb_obj_data+1+2"),
            load("__eb_obj_data+4-1")
        );
        let output = run(&source);
        assert_eq!(
            output.stats,
            Stats {
                loads_removed: 1,
                bytes_saved: 3,
                cycles_saved: 4
            }
        );
        let source = format!(
            "lda #7\n{}\n{}\nphp\nrts",
            store("__eb_obj_data"),
            load("__eb_obj_data+0")
        );
        assert_eq!(run(&source).stats.loads_removed, 1);
    }

    #[test]
    fn unmarked_reads_and_stores_do_not_authorize_retention() {
        for first in ["lda __eb_obj_data", "sta __eb_obj_data"] {
            assert_eq!(
                run(&format!("{first}\n{}\nrts", load("__eb_obj_data")))
                    .stats
                    .loads_removed,
                0
            );
        }
        assert_eq!(
            run(&format!(
                "{}\nlda __eb_obj_data\nrts",
                load("__eb_obj_data")
            ))
            .stats
            .loads_removed,
            0
        );
    }

    #[test]
    fn readonly_and_out_of_bounds_stores_cannot_seed_a_relation() {
        for target in [
            "__eb_obj_rom",
            "__eb_obj_data+8",
            "__eb_obj_data-1",
            "__eb_obj_missing",
            "$9000",
            "__eb_frames+3",
        ] {
            let source = format!("lda #7\n{}\n{}\nrts", store(target), load(target));
            assert_eq!(run(&source).stats.loads_removed, 0, "{target}");
        }
        assert_eq!(
            run(&format!(
                "{}\n{}\nrts",
                load("__eb_obj_rom"),
                load("__eb_obj_rom+0")
            ))
            .stats
            .loads_removed,
            1
        );
    }

    #[test]
    fn interrupted_flags_require_a_real_reload() {
        for middle in ["ldx #0", "cmp #3", "bit __eb_obj_data", "plp"] {
            let source = format!(
                "{}\n{middle}\n{}\nphp\nrts",
                load("__eb_obj_data"),
                load("__eb_obj_data")
            );
            assert_eq!(run(&source).stats.loads_removed, 0, "{middle}");
        }
        let source = format!(
            "{}\nldx #0\n{}\nlda #9\nrts",
            load("__eb_obj_data"),
            load("__eb_obj_data")
        );
        assert_eq!(run(&source).stats.loads_removed, 1);
    }

    #[test]
    fn decimal_or_restored_mode_does_not_falsely_describe_adjusted_a_flags() {
        for mode in ["sed", "plp"] {
            let source = format!(
                "{mode}\nlda #$99\nclc\nadc #1\n{}\n{}\nphp\ncld\nrts",
                store("__eb_obj_data"),
                load("__eb_obj_data")
            );
            assert_eq!(run(&source).stats.loads_removed, 0, "{mode}");
        }
    }

    #[test]
    fn writes_rmw_calls_and_unknown_aliases_invalidate_memory_identity() {
        for middle in [
            "sta __eb_obj_data",
            "stx __eb_obj_data",
            "inc __eb_obj_data",
            "sta (__eb_dst),y ; cc8b:global-store",
            "sta $9000",
            "jsr callee",
            "ldx $9000",
        ] {
            let source = format!(
                "{}\n{middle}\n{}\nrts",
                load("__eb_obj_data"),
                load("__eb_obj_data")
            );
            assert_eq!(run(&source).stats.loads_removed, 0, "{middle}");
        }
    }

    #[test]
    fn only_bounded_private_memory_preserves_the_global_relation() {
        for middle in ["sta __eb_frames+31", "sta __eb_src+0", "inc __eb_tmp"] {
            let source = format!(
                "{}\n{middle}\n{}\nlda #0\nrts",
                load("__eb_obj_data"),
                load("__eb_obj_data")
            );
            assert_eq!(run(&source).stats.loads_removed, 1, "{middle}");
        }
        for middle in ["sta __eb_frames+32", "sta __eb_src+2", "sta unknown"] {
            let source = format!(
                "{}\n{middle}\n{}\nrts",
                load("__eb_obj_data"),
                load("__eb_obj_data")
            );
            assert_eq!(run(&source).stats.loads_removed, 0, "{middle}");
        }
    }

    #[test]
    fn flags_of_removed_loads_do_not_authorize_later_deletions() {
        let source = format!(
            "{}\nldx #0\n{}\n{}\nphp\nrts",
            load("__eb_obj_data"),
            load("__eb_obj_data"),
            load("__eb_obj_data")
        );
        assert_eq!(run(&source).stats.loads_removed, 1);
    }

    #[test]
    fn only_the_fallthrough_of_a_conditional_retains_the_ordinary_byte() {
        let read = load("__eb_obj_data");
        let body = format!("{read}\ncmp #10\nbcc done\n{read}\ncmp #20\ndone:\n{read}\nrts");
        let out = run(&body);
        assert_eq!(out.stats.loads_removed, 1);
        assert_eq!(out.lines.iter().filter(|line| **line == read).count(), 2);
        // CMP's Z is still live here, so the load must refresh it.
        assert_eq!(
            run(&body.replace("cmp #20", "beq done"))
                .stats
                .loads_removed,
            0
        );
    }

    #[test]
    fn control_flow_boundaries_discard_local_relations() {
        for middle in ["join:", "beq join\njoin:", "jmp join\njoin:"] {
            let source = format!(
                "{}\n{middle}\n{}\nrts",
                load("__eb_obj_data"),
                load("__eb_obj_data")
            );
            assert_eq!(run(&source).stats.loads_removed, 0, "{middle}");
        }
    }

    #[test]
    fn invalid_markers_and_addressing_forms_fail_closed() {
        for target in [
            "__eb_obj_data,x",
            "(__eb_src),y",
            "__eb_obj_data+999999999999999999999999",
        ] {
            assert_eq!(
                run(&format!("{}\n{}\nrts", load(target), load(target)))
                    .stats
                    .loads_removed,
                0
            );
        }
        for marker in [
            "cc8b:ordinary-global-load extra",
            "prefix cc8b:ordinary-global-load",
            "cc8b:ordinary-global-store",
        ] {
            let line = format!("lda __eb_obj_data ; {marker}");
            assert_eq!(run(&format!("{line}\n{line}\nrts")).stats.loads_removed, 0);
        }
    }

    #[test]
    fn annotation_requires_a_whole_function_ordinary_access_proof() {
        let (_, mut function, _) = context();
        let raw = "lda __eb_obj_data\nsta __eb_obj_data\nlda __eb_obj_data,y\nlda $9000\n";
        let marked = annotate(raw, &function);
        assert_eq!(marked.matches(LOAD_MARKER).count(), 1);
        assert_eq!(marked.matches(STORE_MARKER).count(), 1);
        function.instructions.push(Inst::Load {
            dst: 0,
            address: 1,
            volatile: true,
        });
        assert!(!annotate(raw, &function).contains(LOAD_MARKER));
        assert!(annotate(raw, &function).contains(STORE_MARKER));
        function.instructions.push(Inst::Store {
            address: 1,
            src: 0,
            volatile: true,
        });
        assert!(!annotate(raw, &function).contains(STORE_MARKER));
    }

    #[test]
    fn incomplete_analysis_and_unknown_instructions_fail_closed() {
        let (program, function, frame) = context();
        let lines = vec![load("__eb_obj_data"), load("__eb_obj_data")];
        let original = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), StateSet::A);
        for kind in 0..5 {
            let mut a = original.clone();
            match kind {
                0 => {
                    a.effects.pop();
                }
                1 => {
                    a.live_in.pop();
                }
                2 => {
                    a.live_out.pop();
                }
                3 => {
                    a.successors.pop();
                }
                _ => a.successors[0].push(lines.len()),
            }
            assert_eq!(
                optimize(&lines, &a, &program, &function, &frame).lines,
                lines
            );
        }
        assert_eq!(
            run(&format!("{}\nunknown\n{}", lines[0], lines[1]))
                .stats
                .loads_removed,
            0
        );
    }
}
