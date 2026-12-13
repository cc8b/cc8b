//! Select direct 6502 index-register operations after register allocation.
//! Each replacement covers adjacent instructions, consumes only the original
//! inputs and preserves the order and number of memory accesses.
use super::super::register_liveness::{Analysis, LineEffects};
use crate::machine::{Opcode, StateSet};

fn direct(effect: &LineEffects) -> bool {
    // LDX/Y and STX/Y cannot use the same indexed or indirect modes as A.
    !effect.operand.contains(',') && !effect.operand.starts_with('(')
}

fn round_trip(first: &LineEffects, last: &LineEffects) -> bool {
    use Opcode::*;
    matches!(
        (first.opcode, last.opcode),
        (Some(Tax), Some(Txa))
            | (Some(Txa), Some(Tax))
            | (Some(Tay), Some(Tya))
            | (Some(Tya), Some(Tay))
    )
}

fn operation(op: Opcode, arg: &LineEffects) -> String {
    format!("    {} {}", op.mnemonic(), arg.operand)
}

pub(super) struct Output {
    pub lines: Vec<String>,
    pub bytes: usize,
    pub cycles: usize,
}

pub(super) fn optimize(lines: &[String], analysis: &Analysis) -> Option<Output> {
    use Opcode::*;
    let effects = &analysis.effects;
    if lines.len() != effects.len() || analysis.live_out.len() != lines.len() {
        return None;
    }
    let mut out = Vec::new();
    let mut bytes = 0;
    let mut cycles = 0;
    let mut start = 0;
    let mut i = 0;
    while i + 1 < lines.len() {
        let a = &effects[i];
        let b = &effects[i + 1];
        let live = analysis.live_out[i + 1];
        if !a.known || !b.known {
            i += 1;
            continue;
        }
        let mut length = 2;
        let mut saved = 1;
        let mut extra = None;
        let replacement = match (a.opcode, b.opcode) {
            // Round trips preserve the first transfer's N/Z exactly. The
            // first transfer may still supply a live index or branch flags.
            (Some(Tax | Tay | Txa | Tya), _) if round_trip(a, b) => lines[i].clone(),
            (Some(Tax | Tay | Txa | Tya), Some(Clc | Sec | Sta | Stx | Sty))
                if effects
                    .get(i + 2)
                    .is_some_and(|c| c.known && round_trip(a, c)) =>
            {
                // None of the intervening instructions touches A/X/Y or N/Z.
                length = 3;
                extra = Some(lines[i + 1].clone());
                lines[i].clone()
            }
            (Some(Ldx), Some(Txa)) if direct(a) && !live.intersects(StateSet::X) => {
                operation(Lda, a)
            }
            (Some(Ldy), Some(Tya)) if direct(a) && !live.intersects(StateSet::Y) => {
                operation(Lda, a)
            }
            (Some(Lda), Some(Tax | Tay)) if direct(a) && !live.intersects(StateSet::A) => {
                operation(if b.opcode == Some(Tax) { Ldx } else { Ldy }, a)
            }
            (Some(Txa | Tya), Some(Sta | Cmp))
                if direct(b)
                    && !live.intersects(StateSet::A)
                    && (b.opcode == Some(Cmp) || !live.intersects(StateSet::N | StateSet::Z)) =>
            {
                // CPX/CPY define exactly CMP's C/N/Z. STX/STY leave N/Z
                // untouched, so the transfer's flag result must be dead.
                let op = match (a.opcode, b.opcode) {
                    (Some(Txa), Some(Sta)) => Stx,
                    (Some(Tya), Some(Sta)) => Sty,
                    (Some(Txa), _) => Cpx,
                    _ => Cpy,
                };
                operation(op, b)
            }
            // Keep a store between the load and transfer, using the same
            // index register for both. No store can change status flags.
            (Some(Lda), Some(Sta))
                if direct(a)
                    && direct(b)
                    && effects
                        .get(i + 2)
                        .is_some_and(|c| c.known && matches!(c.opcode, Some(Tax | Tay)))
                    && !analysis.live_out[i + 2].intersects(StateSet::A) =>
            {
                let (load, store) = if effects[i + 2].opcode == Some(Tax) {
                    (Ldx, Stx)
                } else {
                    (Ldy, Sty)
                };
                length = 3;
                extra = Some(operation(store, b));
                operation(load, a)
            }
            (Some(Lda), Some(Cmp)) | (Some(Ldx), Some(Cpx)) | (Some(Ldy), Some(Cpy))
                if matches!(b.operand.as_str(), "#0" | "#$00" | "#$0")
                    && !live.intersects(StateSet::C) =>
            {
                saved = 2;
                lines[i].clone()
            }
            _ => {
                i += 1;
                continue;
            }
        };
        out.extend_from_slice(&lines[start..i]);
        out.push(replacement);
        out.extend(extra);
        bytes += saved;
        cycles += 2;
        i += length;
        start = i;
    }
    if bytes == 0 {
        return None;
    }
    out.extend_from_slice(&lines[start..]);
    Some(Output {
        lines: out,
        bytes,
        cycles,
    })
}

