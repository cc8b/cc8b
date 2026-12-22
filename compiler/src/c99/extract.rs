//! Select a byte from an already evaluated scalar. The original evaluation
//! (including any volatile reads) remains in place.
use super::ir::{Binary, Function, Inst, ValueId};

pub(crate) struct ShiftedByte {
    pub src: ValueId,
    pub dst: ValueId,
    pub byte: usize,
    pub bits: u8,
}

/// A non-boolean truncation needs exactly eight consecutive source bits.
/// Only accept a window wholly inside the operand, so signed and unsigned
/// shifts agree. Each backend counts both reads and exposed addresses when
/// deciding whether the full shift result can be omitted.
pub(crate) fn shifted_byte(
    f: &Function,
    at: usize,
    private_once: impl FnOnce(ValueId) -> bool,
    constant: impl FnOnce(ValueId) -> Option<u32>,
) -> Option<ShiftedByte> {
    let [Inst::Binary {
        dst: result,
        op: Binary::Shr,
        lhs,
        rhs,
    }, Inst::Cast {
        dst,
        src,
        boolean: false,
    }, ..] = f.instructions.get(at..)?
    else {
        return None;
    };
    if result != src || f.values[*dst].size != 1 || !private_once(*result) {
        return None;
    }
    let count = constant(*rhs)?;
    let width = u32::from(f.values[*lhs].size) * 8;
    (width > 8 && count <= width - 8).then_some(ShiftedByte {
        src: *lhs,
        dst: *dst,
        byte: (count / 8) as usize,
        bits: (count % 8) as u8,
    })
}
