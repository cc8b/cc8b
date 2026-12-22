//! Strict Motorola MC6809 / MC6809E instruction decoder for da8b.
//! Rejects HD6309 extensions, undocumented Page 1/2/3 opcodes, and non-canonical
//! indexed/register postbytes so every decoded instruction round-trips 1-to-1.

const BRANCHES: [&str; 16] = [
    "bra", "brn", "bhi", "bls", "bcc", "bcs", "bne", "beq", "bvc", "bvs", "bpl", "bmi", "bge",
    "blt", "bgt", "ble",
];

const LBRANCHES: [&str; 16] = [
    "", "lbrn", "lbhi", "lbls", "lbcc", "lbcs", "lbne", "lbeq", "lbvc", "lbvs", "lbpl", "lbmi",
    "lbge", "lblt", "lbgt", "lble",
];

const IDX_REGS: [&str; 4] = ["x", "y", "u", "s"];

fn reg_name(code: u8) -> Option<&'static str> {
    Some(match code {
        0x0 => "d",
        0x1 => "x",
        0x2 => "y",
        0x3 => "u",
        0x4 => "s",
        0x5 => "pc",
        0x8 => "a",
        0x9 => "b",
        0xa => "cc",
        0xb => "dp",
        _ => return None,
    })
}

fn decode_reg_pair(post: u8) -> Option<String> {
    let hi = post >> 4;
    let lo = post & 0x0f;
    // Documented MC6809 TFR/EXG pairs require matching register widths.
    if (hi < 8) != (lo < 8) {
        return None;
    }
    Some(format!("{},{}", reg_name(hi)?, reg_name(lo)?))
}

fn decode_stack_mask(mask: u8, user_stack: bool) -> String {
    if mask == 0 {
        return "#$00".into();
    }
    let other = if user_stack { "s" } else { "u" };
    let names = ["cc", "a", "b", "dp", "x", "y", other, "pc"];
    let mut list = Vec::new();
    for (bit, name) in names.iter().enumerate() {
        if (mask & (1 << bit)) != 0 {
            list.push(*name);
        }
    }
    list.join(",")
}

fn fmt_d8(d: i8) -> String {
    if d < 0 {
        format!("-${:02x}", d.unsigned_abs())
    } else {
        format!("${:02x}", d as u8)
    }
}

fn fmt_off16(w: u16) -> String {
    if w >= 0xff00 {
        format!("-${:04x}", (w as i16).unsigned_abs())
    } else {
        format!("${w:04x}")
    }
}

