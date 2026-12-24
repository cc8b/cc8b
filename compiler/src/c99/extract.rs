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

/// The low byte of a wide sum and carry contain all nine bits needed
/// for a right shift of two nonnegative byte operands.
pub(crate) enum Addition {
    Rounded(ValueId),
    Bytes(ValueId, ValueId),
}

pub(crate) struct ShiftedSum {
    pub input: Addition,
    pub dst: ValueId,
    pub bits: u8,
    pub end: usize,
}

/// Take only an adjacent add, shift and truncation with private intermediates.
/// A zero-extended byte plus 2^(k-1) can also drop the widening conversion.
/// A wrapping byte add or an operand with a live high byte needs normal code.
pub(crate) fn shifted_sum(
    f: &Function,
    at: usize,
    maxima: &[[Option<u32>; 2]],
    private_once: impl Fn(ValueId) -> bool,
    constant: impl Fn(ValueId) -> Option<u32>,
) -> Option<ShiftedSum> {
    let (add, cast) = match f.instructions[at] {
        Inst::Cast {
            dst,
            src,
            boolean: false,
        } if f.values[src] == ValueType::BYTE => (at + 1, Some((dst, src))),
        Inst::Binary {
            op: Binary::Add, ..
        } => (at, None),
        _ => return None,
    };
    let &Inst::Binary {
        dst: sum,
        op: Binary::Add,
        lhs,
        rhs,
    } = f.instructions.get(add)?
    else {
        return None;
    };
    let ty = f.values[sum];
    if !matches!(ty.size, 2 | 4)
        || f.values[lhs].size != ty.size
        || f.values[rhs].size != ty.size
        || !private_once(sum)
    {
        return None;
    }
    let mut shift = add + 1;
    if let Some(&Inst::Const { dst, .. }) = f.instructions.get(shift) {
        constant(dst)?;
        shift += 1;
    }
    let window = shifted_byte(f, shift, &private_once, &constant)?;
    let bits = window.byte * 8 + usize::from(window.bits);
    if window.src != sum || !(1..=8).contains(&bits) {
        return None;
    }
    let input = if let Some((wide, src)) = cast {
        let bias = if lhs == wide {
            rhs
        } else if rhs == wide {
            lhs
        } else {
            return None;
        };
        if !private_once(wide) || constant(bias)? != 1 << (bits - 1) {
            return None;
        }
        Addition::Rounded(src)
    } else {
        if !matches!(maxima.get(add), Some([Some(0..=255), Some(0..=255)])) {
            return None;
        }
        Addition::Bytes(lhs, rhs)
    };
    Some(ShiftedSum {
        input,
        dst: window.dst,
        bits: bits as u8,
        end: shift + 2,
    })
}
