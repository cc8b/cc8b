//! One unsigned lexicographic comparison suffices for each ordered relation.
//! These decisions concern snapshots in the IR. The original C operands,
//! including volatile loads, have already been evaluated.
use super::ir::{Binary, ValueId, ValueType};

pub(crate) struct Order {
    pub lhs: ValueId,
    pub rhs: ValueId,
    pub constant: Option<u32>,
    pub low: usize,
    /// True when the requested condition is lhs < rhs. Otherwise it is >=.
    pub less: bool,
}

pub(crate) fn order(
    op: Binary,
    lhs: ValueId,
    rhs: ValueId,
    ty: ValueType,
    constant: impl Fn(ValueId) -> Option<u32>,
) -> Order {
    // Canonicalize k < x to x > k before selecting the adjacent threshold.
    // This swaps value IDs, never the original operand evaluations.
    let (op, lhs, rhs) = if constant(lhs).is_some() && constant(rhs).is_none() {
        let swapped = match op {
            Binary::Lt => Binary::Gt,
            Binary::Le => Binary::Ge,
            Binary::Gt => Binary::Lt,
            Binary::Ge => Binary::Le,
            _ => unreachable!("expected an ordered comparison"),
        };
        (swapped, rhs, lhs)
    } else {
        (op, lhs, rhs)
    };
    let reverse = matches!(op, Binary::Gt | Binary::Le);
    let less = matches!(op, Binary::Lt | Binary::Gt);
    let bytes = usize::from(ty.size);
    let mask = u32::MAX >> (32 - 8 * bytes);
    let max = if ty.signed { mask >> 1 } else { mask };
    // x <= k is x < k+1, except at the largest value. Unsigned wrapping
    // also handles the signed transition from -1 to zero.
    let threshold = constant(rhs).map(|n| n & mask).and_then(|n| {
        if reverse {
            (n != max).then(|| n.wrapping_add(1) & mask)
        } else {
            Some(n)
        }
    });
    let (lhs, rhs, constant, less) = if reverse && threshold.is_none() {
        (rhs, lhs, constant(lhs), less)
    } else {
        (lhs, rhs, threshold, less ^ reverse)
    };
    // For x < 0x1200, equal high bytes already imply false. Testing the
    // low byte against zero cannot change the carry. Keep at least one byte.
    let low = constant.map_or(0, |k| (k.trailing_zeros() as usize / 8).min(bytes - 1));
    Order {
        lhs,
        rhs,
        constant,
        low,
        less,
    }
}