/// Decode an MC6809 indexed operand starting at `bytes[idx_pos]`, where `pc` is
/// the address of the instruction's first opcode/prefix byte.
/// Returns `(total_instruction_len, formatted_operand)`.
fn decode_indexed(bytes: &[u8], idx_pos: usize, pc: u16) -> Option<(usize, String)> {
    let pb = *bytes.get(idx_pos)?;
    let rr = IDX_REGS[usize::from((pb >> 5) & 3)];
    if (pb & 0x80) == 0 {
        let raw = pb & 0x1f;
        let d = if (raw & 0x10) != 0 {
            (raw as i8) - 32
        } else {
            raw as i8
        };
        return Some((idx_pos + 1, format!("{d},{rr}")));
    }
    let ind = (pb & 0x10) != 0;
    let wrap = |inner: String| {
        if ind {
            format!("[{inner}]")
        } else {
            inner
        }
    };
    let mode = pb & 0x0f;
    match mode {
        0x00 if !ind => Some((idx_pos + 1, format!(",{rr}+"))),
        0x01 => Some((idx_pos + 1, wrap(format!(",{rr}++")))),
        0x02 if !ind => Some((idx_pos + 1, format!(",-{rr}"))),
        0x03 => Some((idx_pos + 1, wrap(format!(",--{rr}")))),
        0x04 => Some((idx_pos + 1, wrap(format!(",{rr}")))),
        0x05 => Some((idx_pos + 1, wrap(format!("b,{rr}")))),
        0x06 => Some((idx_pos + 1, wrap(format!("a,{rr}")))),
        0x08 => {
            let d = *bytes.get(idx_pos + 1)? as i8;
            Some((idx_pos + 2, wrap(format!("<{},{rr}", fmt_d8(d)))))
        }
        0x09 => {
            let w = u16::from_be_bytes([*bytes.get(idx_pos + 1)?, *bytes.get(idx_pos + 2)?]);
            Some((idx_pos + 3, wrap(format!(">{},{rr}", fmt_off16(w)))))
        }
        0x0b => Some((idx_pos + 1, wrap(format!("d,{rr}")))),
        0x0c if (pb & 0x60) == 0 => {
            let d = *bytes.get(idx_pos + 1)? as i8;
            let len = idx_pos + 2;
            let target = pc
                .wrapping_add(len as u16)
                .wrapping_add_signed(i16::from(d));
            Some((len, wrap(format!("<${target:04x},pcr"))))
        }
        0x0d if (pb & 0x60) == 0 => {
            let d = i16::from_be_bytes([*bytes.get(idx_pos + 1)?, *bytes.get(idx_pos + 2)?]);
            let len = idx_pos + 3;
            let target = pc.wrapping_add(len as u16).wrapping_add_signed(d);
            Some((len, wrap(format!(">${target:04x},pcr"))))
        }
        0x0f if pb == 0x9f => {
            let addr = u16::from_be_bytes([*bytes.get(idx_pos + 1)?, *bytes.get(idx_pos + 2)?]);
            Some((idx_pos + 3, format!("[${addr:04x}]")))
        }
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum AddrMode {
    Imm8,
    Imm16,
    Direct,
    Indexed,
    Extended,
}

fn finish_mode(
    bytes: &[u8],
    op_end: usize,
    pc: u16,
    name: &str,
    mode: AddrMode,
) -> Option<(usize, String)> {
    match mode {
        AddrMode::Imm8 => {
            let b = *bytes.get(op_end)?;
            Some((op_end + 1, format!("{name} #${b:02x}")))
        }
        AddrMode::Imm16 => {
            let w = u16::from_be_bytes([*bytes.get(op_end)?, *bytes.get(op_end + 1)?]);
            Some((op_end + 2, format!("{name} #${w:04x}")))
        }
        AddrMode::Direct => {
            let b = *bytes.get(op_end)?;
            Some((op_end + 1, format!("{name} <${b:02x}")))
        }
        AddrMode::Indexed => {
            let (len, ea) = decode_indexed(bytes, op_end, pc)?;
            Some((len, format!("{name} {ea}")))
        }
        AddrMode::Extended => {
            let w = u16::from_be_bytes([*bytes.get(op_end)?, *bytes.get(op_end + 1)?]);
            Some((op_end + 2, format!("{name} ${w:04x}")))
        }
    }
}

fn rmw_mnemonic(low: u8) -> Option<&'static str> {
    Some(match low {
        0x0 => "neg",
        0x3 => "com",
        0x4 => "lsr",
        0x6 => "ror",
        0x7 => "asr",
        0x8 => "lsl",
        0x9 => "rol",
        0xa => "dec",
        0xc => "inc",
        0xd => "tst",
        0xe => "jmp",
        0xf => "clr",
        _ => return None,
    })
}

fn decode_page2(bytes: &[u8], pc: u16) -> Option<(usize, String)> {
    let op = *bytes.get(1)?;
    match op {
        0x21..=0x2f => {
            let d = i16::from_be_bytes([*bytes.get(2)?, *bytes.get(3)?]);
            let target = pc.wrapping_add(4).wrapping_add_signed(d);
            let mnem = LBRANCHES[usize::from(op & 0x0f)];
            Some((4, format!("{mnem} ${target:04x}")))
        }
        0x3f => Some((2, "swi2".into())),
        _ => {
            let hi = op & 0xf0;
            let lo = op & 0x0f;
            let (name, allow_imm) = match (hi, lo) {
                (0x80 | 0x90 | 0xa0 | 0xb0, 0x3) => ("cmpd", true),
                (0x80 | 0x90 | 0xa0 | 0xb0, 0xc) => ("cmpy", true),
                (0x80 | 0x90 | 0xa0 | 0xb0, 0xe) => ("ldy", true),
                (0x90 | 0xa0 | 0xb0, 0xf) => ("sty", false),
                (0xc0 | 0xd0 | 0xe0 | 0xf0, 0xe) => ("lds", true),
                (0xd0 | 0xe0 | 0xf0, 0xf) => ("sts", false),
                _ => return None,
            };
            let mode = match hi {
                0x80 | 0xc0 if allow_imm => AddrMode::Imm16,
                0x90 | 0xd0 => AddrMode::Direct,
                0xa0 | 0xe0 => AddrMode::Indexed,
                0xb0 | 0xf0 => AddrMode::Extended,
                _ => return None,
            };
            finish_mode(bytes, 2, pc, name, mode)
        }
    }
}

fn decode_page3(bytes: &[u8], pc: u16) -> Option<(usize, String)> {
    let op = *bytes.get(1)?;
    match op {
        0x3f => Some((2, "swi3".into())),
        _ => {
            let hi = op & 0xf0;
            let lo = op & 0x0f;
            let name = match (hi, lo) {
                (0x80 | 0x90 | 0xa0 | 0xb0, 0x3) => "cmpu",
                (0x80 | 0x90 | 0xa0 | 0xb0, 0xc) => "cmps",
                _ => return None,
            };
            let mode = match hi {
                0x80 => AddrMode::Imm16,
                0x90 => AddrMode::Direct,
                0xa0 => AddrMode::Indexed,
                0xb0 => AddrMode::Extended,
                _ => return None,
            };
            finish_mode(bytes, 2, pc, name, mode)
        }
    }
}

pub(super) fn decode(bytes: &[u8], pc: u16) -> Option<(usize, String)> {
    let op = *bytes.first()?;
    match op {
        0x00..=0x0f => {
            let name = rmw_mnemonic(op)?;
            finish_mode(bytes, 1, pc, name, AddrMode::Direct)
        }
        0x10 => decode_page2(bytes, pc),
        0x11 => decode_page3(bytes, pc),
        0x12 => Some((1, "nop".into())),
        0x13 => Some((1, "sync".into())),
        0x16 => {
            let d = i16::from_be_bytes([*bytes.get(1)?, *bytes.get(2)?]);
            let target = pc.wrapping_add(3).wrapping_add_signed(d);
            Some((3, format!("lbra ${target:04x}")))
        }
        0x17 => {
            let d = i16::from_be_bytes([*bytes.get(1)?, *bytes.get(2)?]);
            let target = pc.wrapping_add(3).wrapping_add_signed(d);
            Some((3, format!("lbsr ${target:04x}")))
        }
        0x19 => Some((1, "daa".into())),
        0x1a => finish_mode(bytes, 1, pc, "orcc", AddrMode::Imm8),
        0x1c => finish_mode(bytes, 1, pc, "andcc", AddrMode::Imm8),
        0x1d => Some((1, "sex".into())),
        0x1e => Some((2, format!("exg {}", decode_reg_pair(*bytes.get(1)?)?))),
        0x1f => Some((2, format!("tfr {}", decode_reg_pair(*bytes.get(1)?)?))),
        0x20..=0x2f => {
            let d = *bytes.get(1)? as i8;
            let target = pc.wrapping_add(2).wrapping_add_signed(i16::from(d));
            let mnem = BRANCHES[usize::from(op & 0x0f)];
            Some((2, format!("{mnem} ${target:04x}")))
        }
        0x30..=0x33 => {
            let name = ["leax", "leay", "leau", "leas"][usize::from(op - 0x30)];
            finish_mode(bytes, 1, pc, name, AddrMode::Indexed)
        }
        0x34 => Some((
            2,
            format!("pshs {}", decode_stack_mask(*bytes.get(1)?, false)),
        )),
        0x35 => Some((
            2,
            format!("puls {}", decode_stack_mask(*bytes.get(1)?, false)),
        )),
        0x36 => Some((
            2,
            format!("pshu {}", decode_stack_mask(*bytes.get(1)?, true)),
        )),
        0x37 => Some((
            2,
            format!("pulu {}", decode_stack_mask(*bytes.get(1)?, true)),
        )),
        0x39 => Some((1, "rts".into())),
        0x3a => Some((1, "abx".into())),
        0x3b => Some((1, "rti".into())),
        0x3c => finish_mode(bytes, 1, pc, "cwai", AddrMode::Imm8),
        0x3d => Some((1, "mul".into())),
        0x3f => Some((1, "swi".into())),
        0x40..=0x4f => {
            let base = rmw_mnemonic(op & 0x0f)?;
            if base == "jmp" {
                return None;
            }
            Some((1, format!("{base}a")))
        }
        0x50..=0x5f => {
            let base = rmw_mnemonic(op & 0x0f)?;
            if base == "jmp" {
                return None;
            }
            Some((1, format!("{base}b")))
        }
        0x60..=0x6f => {
            let name = rmw_mnemonic(op & 0x0f)?;
            finish_mode(bytes, 1, pc, name, AddrMode::Indexed)
        }
        0x70..=0x7f => {
            let name = rmw_mnemonic(op & 0x0f)?;
            finish_mode(bytes, 1, pc, name, AddrMode::Extended)
        }
        0x80..=0xbf => {
            let hi = op & 0xf0;
            let lo = op & 0x0f;
            if op == 0x8d {
                let d = *bytes.get(1)? as i8;
                let target = pc.wrapping_add(2).wrapping_add_signed(i16::from(d));
                return Some((2, format!("bsr ${target:04x}")));
            }
            let (name, is_16, allow_imm) = match lo {
                0x0 => ("suba", false, true),
                0x1 => ("cmpa", false, true),
                0x2 => ("sbca", false, true),
                0x3 => ("subd", true, true),
                0x4 => ("anda", false, true),
                0x5 => ("bita", false, true),
                0x6 => ("lda", false, true),
                0x7 => ("sta", false, false),
                0x8 => ("eora", false, true),
                0x9 => ("adca", false, true),
                0xa => ("ora", false, true),
                0xb => ("adda", false, true),
                0xc => ("cmpx", true, true),
                0xd => ("jsr", false, false),
                0xe => ("ldx", true, true),
                0xf => ("stx", true, false),
                _ => unreachable!(),
            };
            let mode = match hi {
                0x80 if allow_imm => {
                    if is_16 {
                        AddrMode::Imm16
                    } else {
                        AddrMode::Imm8
                    }
                }
                0x90 => AddrMode::Direct,
                0xa0 => AddrMode::Indexed,
                0xb0 => AddrMode::Extended,
                _ => return None,
            };
            finish_mode(bytes, 1, pc, name, mode)
        }
        0xc0..=0xff => {
            let hi = op & 0xf0;
            let lo = op & 0x0f;
            let (name, is_16, allow_imm) = match lo {
                0x0 => ("subb", false, true),
                0x1 => ("cmpb", false, true),
                0x2 => ("sbcb", false, true),
                0x3 => ("addd", true, true),
                0x4 => ("andb", false, true),
                0x5 => ("bitb", false, true),
                0x6 => ("ldb", false, true),
                0x7 => ("stb", false, false),
                0x8 => ("eorb", false, true),
                0x9 => ("adcb", false, true),
                0xa => ("orb", false, true),
                0xb => ("addb", false, true),
                0xc => ("ldd", true, true),
                0xd => ("std", true, false),
                0xe => ("ldu", true, true),
                0xf => ("stu", true, false),
                _ => unreachable!(),
            };
            let mode = match hi {
                0xc0 if allow_imm => {
                    if is_16 {
                        AddrMode::Imm16
                    } else {
                        AddrMode::Imm8
                    }
                }
                0xd0 => AddrMode::Direct,
                0xe0 => AddrMode::Indexed,
                0xf0 => AddrMode::Extended,
                _ => return None,
            };
            finish_mode(bytes, 1, pc, name, mode)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_undocumented_opcodes_postbytes_and_truncations() {
        for bad in [
            &[0x01, 0x00][..],
            &[0x14],
            &[0x10, 0x20, 0x00, 0x00],
            &[0x10, 0x10, 0x3f],
            &[0x11, 0x26, 0x00, 0x00],
            &[0x38],
            &[0x3e],
            &[0x4e],
            &[0x5e],
            &[0x87, 0x00],
            &[0x8f, 0x00, 0x00],
            &[0xc7, 0x00],
            &[0xcd, 0x00, 0x00],
            &[0xcf, 0x00, 0x00],
            &[0x1e, 0x08],             // exg d,a (mismatched sizes)
            &[0x1f, 0x06],             // tfr d,<invalid>
            &[0xa6, 0x87],             // undocumented indexed mode 7
            &[0xa6, 0x90],             // indirect ,x+ is invalid
            &[0xa6, 0x92],             // indirect ,-x is invalid
            &[0xa6, 0x8f, 0x12, 0x34], // non-indirect extended postbyte $8f
            &[0xa6, 0xbf, 0x12, 0x34], // non-canonical extended indirect rr != 0
            &[0xa6, 0xac, 0x04],       // non-canonical pcr rr != 0
        ] {
            assert!(decode(bad, 0x8000).is_none(), "{bad:02x?}");
        }
    }
}
