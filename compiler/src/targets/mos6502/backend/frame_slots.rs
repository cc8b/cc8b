//! Pack already-colored temporary storage before resolving any caller operands.
//! Keeping allocation and placement separate preserves exact in-place updates.
use super::{align, layout_frames, Address, CallGraph, Frame, Function, Inst, Program};

/// The allocator never partially overlaps two scalar inputs. A larger
/// aggregate occupies several consecutive cells.
pub(super) const CELL: usize = 4;

pub(super) enum Packing {
    Compact,
    /// Equal offsets across sibling frames help the outliner find identical
    /// sequences. Give up that regular spacing to avoid a zero-page spill.
    PreferSharing {
        budget: Option<usize>,
    },
}

pub(super) fn extent(frames: &[Frame]) -> usize {
    frames
        .iter()
        .map(|f| f.base + f.size)
        .max()
        .unwrap_or(0)
        .max(1)
}

impl Packing {
    pub(super) fn apply(
        self,
        program: &Program,
        graph: &CallGraph,
        frames: &mut [Frame],
    ) -> Result<(), String> {
        if let Self::PreferSharing { budget } = self {
            if budget.is_none_or(|available| extent(frames) <= available) {
                return Ok(());
            }
        }
        for (function, frame) in program.functions.iter().zip(frames.iter_mut()) {
            compact(function, frame);
        }
        layout_frames(graph, frames)
    }
}

#[derive(Default, Clone, Copy)]
struct Slot {
    bytes: usize,
    pinned: bool,
}

fn compact(f: &Function, frame: &mut Frame) {
    let base = align(frame.fixed_size, CELL);
    let cell = |offset: usize| (offset - base) / CELL;
    let mut slots = vec![Slot::default(); frame.size.saturating_sub(base) / CELL];
    // Each value needs its full byte width even if a narrower value is
    // assigned later to the same storage. All interior cells stay full.
    for (value, &offset) in f.values.iter().zip(&frame.values) {
        let Some(offset) = offset else { continue };
        let mut remaining = usize::from(value.size);
        let start = cell(offset);
        for slot in &mut slots[start..start + remaining.div_ceil(CELL)] {
            let bytes = remaining.min(CELL);
            slot.bytes = slot.bytes.max(bytes);
            remaining -= bytes;
        }
    }
    for inst in &f.instructions {
        if let Inst::Address {
            address: Address::Value(v),
            ..
        } = inst
        {
            if let Some(offset) = frame.values[*v] {
                slots[cell(offset)].pinned = true;
            }
        }
    }

    frame.alignment = f
        .locals
        .iter()
        .map(|l| usize::from(l.alignment))
        .fold(1, usize::max);
    frame.size = frame.fixed_size;
    let mut offsets = Vec::with_capacity(slots.len());
    for slot in slots {
        // An address-taken value conflicts with every other value, so
        // aligning it can never split an aggregate in another lifetime.
        if slot.pinned {
            frame.alignment = frame.alignment.max(CELL);
            frame.size = align(frame.size, CELL);
        }
        offsets.push(frame.size);
        frame.size += slot.bytes;
    }
    for offset in frame.values.iter_mut().flatten() {
        *offset = offsets[cell(*offset)];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::c99::{self, ir::ValueType};
    use crate::targets::mos6502::backend::{abi, call_graph, initial_frames};

    #[test]
    fn aggregate_tail_uses_the_widest_occupant_and_pinned_values_stay_aligned() {
        // A five-byte snapshot shares its final cell with a word, then
        // a byte. The next byte is independent and the last one escapes.
        let f = Function {
            name: "snapshots".into(),
            params: vec![],
            return_type: None,
            locals: vec![],
            values: [5, 2, 1, 1, 1, 2]
                .map(|size| ValueType {
                    size,
                    signed: false,
                })
                .to_vec(),
            instructions: vec![Inst::Address {
                dst: 5,
                address: Address::Value(4),
            }],
        };
        let mut frame = Frame {
            fixed_size: 2,
            size: 20,
            values: vec![Some(4), Some(8), Some(8), Some(12), Some(16), None],
            ..Frame::default()
        };
        compact(&f, &mut frame);
        assert_eq!(
            frame.values,
            [Some(2), Some(6), Some(6), Some(8), Some(12), None]
        );
        assert_eq!((frame.size, frame.alignment), (13, 4));
    }

    #[test]
    fn outlining_keeps_uniform_cells_until_the_overlay_would_spill() {
        let source = include_str!("../../../../tests/fixtures/argument_tail.c");
        let p = c99::compile(source, &[], &["entry".into(), "poll".into()], true).unwrap();
        let graph = call_graph(&p).unwrap();
        let size = |packing| {
            let mut frames = initial_frames(&p, &graph).unwrap();
            abi::place_arguments(&p, &mut frames, &graph, packing).unwrap();
            for (id, frame) in frames.iter().enumerate() {
                assert_eq!(frame.base % frame.alignment, 0);
                for &child in &graph.edges[id] {
                    assert!(frames[child].base >= frame.base + frame.size);
                }
            }
            extent(&frames)
        };
        let regular = size(Packing::PreferSharing { budget: None });
        let shared = |n| size(Packing::PreferSharing { budget: Some(n) });
        let compact = size(Packing::Compact);
        assert!(compact <= 16 && compact < regular);
        assert_eq!(shared(regular), regular);
        assert_eq!(shared(regular - 1), compact);
        assert_eq!(shared(16), compact);
    }
}
