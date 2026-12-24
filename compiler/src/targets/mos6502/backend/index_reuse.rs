//! Keep a frequently reloaded absolute index in X while Y walks a
//! pointer. Unlike full promotion, retain the canonical frame store:
//! even a read through an unknown pointer must see its original value.
use super::register_alloc::{memory_writes, Facts, Location};
use super::register_liveness::Analysis;
use crate::machine::{Flow, MemoryEffect, Opcode, StateSet};
use std::collections::BTreeSet;

pub(super) fn optimize(
    lines: &[String],
    live: &Analysis,
    facts: &Facts,
    private: &BTreeSet<usize>,
) -> Option<Vec<String>> {
    if !live.complete_control_flow() || private.is_empty() {
        return None;
    }
    let incoming = live.incoming_counts();
    let mut edits = Vec::new();
    let mut next = 0;
    for (start, first) in live.effects.iter().enumerate() {
        if start < next
            || first.opcode != Some(Opcode::Ldy)
            || live.live_in[start].intersects(StateSet::X)
            || first.operand.starts_with('#')
        {
            continue;
        }
        let Some(Location::Frame(slot)) = facts.access(first) else {
            continue;
        };
        if !private.contains(&slot) {
            continue;
        }
        let mut span = Vec::new();
        let mut loads = 0;
        let mut intervening_y_write = false;
        let mut useful = false;
        // Bound unsuccessful searches even for exceptionally long blocks.
        for at in start..live.effects.len().min(start + 128) {
            let op = &live.effects[at];
            if !op.known
                || op.opcode.is_none()
                || op.flow != Flow::Next
                || at > start && (incoming[at] != 1 || live.successors[at - 1] != [at])
                || op.writes.intersects(StateSet::X)
                || op.reads.intersects(StateSet::X)
            {
                break;
            }
            // Symbolic operands have Unknown memory effects until linked.
            // The instruction is known, so its opcode still distinguishes
            // a writer from a read that observes the canonical value.
            if !matches!(op.memory, MemoryEffect::None | MemoryEffect::Stack { .. })
                && memory_writes(op.opcode)
                && facts.access(op).is_none_or(|p| p == Location::Frame(slot))
            {
                break;
            }
            if op.opcode != Some(Opcode::Ldy) || facts.access(op) != Some(Location::Frame(slot)) {
                intervening_y_write |= op.writes.intersects(StateSet::Y);
                continue;
            }
            // The first LDX sets exactly the same N/Z as LDY. Subsequent
            // removed reloads cannot contribute flags on any successor.
            if at != start && live.live_out[at].intersects(StateSet::N | StateSet::Z) {
                continue;
            }
            let Some(uses) = live.index_uses_in_x(at, |i| i < start + 128 && incoming[i] == 1)
            else {
                if at == start {
                    break;
                }
                continue;
            };
            if !uses.iter().any(|(_, replacement)| replacement.is_some()) {
                if at == start {
                    break;
                }
                continue;
            }
            let load = (at == start).then(|| format!("    ldx {}", op.operand));
            span.push((at, load));
            span.extend(uses.into_iter().filter(|(_, change)| change.is_some()));
            loads += 1;
            useful |= intervening_y_write;
        }
        // Register flow can already remove a plain reload of Y, leaving
        // X free for a scalar or another index.
        if loads >= 2 && useful {
            next = span.last()?.0 + 1;
            edits.extend(span);
        }
    }
    if edits.is_empty() {
        return None;
    }
    let mut result = lines.to_vec();
    for (at, change) in edits {
        result[at] = change.unwrap_or_default();
    }
    result.retain(|line| !line.is_empty());
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::targets::mos6502::backend::{register_liveness::analyze, Frame};
    use std::collections::BTreeMap;

    fn trial(body: &str, exit: StateSet) -> Option<String> {
        let program = crate::c99::compile(
            "#include <stdint.h>\nuint8_t data[16];void entry(void){data[1]=3u;}",
            &[],
            &["entry".into()],
            true,
        )
        .unwrap();
        let facts = Facts::new(
            &program,
            &program.functions[0],
            &Frame {
                size: 16,
                ..Frame::default()
            },
        );
        let lines: Vec<_> = body.lines().map(str::to_owned).collect();
        let live = analyze(&lines, &BTreeMap::new(), &BTreeMap::new(), exit);
        optimize(&lines, &live, &facts, &BTreeSet::from([8])).map(|v| v.join("\n"))
    }

    #[test]
    fn retain_memory_around_an_unresolved_read_while_retargeting_both_stores() {
        let body = "sta __eb_frames+8\nldy __eb_frames+8\nsta __eb_obj_data,y ; cc8b:global-store\nldy #2\nlda (__eb_src),y\nldy __eb_frames+8\nsta __eb_obj_data+1,y ; cc8b:global-store\nrts";
        let out = trial(body, StateSet::EMPTY).unwrap();
        assert!(out.contains("sta __eb_frames+8"));
        assert!(out.contains("ldx __eb_frames+8"));
        assert_eq!(out.matches(",x ; cc8b:global-store").count(), 2);
        assert!(!out.contains("ldy __eb_frames+8"));
        assert!(trial(body, StateSet::X).is_none());
        assert!(trial(body, StateSet::Y).is_none());
        assert!(trial(body, StateSet::Z).is_none());
        assert!(trial(&body.replace(" ; cc8b:global-store", ""), StateSet::EMPTY).is_none());
        assert!(trial(
            &body.replace("ldy #2\nlda (__eb_src),y", "lda #2"),
            StateSet::EMPTY
        )
        .is_none());
        for op in [
            "sta (__eb_src),y",
            "sta __eb_frames+8",
            "inc __eb_frames+8",
            "jsr other",
            "inx",
            "ldx #2",
            "txa",
            "bne done\ndone:",
        ] {
            assert!(
                trial(&body.replace("lda (__eb_src),y", op), StateSet::EMPTY).is_none(),
                "{op}"
            );
        }
    }
}
