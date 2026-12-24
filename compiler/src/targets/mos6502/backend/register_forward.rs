//! Forward proofs on the selected instruction graph. The same meet rules
//! apply to private bytes, ordinary global loads and caller-visible flags.
use super::register_liveness::Analysis;
use crate::machine::{Flow, Opcode, StateSet};
use std::collections::VecDeque;

pub(super) const MAX_WORK_ITEMS: usize = 2_000_000;

/// Forward must analysis. Unvisited predecessors are unreachable until their
/// output exists; later loop/backedge discoveries trigger an intersection.
/// The external function entry always contributes the supplied empty facts.
pub(super) fn solve<T: Clone + PartialEq>(
    analysis: &Analysis,
    entry: T,
    meet: impl Fn(&T, &T) -> T,
    transfer: impl Fn(usize, &T) -> T,
) -> Option<Vec<Option<T>>> {
    solve_edges(
        analysis,
        entry,
        |_, _, prior, value| prior.map_or_else(|| value.clone(), |p| meet(p, value)),
        transfer,
    )
}

/// Merge each predecessor's output on the specific edge into this node.
/// A branch may establish a different fact on each successor.
fn solve_edges<T: Clone + PartialEq>(
    analysis: &Analysis,
    entry: T,
    merge: impl Fn(usize, usize, Option<&T>, &T) -> T,
    transfer: impl Fn(usize, &T) -> T,
) -> Option<Vec<Option<T>>> {
    let n = analysis.effects.len();
    if analysis.successors.len() != n || !analysis.complete_control_flow() {
        return None;
    }
    let predecessors = analysis.predecessors()?;
    let mut incoming: Vec<Option<T>> = vec![None; n];
    let mut outgoing: Vec<Option<T>> = vec![None; n];
    if n == 0 {
        return Some(incoming);
    }
    let mut pending = VecDeque::from([0]);
    let mut scheduled = vec![false; n];
    scheduled[0] = true;
    let budget = n.saturating_mul(128).min(MAX_WORK_ITEMS);
    let mut work = 0;
    while let Some(at) = pending.pop_front() {
        work += 1;
        if work > budget {
            return None;
        }
        scheduled[at] = false;
        let mut state = (at == 0).then(|| entry.clone());
        for &previous in &predecessors[at] {
            if let Some(value) = &outgoing[previous] {
                state = Some(merge(previous, at, state.as_ref(), value));
            }
        }
        let Some(state) = state else { continue };
        let next = transfer(at, &state);
        incoming[at] = Some(state);
        if outgoing[at].as_ref() != Some(&next) {
            outgoing[at] = Some(next);
            for &successor in &analysis.successors[at] {
                if !scheduled[successor] {
                    pending.push_back(successor);
                    scheduled[successor] = true;
                }
            }
        }
    }
    Some(incoming)
}

/// An unsigned branch fixes C until the next writer. Never use an
/// instruction that dead-result elimination might itself remove as a
/// source of proof. The branches survive this pass and already read C.
pub(super) fn redundant_carry(analysis: &Analysis) -> Option<Vec<bool>> {
    use Opcode::*;
    let needs = |op| matches!(op, Some(Clc | Sec));
    if !analysis.effects.iter().any(|e| needs(e.opcode))
        || !analysis
            .effects
            .iter()
            .any(|e| matches!(e.opcode, Some(Bcc | Bcs)))
    {
        return None;
    }
    let incoming = solve_edges(
        analysis,
        None::<bool>,
        |from, to, prior, output| {
            // If the target is the next line, both outcomes reach it.
            // The graph deduplicates edges in that case.
            let edge = match analysis.effects[from].opcode {
                Some(op @ (Bcc | Bcs)) if analysis.successors[from].len() == 2 => {
                    Some((op == Bcs) == (to != from + 1))
                }
                _ => *output,
            };
            if prior.is_some_and(|other| *other != edge) {
                None
            } else {
                edge
            }
        },
        |at, input| {
            let effect = &analysis.effects[at];
            if effect.flow == Flow::Call || effect.writes.intersects(StateSet::C) {
                None
            } else {
                *input
            }
        },
    )?;
    Some(
        analysis
            .effects
            .iter()
            .zip(incoming)
            .map(|(effect, value)| {
                needs(effect.opcode) && value.flatten() == Some(effect.opcode == Some(Sec))
            })
            .collect(),
    )
}

/// Intersect the sets of registers described by N/Z after applying
/// proposed edits. An instruction moved across a load may change N/Z.
fn accumulator_flags(
    analysis: &Analysis,
    omit: impl Fn(usize) -> bool,
    reordered: impl Fn(usize) -> bool,
) -> Option<Vec<Option<StateSet>>> {
    let binary = analysis.binary_arithmetic();
    solve(
        analysis,
        StateSet::EMPTY,
        |a, b| *a & *b,
        |at, incoming| {
            if reordered(at) {
                StateSet::EMPTY
            } else if omit(at) {
                *incoming
            } else {
                analysis.effects[at].flags_after(*incoming, binary)
            }
        },
    )
}

/// Intersect the proof at every normal return. An unresolved instruction,
/// a trap or a return without a known input cannot establish a contract.
fn on_return(analysis: &Analysis, incoming: Option<Vec<Option<StateSet>>>) -> StateSet {
    let Some(incoming) = incoming else {
        return StateSet::EMPTY;
    };
    let mut common = None;
    for (effect, value) in analysis.effects.iter().zip(incoming) {
        if effect.flow == Flow::Return {
            let (Some(Opcode::Rts), Some(value)) = (effect.opcode, value) else {
                return StateSet::EMPTY;
            };
            common = Some(common.map_or(value, |prior| prior & value));
        }
    }
    common.unwrap_or_default()
}

/// A caller can test A without refreshing the flags only when every RTS
/// has this property. An unreachable or unresolved exit supplies no proof.
pub(super) fn returns_accumulator_flags(analysis: &Analysis) -> bool {
    on_return(analysis, accumulator_flags(analysis, |_| false, |_| false)).intersects(StateSet::A)
}

/// Index registers holding the original accumulator input on every return.
pub(super) fn argument_copies(analysis: &Analysis) -> StateSet {
    let incoming = solve(
        analysis,
        StateSet::A,
        |a, b| *a & *b,
        |at, &before| analysis.effects[at].copies(before),
    );
    on_return(analysis, incoming) & (StateSet::X | StateSet::Y)
}

/// Validate simultaneous reload deletions for both private and global bytes.
/// Only redundant LDA may be proposed when its N or Z output is live.
pub(super) fn validate_reloads(
    analysis: &Analysis,
    remove: &mut [bool],
    reordered: impl Fn(usize) -> bool,
) -> bool {
    if remove.len() != analysis.effects.len() || remove.len() != analysis.live_out.len() {
        return false;
    }
    if !remove
        .iter()
        .zip(&analysis.live_out)
        .any(|(&omit, live)| omit && live.intersects(StateSet::N | StateSet::Z))
    {
        return true;
    }
    // Deleting one load also deletes its N/Z definition. Compute flags with
    // *all* value-redundant loads omitted, then restore every live definition
    // which is still needed. Restoring a redundant LDA can only strengthen
    // N/Z-equals-A facts; it cannot invalidate another accepted removal.
    let Some(flags) = accumulator_flags(analysis, |at| remove[at], reordered) else {
        return false;
    };
    for at in 0..remove.len() {
        if remove[at]
            && analysis.live_out[at].intersects(StateSet::N | StateSet::Z)
            && !flags[at].is_some_and(|set| set.intersects(StateSet::A))
        {
            remove[at] = false;
        }
    }
    true
}
