//! Retain the current accumulator value of an ordinary allocated global byte.
//!
//! Qualification comes from trusted emitter metadata, not a symbol's spelling.
//! At a join all reachable predecessors must agree on the address in A.
//! Stores remain observable; only a redundant, explicitly ordinary LDA can go.
use super::register_alloc::{memory_writes, Facts, Location};
use super::register_forward;
use super::register_liveness::{Analysis, LineEffects};
#[cfg(test)]
use super::{Frame, Program};
use super::{Function, Inst};
use crate::machine::{Flow, MemoryEffect, Opcode, StateSet};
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

fn ordinary_stores(function: &Function) -> bool {
    !function.instructions.iter().any(|inst| {
        matches!(
            inst,
            Inst::Store { volatile: true, .. } | Inst::FarStore { .. }
        )
    })
}

/// Called only on raw compiler emission, before assembly rewrites.
pub(super) fn annotate(source: &str, function: &Function) -> String {
    let ordinary_loads = ordinary_loads(function);
    let ordinary_stores = ordinary_stores(function);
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

// Data-flow identity names a storage byte, optionally relative to the
// *current* X or Y. An index write always invalidates such an identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GlobalByte<'a> {
    object: &'a str,
    offset: usize,
    index: StateSet,
}

#[derive(Clone, Copy)]
enum Update<'a> {
    Remember(GlobalByte<'a>),
    Forget,
    Preserve,
}

impl<'a> Update<'a> {
    /// Only the original emitter can certify an ordinary direct access or
    /// the bounds of an indexed one. A bounds proof alone does not exclude
    /// a volatile read or write. An indirect operand never has a fixed base.
    fn classify(line: &str, effect: &'a LineEffects, facts: &Facts, stores: bool) -> Self {
        if !effect.known || effect.flow == Flow::Call {
            return Self::Forget;
        }
        if matches!(
            effect.memory,
            MemoryEffect::None | MemoryEffect::Stack { .. }
        ) {
            return if effect.writes.intersects(StateSet::A) {
                Self::Forget
            } else {
                Self::Preserve
            };
        }
        let write = memory_writes(effect.opcode);
        let arg = effect.operand.as_str();
        let (base, index) = if effect.global_access {
            if let Some(base) = arg.strip_suffix(",x") {
                (base, StateSet::X)
            } else if let Some(base) = arg.strip_suffix(",y") {
                (base, StateSet::Y)
            } else {
                return Self::Forget;
            }
        } else {
            (arg, StateSet::EMPTY)
        };
        if let Some((object, offset)) = facts.global_byte(base, write) {
            let marked = |marker| {
                effect.global_access
                    || line
                        .split_once(';')
                        .is_some_and(|(_, text)| text.trim() == marker)
            };
            let ordinary = match effect.opcode {
                Some(Opcode::Lda) => marked(LOAD_MARKER),
                Some(Opcode::Sta) => stores && marked(STORE_MARKER),
                _ => false,
            };
            if ordinary {
                return Self::Remember(GlobalByte {
                    object,
                    offset,
                    index,
                });
            }
            if !write && !effect.writes.intersects(StateSet::A) {
                return Self::Preserve;
            }
        } else if !effect.writes.intersects(StateSet::A)
            && (matches!(facts.location(arg, write), Some(Location::Frame(_)))
                || super::scratch_byte(arg).is_some())
        {
            return Self::Preserve;
        }
        // An arbitrary write, including a bounded indirect STA, may alias
        // the held byte. Unknown reads can have device side effects.
        Self::Forget
    }
}

