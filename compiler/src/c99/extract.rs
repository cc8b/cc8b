//! Select a byte from an already evaluated scalar. The original evaluation
//! (including any volatile reads) remains in place.
use super::ir::{Binary, Function, Inst, ValueId, ValueType};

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

pub(crate) struct RoundedByte {
    pub src: ValueId,
    pub dst: ValueId,
    pub bits: u8,
    pub end: usize,
}

/// Recognize (byte + 2^(k-1)) >> k with a wide intermediate. The largest
/// possible sum is 383, so even a signed word stays nonnegative and the
/// rounded quotient always fits a byte. Do not accept a wrapping byte add.
pub(crate) fn rounded_byte(
    f: &Function,
    at: usize,
    private_once: impl Fn(ValueId) -> bool,
    constant: impl Fn(ValueId) -> Option<u32>,
) -> Option<RoundedByte> {
    let [Inst::Cast {
        dst: wide,
        src,
        boolean: false,
    }, Inst::Binary {
        dst: sum,
        op: Binary::Add,
        lhs,
        rhs,
    }, ..] = f.instructions.get(at..)?
    else {
        return None;
    };
    let ty = f.values[*wide];
    let bias = if lhs == wide {
        *rhs
    } else if rhs == wide {
        *lhs
    } else {
        return None;
    };
    if f.values[*src] != ValueType::BYTE
        || !matches!(ty.size, 2 | 4)
        || f.values[*sum] != ty
        || f.values[bias].size != ty.size
        || !private_once(*wide)
        || !private_once(*sum)
    {
        return None;
    }
    let mut shift = at + 2;
    // Only a rematerialized constant can be skipped without emitting code.
    if let Some(&Inst::Const { dst, .. }) = f.instructions.get(shift) {
        constant(dst)?;
        shift += 1;
    }
    let window = shifted_byte(f, shift, private_once, &constant)?;
    let bits = window.byte * 8 + usize::from(window.bits);
    if window.src != *sum || !(1..=8).contains(&bits) || constant(bias)? != 1 << (bits - 1) {
        return None;
    }
    Some(RoundedByte {
        src: *src,
        dst: window.dst,
        bits: bits as u8,
        end: shift + 2,
    })
}
