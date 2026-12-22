//! Borland FBOV. A call to a resident INT 3Fh slot enters a procedure in
//! a separately loaded code block. Use file offsets so distinct overlays
//! can share a DOS load address without aliasing in the listing.
use crate::dos_image::DosImage;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Overlays {
    // Segment words *inside* overlay code index the FBOV descriptor table.
    pub(super) segments: BTreeMap<u32, u16>,
    // Resident far-call thunk file offset -> overlay procedure file offset.
    pub(super) gates: BTreeMap<u32, u32>,
    pub(super) blocks: Vec<std::ops::Range<usize>>,
}

pub(super) fn parse(file: &[u8], mz: &DosImage) -> Result<Overlays, String> {
    let mut layout = Overlays::default();
    let tail = &file[mz.end..];
    if !tail.starts_with(b"FBOV") {
        return Ok(layout);
    }
    let word = |i: usize| -> usize { usize::from(u16::from_le_bytes([file[i], file[i + 1]])) };
    let long = |i: usize| -> usize { word(i) | (word(i + 2) << 16) };
    if tail.len() < 16 || long(mz.end + 4) > tail.len() - 16 {
        return Err("invalid FBOV trailer".into());
    }
    let table = long(mz.end + 8);
    let count = long(mz.end + 12);
    if table < mz.load || table > mz.end || count > (mz.end - table) / 8 {
        return Err("FBOV descriptor table outside resident image".into());
    }
    let payload = mz.end + 16;
    let limit = payload + long(mz.end + 4);
    for index in 0..count {
        let record = table + index * 8;
        if word(record + 4) != 3 {
            continue;
        }
        let stub = mz.load + 16 * word(record) + word(record + 6);
        if stub + 32 > mz.end || word(stub) != 0x3fcd {
            return Err("invalid FBOV resident stub".into());
        }
        let start = payload
            .checked_add(long(stub + 4))
            .ok_or("invalid FBOV offset")?;
        let size = word(stub + 8);
        let fix_bytes = word(stub + 10);
        let entries = word(stub + 12);
        if start > limit
            || size + fix_bytes > limit - start
            || fix_bytes % 2 != 0
            || stub + 32 + 5 * entries > mz.end
            || 32 + 5 * entries > word(record + 2)
        {
            return Err("invalid FBOV code, fixup or export range".into());
        }
        let end = start + size;
        layout.blocks.push(start..end);
        for i in 0..entries {
            let gate = stub + 32 + 5 * i;
            if word(gate) != 0x3fcd || word(gate + 2) >= size {
                return Err("invalid FBOV export".into());
            }
            layout
                .gates
                .insert(gate as u32, (start + word(gate + 2)) as u32);
        }
        for pos in (end..end + fix_bytes).step_by(2) {
            let at = start + word(pos);
            if at + 2 > end || word(at) % 8 != 0 || word(at) / 8 >= count {
                return Err("invalid FBOV relocation".into());
            }
            layout
                .segments
                .insert(at as u32, word(table + word(at)) as u16);
        }
    }
    layout.blocks.sort_by_key(|block| block.start);
    if layout.blocks.windows(2).any(|b| b[0].end > b[1].start) {
        return Err("overlapping FBOV code blocks".into());
    }
    Ok(layout)
}