pub(super) fn optimize(
    lines: &[String],
    analysis: &Analysis,
    facts: &Facts,
    function: &Function,
) -> Output {
    let unchanged = || Output {
        lines: lines.to_vec(),
        stats: Stats::default(),
    };
    let n = lines.len();
    if n > MAX_LINES
        || analysis.effects.len() != n
        || analysis.successors.len() != n
        || analysis.live_in.len() != n
        || analysis.live_out.len() != n
        || !analysis.complete_control_flow()
        || !ordinary_loads(function)
    {
        return unchanged();
    }
    let stores = ordinary_stores(function);
    let changes: Vec<_> = lines
        .iter()
        .zip(&analysis.effects)
        .map(|(line, effect)| Update::classify(line, effect, facts, stores))
        .collect();
    let Some(values) = register_forward::solve(
        analysis,
        None,
        |a, b| if a == b { *a } else { None },
        |at, incoming| match changes[at] {
            Update::Remember(byte) => Some(byte),
            Update::Forget => None,
            Update::Preserve => incoming
                .filter(|byte: &GlobalByte| !analysis.effects[at].writes.intersects(byte.index)),
        },
    ) else {
        return unchanged();
    };
    let mut remove: Vec<_> = changes
        .iter()
        .enumerate()
        .map(|(at, change)| {
            let Update::Remember(byte) = change else {
                return false;
            };
            analysis.effects[at].opcode == Some(Opcode::Lda) && values[at] == Some(Some(*byte))
        })
        .collect();
    if !register_forward::validate_reloads(analysis, &mut remove, |_| false) {
        return unchanged();
    }
    let loads_removed = remove.iter().filter(|&&omit| omit).count();
    Output {
        lines: lines
            .iter()
            .zip(remove)
            .filter(|(_, omit)| !omit)
            .map(|(line, _)| line.clone())
            .collect(),
        stats: Stats {
            loads_removed,
            bytes_saved: 3 * loads_removed,
            cycles_saved: 4 * loads_removed,
        },
    }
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
        optimize(
            &lines,
            &analysis,
            &Facts::new(&program, &function, &frame),
            &function,
        )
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
    fn agreeing_predecessors_keep_the_byte_but_not_stale_flags() {
        let read = load("__eb_obj_data");
        let body = format!("{read}\ncmp #10\nbcc done\n{read}\ncmp #20\ndone:\n{read}\nrts");
        let out = run(&body);
        assert_eq!(out.stats.loads_removed, 2);
        assert_eq!(out.lines.iter().filter(|line| **line == read).count(), 1);
        // The fallthrough reload must refresh Z after CMP before branching.
        let out = run(&body.replace("cmp #20", "beq done"));
        assert_eq!(out.stats.loads_removed, 1);
        assert!(out.lines.join("\n").contains(&format!("{read}\nbeq done")));

        // Both arms can put different values in A as long as they also
        // write the corresponding value to the same ordinary object.
        let save = store("__eb_obj_data");
        let source = format!(
            "bne right\nlda #1\n{save}\njmp done\nright:\nlda #2\n{save}\ndone:\n{read}\nphp\nrts"
        );
        assert_eq!(run(&source).stats.loads_removed, 1);
        assert_eq!(
            run(&source.replace("lda #2", "ldx #2")).stats.loads_removed,
            0
        );
    }

    #[test]
    fn joins_and_backedges_require_agreement_including_entry() {
        let read = load("__eb_obj_data");
        for middle in [
            "join:",
            "beq join\njoin:",
            "jmp join\njoin:",
            "spin:\ndex\nbne spin",
        ] {
            let source = format!("{read}\n{middle}\n{read}\nrts");
            assert_eq!(run(&source).stats.loads_removed, 1, "{middle}");
        }
        for middle in [
            "bmi join\nlda #0\njoin:",
            "bne join\ninc __eb_obj_data\njoin:",
            "bcs join\nsta (__eb_dst),y ; cc8b:global-store\njoin:",
            "bmi join\njsr callee\njoin:",
            "beq missing",
            "jmp (__eb_dst)",
        ] {
            let source = format!("{read}\n{middle}\n{read}\nrts");
            assert_eq!(run(&source).stats.loads_removed, 0, "{middle}");
        }
        let loop_body = format!("{read}\nhead:\n{read}\nlda #0\ndex\nbne head\nrts");
        assert_eq!(run(&loop_body).stats.loads_removed, 0);
        let entry = format!("again:\n{read}\nbne again\nrts");
        assert_eq!(run(&entry).stats.loads_removed, 0);
    }

    #[test]
    fn joined_reloads_cannot_supply_their_own_flag_proof() {
        let read = load("__eb_obj_data");
        let source = format!(
            "{read}\ncmp #1\nbcc left\n{read}\njmp end\nleft:\n{read}\nend:\n{read}\nphp\nrts"
        );
        let out = run(&source);
        assert_eq!(out.stats.loads_removed, 2);
        assert!(out.lines.join("\n").contains(&format!("end:\n{read}\nphp")));
    }

    #[test]
    fn indexed_access_needs_proven_bounds_and_the_same_index() {
        for (index, step, unrelated) in [("x", "inx", "iny"), ("y", "dey", "dex")] {
            let read = format!("lda __eb_obj_data+1,{index} ; cc8b:global-load");
            let save = format!("sta __eb_obj_data+2-1,{index} ; cc8b:global-store");
            for producer in [&read, &save] {
                for middle in ["nop", unrelated, "cmp #5\nbne join\njoin:"] {
                    let source = format!("{producer}\n{middle}\n{read}\nrts");
                    assert_eq!(run(&source).stats.loads_removed, 1, "{source}");
                }
                for middle in [
                    step,
                    "sta __eb_obj_data",
                    "jsr helper",
                    "inc __eb_obj_data+1",
                ] {
                    let source = format!("{producer}\n{middle}\n{read}\nrts");
                    assert_eq!(run(&source).stats.loads_removed, 0, "{source}");
                }
            }
            let source = format!("{read}\nbcs join\n{step}\njoin:\n{read}\nrts");
            assert_eq!(run(&source).stats.loads_removed, 0);
        }
        for first in [
            "lda __eb_obj_data,x",
            "lda __eb_obj_data+8,x ; cc8b:global-load",
            "lda __eb_obj_data,y ; cc8b:global-load",
            "lda __eb_obj_data+1,x ; cc8b:global-load",
            "lda __eb_obj_data ; cc8b:ordinary-global-load",
            "lda (__eb_src),y ; cc8b:global-load",
            "sta __eb_obj_data,x",
        ] {
            let source = format!("{first}\nlda __eb_obj_data,x ; cc8b:global-load\nrts");
            assert_eq!(run(&source).stats.loads_removed, 0, "{first}");
        }
    }

    #[test]
    fn bounded_indexed_reads_do_not_imply_ordinary_accesses() {
        let (program, mut function, frame) = context();
        let read = "lda __eb_obj_data,y ; cc8b:global-load";
        let save = "sta __eb_obj_data,y ; cc8b:global-store";
        let removed = |first: &str, f: &Function| {
            let lines = vec![first.to_owned(), read.to_owned(), "rts".to_owned()];
            let live = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), StateSet::A);
            optimize(&lines, &live, &Facts::new(&program, f, &frame), f)
                .stats
                .loads_removed
        };
        assert_eq!(removed(save, &function), 1);
        function.instructions.push(Inst::Store {
            address: 1,
            src: 0,
            volatile: true,
        });
        assert_eq!(removed(save, &function), 0);
        assert_eq!(removed(read, &function), 1);
        function.instructions.push(Inst::Load {
            dst: 0,
            address: 1,
            volatile: true,
        });
        assert_eq!(removed(read, &function), 0);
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
                optimize(
                    &lines,
                    &a,
                    &Facts::new(&program, &function, &frame),
                    &function
                )
                .lines,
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
