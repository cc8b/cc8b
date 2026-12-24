//! Assign complete live regions to cheaper registers. Swap X and Y when
//! zero-page addressing gets shorter, or let an existing copy in A or X
//! serve every use of a temporary. Include every reaching definition at
//! a join and preserve flags as well as the routine's register contract.

use super::{
    register_liveness::{Analysis, LineEffects},
    selection::instruction_bytes_in,
};
use crate::machine::{Flow, Opcode, StateSet};
use std::collections::BTreeSet;

/// Only use symmetric operations. A shorter address mode is safe only for
/// an in-object index into a global placed wholly on the direct page.
fn exchange(e: &LineEffects, direct: &BTreeSet<String>) -> Option<(String, usize)> {
    use Opcode::*;
    let op = e.opcode?;
    let other = match op {
        Ldx => Ldy,
        Ldy => Ldx,
        Stx => Sty,
        Sty => Stx,
        Cpx => Cpy,
        Cpy => Cpx,
        Tax => Tay,
        Tay => Tax,
        Txa => Tya,
        Tya => Txa,
        Inx => Iny,
        Iny => Inx,
        Dex => Dey,
        Dey => Dex,
        Lda | Sta | Adc | Sbc | And | Ora | Eor | Cmp if e.global_access => op,
        _ => return None,
    };
    let mut line = format!("    {}", other.mnemonic());
    if let Some((base, index)) = e.operand.rsplit_once(',') {
        // In particular, (zp),Y is not interchangeable with (zp,X).
        if !e.global_access || !base.starts_with("__eb_obj_") {
            return None;
        }
        let index = match index {
            "x" => "y",
            "y" => "x",
            _ => return None,
        };
        let before = format!("{} {}", op.mnemonic(), e.operand);
        line.push_str(&format!(" {base},{index}"));
        let saved = instruction_bytes_in(&before, direct)?
            .checked_sub(instruction_bytes_in(line.trim(), direct)?)?;
        line.push_str(if op == Sta {
            " ; cc8b:global-store"
        } else {
            " ; cc8b:global-load"
        });
        return Some((line, saved));
    }
    if !e.operand.is_empty() {
        line.push(' ');
        line.push_str(&e.operand);
    }
    Some((line, 0))
}

/// Pick cheaper addressing modes without changing the number of transfers.
pub(super) fn optimize(lines: &mut [String], live: &Analysis, direct: &BTreeSet<String>) -> usize {
    if direct.is_empty() {
        return 0;
    }
    let candidate = |e: &LineEffects| {
        e.global_access
            && e.operand.ends_with(",y")
            && e.operand
                .split(['+', '-', ','])
                .next()
                .is_some_and(|base| direct.contains(base))
    };
    let plan = rename(
        live,
        StateSet::X | StateSet::Y,
        StateSet::EMPTY,
        candidate,
        |_, e| exchange(e, direct),
    );
    for (i, line) in plan.edits {
        lines[i] = line;
    }
    plan.saved
}

#[derive(Default)]
struct Plan {
    edits: Vec<(usize, String)>,
    saved: usize,
}

/// While a saved index value lives in A, the index itself can handle a
/// direct load/store pair. The pair must be self-contained. LDX and LDY
/// set the same flags as LDA, and none of the stores disturb them.
fn copy_via_index(live: &Analysis, at: usize, index: StateSet) -> Option<[(usize, String); 2]> {
    use Opcode::*;
    let load = &live.effects[at];
    let store = live.effects.get(at + 1)?;
    if load.opcode != Some(Lda)
        || store.opcode != Some(Sta)
        || live.live_out[at + 1].intersects(StateSet::A)
    {
        return None;
    }
    let (read, write) = match index {
        StateSet::X => (Ldx, Stx),
        StateSet::Y => (Ldy, Sty),
        _ => return None,
    };
    Some([
        (at, direct(read, load)?.0),
        (at + 1, direct(write, store)?.0),
    ])
}

