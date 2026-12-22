//! Select an absolute cursor on the existing MOS frame. Keep the proven
//! single-use address snapshots and their live ranges. Only the relocation
//! moves, from each access to the function entry.
use super::*;
use crate::c99::cursor::{self, Plan};

pub(super) fn candidate(
    program: &Program,
    f: &Function,
    frame: &Frame,
    writes: &[bool],
) -> Option<(Frame, Plan)> {
    let plan = cursor::plan(program, f, frame, |at| {
        matches!(f.instructions[at], Inst::Store { .. }) && writes[at]
    })?;
    let mut trial = frame.clone();
    for &(dst, _) in plan.addresses.values() {
        let Some(Known::Relocated(name, bias, index)) = &frame.known[dst] else {
            return None;
        };
        if *name != plan.base {
            return None;
        }
        // The deferred-address proof already folded any constants between
        // the word snapshot and this access. Preserve that displacement.
        trial.known[dst] = Some(Known::Offset(*index, *bias as u16));
    }
    for &(dst, src) in plan.low_bytes.values() {
        if frame.known[dst].is_some() || !matches!(frame.known[src], None | Some(Known::Storage(_)))
        {
            return None;
        }
    }
    Some((trial, plan))
}

impl Emitter<'_> {
    pub(super) fn rebase(&mut self, plan: &Plan) {
        let slot = local_symbol(self.function, plan.slot);
        self.line("clc", "");
        for (byte, select) in ["<", ">"].iter().enumerate() {
            self.line("lda", format!("{slot}+{byte}"));
            self.line("adc", format!("#{select}{}", plan.base));
            self.line("sta", format!("{slot}+{byte}"));
        }
    }

    /// The linker can place a buffer at any byte. Recover the original
    /// low byte modulo 256 without touching the high byte or the cursor.
    pub(super) fn offset_byte(&mut self, plan: &Plan, dst: ValueId, src: ValueId) {
        self.line("lda", self.byte(src, 0));
        self.line("sec", "");
        self.line("sbc", format!("#<{}", plan.base));
        self.line("sta", self.slot(dst, 0));
    }
}