#[cfg(test)]
mod tests {
    use super::super::super::register_liveness::analyze;
    use super::*;
    use std::collections::BTreeMap;

    fn run(input: &str, live: StateSet) -> Option<Output> {
        let lines: Vec<String> = input.lines().map(str::to_owned).collect();
        let analysis = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), live);
        optimize(&lines, &analysis)
    }

    #[test]
    fn index_loads_stores_and_compares_preserve_order_and_live_flags() {
        for (before, after, dead) in [
            ("lda src\ntax", "ldx src", StateSet::A),
            ("lda #$80\ntay", "ldy #$80", StateSet::A),
            ("ldx src\ntxa", "lda src", StateSet::X),
            ("ldy #0\ntya", "lda #0", StateSet::Y),
            ("lda port\nsta port\ntax", "ldx port\nstx port", StateSet::A),
            ("lda src\nsta dst\ntay", "ldy src\nsty dst", StateSet::A),
            ("txa\ncmp #$ff", "cpx #$ff", StateSet::A),
            ("tya\ncmp port", "cpy port", StateSet::A),
            (
                "txa\nsta port",
                "stx port",
                StateSet::A | StateSet::N | StateSet::Z,
            ),
            (
                "tya\nsta port",
                "sty port",
                StateSet::A | StateSet::N | StateSet::Z,
            ),
        ] {
            let result = run(before, StateSet::ALL.without(dead)).unwrap();
            let text = result
                .lines
                .iter()
                .map(|s| s.trim())
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(text, after);
            assert_eq!((result.bytes, result.cycles), (1, 2));
            assert!(run(before, StateSet::ALL).is_none(), "{before}");
        }
    }

    #[test]
    fn round_trips_keep_the_first_transfer_and_preserve_status() {
        for (forward, back) in [
            ("tax", "txa"),
            ("tay", "tya"),
            ("txa", "tax"),
            ("tya", "tay"),
        ] {
            for middle in [
                "",
                "clc\n",
                "sec\n",
                "sta port\n",
                "stx slot\n",
                "sty slot\n",
            ] {
                let input = format!("{forward}\n{middle}{back}");
                let result = run(&input, StateSet::ALL).unwrap();
                assert_eq!(
                    result.lines.join("\n"),
                    input.strip_suffix(back).unwrap().trim_end()
                );
            }
        }
    }

    #[test]
    fn compare_zero_only_when_load_already_provides_nz_and_carry_is_dead() {
        for input in ["lda port\ncmp #$00", "ldx src\ncpx #0", "ldy src\ncpy #$0"] {
            let result = run(input, StateSet::ALL.without(StateSet::C)).unwrap();
            assert_eq!((result.bytes, result.cycles), (2, 2));
            assert_eq!(result.lines.len(), 1);
            assert!(run(input, StateSet::C).is_none());
        }
        for input in [
            "lda src\ncmp #1",
            "ldx src\ncpy #0",
            "lda src\ncmp #0\nbeq done\nrol a\ndone:\nrts",
            "tya\nsta port\nbmi done\ndone:\nrts",
            "txa\nsta port\nbeq done\ndone:\nrts",
            "lda src\ntax\nbne done\nsta port\ndone:\nrts",
            "lda src\ntax\njsr unknown",
        ] {
            assert!(run(input, StateSet::EMPTY).is_none(), "{input}");
        }
    }

    #[test]
    fn no_indexed_indirect_or_cross_block_rewrites() {
        for input in [
            "lda src,x\ntax",
            "lda (ptr),y\ntay",
            "ldx src,y\ntxa",
            "txa\nsta dst,x",
            "tya\nsta (ptr),y",
            "tya\ncmp src,x",
            "lda src\nsta dst,y\ntax",
            "tax\nentry:\ntxa",
            "tax\ninx\ntxa",
            "tax\ncmp #1\ntxa",
            "tax\nlda other\ntxa",
            "tax\ntya",
        ] {
            assert!(run(input, StateSet::EMPTY).is_none(), "{input}");
        }
    }
}
