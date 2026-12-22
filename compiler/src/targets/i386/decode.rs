use super::{
    address,
    forms::{self, Field::*},
    *,
};

/// Return None for an incomplete or unsupported instruction, leaving the
/// caller free to display the bytes as data.
pub fn decode(bytes: &[u8], pc: u32) -> Option<(usize, String)> {
    let mut reader = Reader {
        bytes: &bytes[..bytes.len().min(15)],
        pos: 0,
    };
    let mut segment = None;
    let mut wide = false;
    let mut address32 = false;
    let mut repeat = None;
    let opcode = loop {
        let b = reader.byte()?;
        match b {
            0x66 if !wide => wide = true,
            0x67 if !address32 => address32 = true,
            0xf0 | 0xf2 | 0xf3 if repeat.is_none() => repeat = Some(b),
            b if OVERRIDE.contains(&b) && segment.is_none() => segment = Some(b),
            0x0f => break 0x0f00 | u16::from(reader.byte()?),
            _ => break u16::from(b),
        }
    };
    let form = forms::all().iter().find(|f| {
        f.opcode == opcode
            && f.wide == wide
            && !(opcode == 0x90 && !wide && f.name == "xchg")
            && f.extension
                .is_none_or(|ext| reader.peek().is_some_and(|v| (v >> 3) & 7 == ext))
    })?;
    let mod_rm = if form.modrm() { reader.byte()? } else { 0 };
    let reg = usize::from((mod_rm >> 3) & 7);
    let rm = usize::from(mod_rm & 7);
    let register = mod_rm >= 0xc0;
    // Segment registers store selectors, always 16 bits in memory.
    // MOV may load a selector into a 32-bit GPR, and cannot write CS.
    if opcode == 0x8e && reg == 1 || opcode == 0x8c && wide && !register {
        return None;
    }
    if repeat == Some(0xf0) && (register || !form.lockable()) {
        return None;
    }
    let mut args = Vec::new();
    let addr_size = if address32 { DWORD } else { WORD };
    let mut explicit_address = address32;
    for field in &form.fields {
        let operand = match *field {
            Fixed(s) => s.to_owned(),
            Reg(w) => regs(w)[reg].to_owned(),
            Segment => SEG.get(reg)?.to_string(),
            Rm(w) if register => regs(w)[rm].to_owned(),
            Mem | FarMem(_) | Rm(_) => {
                if register {
                    return None;
                }
                let avoid_moffs = matches!(opcode, 0x88..=0x8b) && reg == 0;
                let expr =
                    address::decode(&mut reader, mod_rm, addr_size, segment.take(), avoid_moffs)?;
                if REG32.iter().any(|r| expr.contains(r)) {
                    explicit_address = false;
                }
                match *field {
                    FarMem(w) => format!("far {} {expr}", width(w)),
                    Rm(w) if !form.rm_inferred() => format!("{} {expr}", width(w)),
                    _ => expr,
                }
            }
            Absolute(_) => address::absolute(&mut reader, addr_size, segment.take())?,
            Imm(w) => {
                let imm = integer(reader.read(w)?, w);
                if matches!(opcode, 0x68 | 0x69) {
                    format!("{} {imm}", width(w))
                } else {
                    imm
                }
            }
            SignedByte => {
                let val = signed(reader.read(BYTE)?, BYTE);
                let sign = if val < 0 { "-" } else { "" };
                format!("byte {sign}{}", integer(val.unsigned_abs() as u32, BYTE))
            }
            Relative(w) => {
                let delta = signed(reader.read(w)?, w);
                let target = pc
                    .wrapping_add(reader.pos as u32)
                    .wrapping_add_signed(delta as i32);
                let hint = match (w, opcode) {
                    (BYTE, 0xe0..=0xe3) | (WORD, 0xe8) => "",
                    (BYTE, _) => "short ",
                    (DWORD, _) => "near dword ",
                    _ => "near ",
                };
                if target > 0xffffff {
                    format!("{hint}${target:08x}")
                } else {
                    format!("{hint}${target:06x}")
                }
            }
            Far(w) => {
                let offset = integer(reader.read(w)?, w);
                let para = integer(reader.read(WORD)?, WORD);
                let hint = if w == DWORD { "dword " } else { "" };
                format!("{hint}{para}:{offset}")
            }
        };
        args.push(operand);
    }
    let mut mnemonic = if form.name == "jcxz" && address32 {
        explicit_address = false;
        "jecxz".to_owned()
    } else {
        form.name.to_owned()
    };
    if register && form.directional() {
        mnemonic.push_str(".ld");
    } else if register && form.has_shorter_form(reg, rm) {
        mnemonic.push_str(".rm");
    }
    let mut text = String::new();
    if let Some(p) = repeat {
        text.push_str(match p {
            0xf0 => "lock ",
            0xf2 => "repne ",
            _ => "rep ",
        });
    }
    if let Some(code) = segment {
        let which = OVERRIDE.iter().position(|p| *p == code)?;
        text.push_str(SEG[which]);
        text.push(' ');
    }
    if explicit_address {
        text.push_str("a32 ");
    }
    if wide
        && matches!(
            opcode,
            0x06 | 0x07
                | 0x0e
                | 0x16
                | 0x17
                | 0x1e
                | 0x1f
                | 0x0fa0
                | 0x0fa1
                | 0x0fa8
                | 0x0fa9
                | 0xc2
                | 0xc3
                | 0xc8
                | 0xc9
                | 0xca
                | 0xcb
                | 0x6a
        )
    {
        text.push_str("o32 ");
    }
    text.push_str(&mnemonic);
    if !args.is_empty() {
        text.push(' ');
        text.push_str(&args.join(", "));
    }
    Some((reader.pos, text))
}
