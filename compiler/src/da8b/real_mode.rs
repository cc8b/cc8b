//! Follow direct x86 transfers in a real-mode load image. File offsets are
//! stable across DOS relocations. A stored far pointer contains offset first.
use super::Flow;
use crate::Hints;

pub(super) fn pointer(bytes: &[u8], start: u32, hints: &Hints) -> u32 {
    let (offset, seg) = bytes.split_at(bytes.len() - 2);
    let slot = start + offset.len() as u32;
    let selector = hints
        .overlays
        .segments
        .get(&slot)
        .copied()
        .unwrap_or(u16::from_le_bytes([seg[0], seg[1]]));
    let displacement = if offset.len() == 4 {
        u32::from_le_bytes(offset.try_into().unwrap())
    } else {
        u32::from(u16::from_le_bytes([offset[0], offset[1]]))
    };
    let address = hints
        .dos_load
        .wrapping_add(u32::from(selector) << 4)
        .wrapping_add(displacement);
    hints
        .overlays
        .gates
        .get(&address)
        .copied()
        .unwrap_or(address)
}

pub(super) fn flow(pc: u32, bytes: &[u8], hints: &Hints) -> Flow {
    use Flow::*;
    let Some((&op, args)) = bytes
        .iter()
        .position(|b| {
            !matches!(
                b,
                0x26 | 0x2e | 0x36 | 0x3e | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3
            )
        })
        .and_then(|i| bytes[i..].split_first())
    else {
        return End;
    };
    let relative = |tail: &[u8]| {
        let delta = match tail {
            [b] => i32::from(*b as i8),
            [l, h] => i32::from(i16::from_le_bytes([*l, *h])),
            _ => i32::from_le_bytes(tail.try_into().unwrap()),
        };
        pc.wrapping_add(bytes.len() as u32)
            .wrapping_add_signed(delta)
    };
    match op {
        0xe8 => Call(relative(args), false),
        0xe9 | 0xeb => Jump(relative(args), false),
        0x70..=0x7f | 0xe0..=0xe3 => Jump(relative(args), true),
        0x0f if matches!(args.first(), Some(0x80..=0x8f)) => Jump(relative(&args[1..]), true),
        0x9a => Call(
            pointer(args, pc + (bytes.len() - args.len()) as u32, hints),
            false,
        ),
        0xea => Jump(
            pointer(args, pc + (bytes.len() - args.len()) as u32, hints),
            false,
        ),
        0xff if matches!((args[0] >> 3) & 7, 4 | 5) => End,
        0xc2 | 0xc3 | 0xca | 0xcb | 0xcf | 0xf4 => End,
        0xcd if matches!(args, [0x20 | 0x27]) => End,
        _ => Next,
    }
}