/// Join instructions across an edge exactly when the successor needs a
/// tracked register. At a merge, rename all reaching definitions or none.
/// A replacement that borrows another register must reject independent
/// writes to it unless the whole interfering copy can move to the freed index.
fn rename(
    live: &Analysis,
    tracked: StateSet,
    borrowed: StateSet,
    candidate: impl Fn(&LineEffects) -> bool,
    rewrite: impl Fn(usize, &LineEffects) -> Option<(String, usize)>,
) -> Plan {
    let mut plan = Plan::default();
    if !live.effects.iter().any(&candidate) || !live.complete_control_flow() {
        return plan;
    }
    let Some(predecessors) = live.predecessors() else {
        return plan;
    };
    let mut visited = vec![false; live.effects.len()];
    for (start, first) in live.effects.iter().enumerate() {
        if visited[start] || !candidate(first) {
            continue;
        }
        let mut stack = vec![start];
        let checkpoint = plan.edits.len();
        let mut saved = 0;
        let mut valid = true;
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut visited[i], true) {
                continue;
            }
            if live.live_in[i].intersects(tracked) {
                valid &= i != 0 && !predecessors[i].is_empty();
                stack.extend(&predecessors[i]);
            }
            for &next in &live.successors[i] {
                if live.live_in[next].intersects(tracked) {
                    stack.push(next);
                }
            }
            let e = &live.effects[i];
            let exits = live.successors[i].is_empty()
                || (i + 1 == live.effects.len() && e.flow == Flow::Branch);
            if !e.known || (exits && live.live_out[i].intersects(tracked)) {
                valid = false;
            }
            if !(e.reads | e.writes).intersects(tracked) {
                if valid && e.writes.intersects(borrowed) {
                    // Visit the entire region even on failure. A later seed
                    // must never rename just one incoming path to a join.
                    if borrowed != StateSet::A {
                        valid = false;
                    } else if let Some(copy) = copy_via_index(live, i, tracked) {
                        plan.edits.extend(copy);
                    } else {
                        valid = false;
                    }
                }
            } else if valid {
                if let Some((line, bytes)) = rewrite(i, e) {
                    plan.edits.push((i, line));
                    saved += bytes;
                } else {
                    valid = false;
                }
            }
        }
        if valid && saved != 0 {
            plan.saved += saved;
        } else {
            plan.edits.truncate(checkpoint);
        }
    }
    plan
}

fn direct(op: Opcode, e: &LineEffects) -> Option<(String, usize)> {
    e.plain_operand()
        .then(|| (format!("    {} {}", op.mnemonic(), e.operand), 0))
}

/// Keep a copy in A through branches and joins. An alternate definition
/// can write A only if the old accumulator is dead. A removed transfer
/// must not supply live flags unless its unchanged producer already did.
fn keep_in_accumulator(live: &Analysis, index: StateSet) -> Plan {
    use Opcode::*;
    let transfer = |e: &LineEffects| matches!(e.opcode, Some(Tax | Tay | Txa | Tya));
    let binary = live.binary_arithmetic();
    let seed = |e: &LineEffects| transfer(e) && (e.reads | e.writes).intersects(index);
    rename(live, index, StateSet::A, seed, |i, e| {
        let after = live.live_out[i];
        match e.opcode? {
            Tax | Tay | Txa | Tya => {
                if after.intersects(StateSet::N | StateSet::Z) {
                    let prior = live.effects.get(i.checked_sub(1)?)?;
                    // Another transfer in this plan might disappear too.
                    if transfer(prior)
                        || !prior
                            .result_flags(binary)
                            .intersects(e.reads & (index | StateSet::A))
                    {
                        return None;
                    }
                }
                Some((String::new(), 1))
            }
            Ldx | Ldy if !after.intersects(StateSet::A) => direct(Lda, e),
            Stx | Sty => direct(Sta, e),
            Cpx | Cpy => direct(Cmp, e),
            _ => None,
        }
    })
}

/// If X already holds the index at every TAY, keep all consumers on X.
/// The preceding TAX/TXA also supplies the exact flags that TAY would set.
fn reuse_x(live: &Analysis) -> Plan {
    use Opcode::*;
    if !live
        .effects
        .windows(2)
        .any(|pair| matches!(pair[0].opcode, Some(Tax | Txa)) && pair[1].opcode == Some(Tay))
    {
        return Plan::default();
    }
    rename(
        live,
        StateSet::Y,
        StateSet::X,
        |e| e.opcode == Some(Tay),
        |i, e| match e.opcode? {
            Tay if matches!(live.effects.get(i.checked_sub(1)?)?.opcode, Some(Tax | Txa)) => {
                Some((String::new(), 1))
            }
            Tya => Some(("    txa".to_owned(), 0)),
            Cpy => direct(Cpx, e),
            Sty => direct(Stx, e),
            _ => e.indexed_by_x().map(|s| (s, 0)),
        },
    )
}

