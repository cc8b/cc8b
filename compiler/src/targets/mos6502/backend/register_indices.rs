//! Choose the index register after placement and promotion. Most accumulator
//! operations can use the two-byte zero-page,X form, but require three bytes
//! with Y. Swap both indices over a complete live region, so the choice costs
//! no transfers and does not change which flags or memory bytes are observed.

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

/// Join instructions across an edge exactly when the successor needs an
/// incoming index. This binds both sides of a loop or a join, including any
/// overlapping lifetime of the other register. Reject a whole region if it
/// touches a fixed ABI register or even one instruction would get larger.
pub(super) fn optimize(lines: &mut [String], live: &Analysis, direct: &BTreeSet<String>) -> usize {
    let indices = StateSet::X | StateSet::Y;
    let candidate = |e: &LineEffects| {
        e.global_access
            && e.operand.ends_with(",y")
            && e.operand
                .split(['+', '-', ','])
                .next()
                .is_some_and(|base| direct.contains(base))
    };
    if direct.is_empty() || !live.effects.iter().any(candidate) || !live.complete_control_flow() {
        return 0;
    }
    let Some(predecessors) = live.predecessors() else {
        return 0;
    };
    let mut visited = vec![false; lines.len()];
    let mut total = 0;
    for (start, first) in live.effects.iter().enumerate() {
        if visited[start] || !candidate(first) {
            continue;
        }
        let mut stack = vec![start];
        let mut replacements = Vec::new();
        let mut saved = 0;
        let mut valid = true;
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut visited[i], true) {
                continue;
            }
            if live.live_in[i].intersects(indices) {
                valid &= i != 0;
                stack.extend(&predecessors[i]);
            }
            for &next in &live.successors[i] {
                if live.live_in[next].intersects(indices) {
                    stack.push(next);
                }
            }
            let e = &live.effects[i];
            let exits =
                live.successors[i].is_empty() || (i + 1 == lines.len() && e.flow == Flow::Branch);
            if !e.known || (exits && live.live_out[i].intersects(indices)) {
                valid = false;
            }
            if valid && (e.reads | e.writes).intersects(indices) {
                if let Some((line, bytes)) = exchange(e, direct) {
                    replacements.push((i, line));
                    saved += bytes;
                } else {
                    valid = false;
                }
            }
        }
        if valid && saved != 0 {
            for (i, line) in replacements {
                lines[i] = line;
            }
            total += saved;
        }
    }
    total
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
