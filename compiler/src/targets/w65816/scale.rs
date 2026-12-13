//! Turn the shared byte multiplier into a short native word calculation
//! for constants with two set bits. The loop must have no other entry.
use super::{byte, frame_byte, Offsets, Op, S};
use std::collections::HashMap;
use std::fmt::Write;

/// Count definitions and uses in the whole image, including jump tables
/// and branches from outside the current routine.
pub(super) fn references(image: &str) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    for token in image.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_') {
        if token.contains("__internal") {
            *counts.entry(token).or_default() += 1;
        }
    }
    counts
}

pub(super) fn select(
    out: &mut String,
    ops: &[Op<'_>],
    live: &[S],
    offsets: &Offsets<'_>,
    references: &HashMap<&str, usize>,
) -> Option<usize> {
    // Match widening_mul after register and branch selection. If either
    // byte was promoted, the result layout may have changed. Leave it alone.
    let [("lda", multiplier), ("sta", "__eb_r"), ("lda", zero), ("ldx", count), ("lsr", "__eb_r"), body @ ..] =
        ops
    else {
        return None;
    };
    let [(repeat, ""), ("bcc", skip), ("clc", ""), ("adc", factor), (shift, ""), tail @ ..] = body
    else {
        return None;
    };
    let [("ror", "a"), ("ror", "__eb_r"), ("dex", ""), ("bne", back), output @ ..] = tail else {
        return None;
    };
    let [("sta", hi), ("lda", "__eb_r"), ("sta", lo), rest @ ..] = output else {
        return None;
    };
    let len = ops.len() - rest.len();
    if byte(zero)? != 0
        || byte(count)? != 8
        || repeat.strip_suffix(':')? != *back
        || shift.strip_suffix(':')? != *skip
        || references.get(back)? != &2
        || references.get(skip)? != &2
        || live[len - 1].intersects(S::X | S::N | S::Z | S::C | S::V)
    {
        return None;
    }
    let (coefficient, source) = match (byte(multiplier), byte(factor)) {
        (Some(k), None) => (k, factor),
        (None, Some(k)) => (k, multiplier),
        _ => return None,
    };
    let target = frame_byte(lo, offsets)?;
    if coefficient.count_ones() != 2
        || target < 0
        || frame_byte(source, offsets)? < 0
        || target.checked_add(1)? != frame_byte(hi, offsets)?
    {
        return None;
    }

    // For k = (2^distance + 1) * 2^low, save x in its own result
    // slot and form ((x << distance) + x) << low. Load the byte before
    // widening so a neighboring byte is never read. At most seven shifts
    // of an unsigned byte precede ADC, so carry is already clear.
    let low = coefficient.trailing_zeros();
    let distance = coefficient.ilog2() - low;
    writeln!(
        out,
        "    lda {source}\n    rep #$20\n.a16\n    and #$00ff\n    sta {lo}"
    )
    .unwrap();
    for _ in 0..distance {
        out.push_str("    asl a\n");
    }
    writeln!(out, "    adc {lo}").unwrap();
    for _ in 0..low {
        out.push_str("    asl a\n");
    }
    // A contains the original low result on exit. Preserve the scratch
    // byte too unless we return immediately to a caller that owns none.
    writeln!(out, "    sta {lo}\n    sep #$20\n.a8").unwrap();
    if rest.first() != Some(&("rts", "")) {
        out.push_str("    sta __eb_r\n");
    }
    Some(len)
}