/// Apply one register assignment at a time. Recompute liveness before
/// borrowing A or X again, since lifetimes can overlap across a join.
pub(super) fn coalesce(lines: &[String], live: &Analysis) -> Option<(Vec<String>, usize)> {
    if lines.len() != live.effects.len() {
        return None;
    }
    let mut plan = reuse_x(live);
    for index in [StateSet::Y, StateSet::X] {
        if plan.saved != 0 {
            break;
        }
        plan = keep_in_accumulator(live, index);
    }
    if plan.saved == 0 {
        return None;
    }
    plan.edits.sort_unstable_by_key(|&(at, _)| at);
    let mut out = Vec::with_capacity(lines.len() - plan.saved);
    let mut start = 0;
    for (at, line) in plan.edits {
        out.extend_from_slice(&lines[start..at]);
        if !line.is_empty() {
            out.push(line);
        }
        start = at + 1;
    }
    out.extend_from_slice(&lines[start..]);
    Some((out, plan.saved))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::targets::mos6502::backend::register_liveness::analyze;
    use std::collections::BTreeMap;

    const READ: &str = "lda __eb_obj_cells+0,y ; cc8b:global-load";
    const WRITE: &str = "sta __eb_obj_cells+0,y ; cc8b:global-store";

    fn run(text: &str, outputs: StateSet) -> (usize, String) {
        let mut lines: Vec<_> = text.lines().map(String::from).collect();
        let live = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), outputs);
        let direct = BTreeSet::from([String::from("__eb_obj_cells")]);
        let bytes = optimize(&mut lines, &live, &direct);
        (bytes, lines.join("\n"))
    }

    fn folded(text: &str, outputs: StateSet) -> Option<(String, usize)> {
        let lines: Vec<_> = text.lines().map(String::from).collect();
        let live = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), outputs);
        let (result, bytes) = coalesce(&lines, &live)?;
        let text = result
            .iter()
            .map(|s| s.trim())
            .collect::<Vec<_>>()
            .join("\n");
        Some((text, bytes))
    }

    #[test]
    fn keep_accumulator_through_alternate_definitions_and_joins() {
        let text = "and #8\ntay\nbeq join\ncpx #5\nbcs join\nldy #1\njoin:\ntya\nora #2\nrts";
        let live = StateSet::A | StateSet::C | StateSet::N | StateSet::Z;
        let (out, saved) = folded(text, live).unwrap();
        assert_eq!(saved, 2);
        assert_eq!(
            out,
            "and #8\nbeq join\ncpx #5\nbcs join\nlda #1\njoin:\nora #2\nrts"
        );
        assert!(folded(&out, live).is_none());
        let simple = "tax\nloop:\ndey\nbne loop\ntxa\nand #3\nrts";
        assert_eq!(
            folded(simple, live).unwrap(),
            ("loop:\ndey\nbne loop\nand #3\nrts".into(), 2)
        );
    }

    #[test]
    fn an_independent_copy_can_borrow_the_vacated_index() {
        let live = StateSet::A | StateSet::C | StateSet::N | StateSet::Z;
        for reg in ['x', 'y'] {
            let text = format!(
                "ta{reg}\ncmp #17\nbcs join\nlda #1\nsta flag\nlda src\nsta dest\njoin:\nt{reg}a\nand #7\nrts"
            );
            let (out, saved) = folded(&text, live).unwrap();
            assert_eq!(saved, 2);
            assert_eq!(out, format!(
                "cmp #17\nbcs join\nld{reg} #1\nst{reg} flag\nld{reg} src\nst{reg} dest\njoin:\nand #7\nrts"
            ));
            assert!(folded(&out, live).is_none());
            for change in [
                text.replace("sta flag", "sta flag\nsta copy"),
                text.replace("sta flag", "sta flag,x"),
                text.replace("lda src", "lda (ptr),y"),
                text.replace("sta dest", "sta dest\ncmp #2"),
                text.replace("bcs join", "bcs join\nbeq store")
                    .replace("sta dest", "store:\nsta dest"),
                text.replace("and #7", "bcc done\nbeq join\ndone:"),
            ] {
                assert!(folded(&change, live).is_none(), "{change}");
            }
        }
    }

    #[test]
    fn pin_observed_index_accumulator_and_flags_on_every_edge() {
        let text = "and #8\ntay\nbeq join\nldy #1\njoin:\ntya\nora #2\nrts";
        let live = StateSet::A | StateSet::Z;
        assert!(folded(text, live | StateSet::Y).is_none());
        for changed in [
            text.replace("and #8", "cmp #8"),
            text.replace("and #8", "sed\nadc #8"),
            text.replace("and #8", "bcc join\nand #8"),
            text.replace("ldy #1", "lda #1"),
            text.replace("ldy #1", "jsr unknown"),
            text.replace("ldy #1", "ldy #1\nsta output"),
            text.replace("ldy #1", "ldy #1\niny"),
            text.replace("ldy #1", "ldy cells,x"),
            text.replace("ora #2", "sta dest"),
            text.replace("join:", "join:\nlda #0"),
        ] {
            assert!(folded(&changed, live).is_none(), "{changed}");
        }
    }

    #[test]
    fn one_index_survives_both_arms_and_the_final_comparison() {
        let text = format!("tax\ntay\n{READ}\nbpl cmp_index\neor #7\ncmp_index:\ncpy #4\nrts");
        let live = StateSet::A | StateSet::X | StateSet::C | StateSet::N | StateSet::Z;
        let (out, saved) = folded(&text, live).unwrap();
        assert_eq!(saved, 1);
        assert_eq!(
            out,
            text.replace("tay\n", "")
                .replace(",y", ",x")
                .replace("cpy", "cpx")
        );
        assert!(folded(&text, live | StateSet::Y).is_none());
        for changed in [
            text.replace("tax\ntay", "tax\nlda #3\ntay"),
            text.replace("eor #7", "inx"),
            text.replace("eor #7", "dey"),
            text.replace(READ, "lda (__eb_src),y"),
            text.replace(READ, "lda __eb_obj_cells+0,y"),
            text.replace("tax\n", "bcs cmp_index\ntax\n"),
        ] {
            assert!(folded(&changed, live).is_none(), "{changed}");
        }
    }

    #[test]
    fn swap_both_overlapping_indices_through_a_loop_and_a_join() {
        let source = format!(
            "ldy #7\nldx #5\nagain:\n{READ}\nbpl step\ninx\n{WRITE}\nstep:\ndey\nbpl again\ntxa\nrts"
        );
        let (bytes, out) = run(&source, StateSet::A);
        assert_eq!(bytes, 2);
        assert_eq!(
            out.lines().map(str::trim).collect::<Vec<_>>(),
            [
                "ldx #7",
                "ldy #5",
                "again:",
                "lda __eb_obj_cells+0,x ; cc8b:global-load",
                "bpl step",
                "iny",
                "sta __eb_obj_cells+0,x ; cc8b:global-store",
                "step:",
                "dex",
                "bpl again",
                "tya",
                "rts"
            ]
        );
        // The same labels and markers are meaningful on a second pass.
        assert_eq!(run(&out, StateSet::A), (0, out));
    }

    #[test]
    fn pin_abi_boundaries_calls_unknown_indexing_and_asymmetric_modes() {
        for text in [
            format!("{READ}\nrts"),
            format!("beq use\nldy #3\nuse:\n{READ}\nrts"),
            format!("ldy #3\n{READ}\njsr external\nrts"),
            format!("ldy #3\n{READ}\nlda (__eb_src),y ; cc8b:global-load\nrts"),
            format!("ldy #3\n{READ}\nsta __eb_obj_cells,y\nrts"),
            format!("ldy #3\nldx #6\n{READ}\ninc __eb_obj_cells,x\nrts"),
            format!("ldy #3\nldx #6\n{READ}\nsta __eb_obj_cells,x ; cc8b:global-store\nrts"),
            format!("ldy #3\n{READ}\nbne missing\nrts"),
        ] {
            assert_eq!(run(&text, StateSet::A), (0, text));
        }
        let result = format!("ldy #3\n{READ}\nrts");
        assert_eq!(run(&result, StateSet::Y), (0, result));
    }

    #[test]
    fn a_new_definition_can_start_a_separate_region_after_a_fixed_use() {
        let before = format!("ldy #4\n{READ}\nsta (__eb_dst),y");
        let source = format!("{before}\nldy #1\n{READ}\nrts");
        let (bytes, out) = run(&source, StateSet::A);
        assert_eq!(bytes, 1);
        assert!(out.starts_with(&before));
        assert!(out.ends_with("ldx #1\n    lda __eb_obj_cells+0,x ; cc8b:global-load\nrts"));
    }
}
