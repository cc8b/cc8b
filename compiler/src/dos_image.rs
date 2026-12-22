//! MZ files are kept verbatim, including the relocation directory, header
//! padding and any overlay. No relocation is applied to the on-disk words.
pub(crate) struct DosImage {
    pub load: usize,
    pub end: usize,
    pub entry: usize,
}

pub(crate) fn parse(data: &[u8]) -> Result<DosImage, String> {
    if data.len() < 28 || !matches!(&data[..2], b"MZ" | b"ZM") {
        return Err("expected a DOS MZ header".into());
    }
    let word = |i| usize::from(u16::from_le_bytes([data[i], data[i + 1]]));
    let (last, pages, relocations, load) = (word(2), word(4), word(6), word(8) * 16);
    if pages == 0 || last >= 512 || load < 28 {
        return Err("invalid MZ header size or page count".into());
    }
    let end = pages * 512 - (512 - last) % 512;
    let entry = load + word(22) * 16 + word(20);
    if load >= end || end > data.len() || entry >= end {
        return Err("MZ entry or load image outside file".into());
    }
    let table = word(24);
    if relocations > 0 && (table < 28 || table + relocations * 4 > load) {
        return Err("relocation directory outside MZ header".into());
    }
    for slot in (table..table + 4 * relocations).step_by(4) {
        if load + word(slot + 2) * 16 + word(slot) + 2 > end {
            return Err("relocation outside MZ load image".into());
        }
    }
    Ok(DosImage { load, end, entry })
}
