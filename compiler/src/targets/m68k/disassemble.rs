//! Strict Motorola MC68000 instruction decoder for da8b.
//! Rejects 68010/68020 extensions, unaligned branch displacements and
//! non-canonical extension words so data blocks never masquerade as code.

const COND: [&str; 16] = [
    "t", "f", "hi", "ls", "cc", "cs", "ne", "eq", "vc", "vs", "pl", "mi", "ge", "lt", "gt", "le",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Size {
    Byte,
    Word,
    Long,
}

impl Size {
    fn from_bits(bits: u16) -> Option<Self> {
        match bits {
            0 => Some(Self::Byte),
            1 => Some(Self::Word),
            2 => Some(Self::Long),
            _ => None,
        }
    }
    fn suffix(self) -> &'static str {
        match self {
            Self::Byte => "b",
            Self::Word => "w",
            Self::Long => "l",
        }
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    base_pc: u32,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8], base_pc: u32) -> Self {
        Self {
            bytes,
            pos: 0,
            base_pc,
        }
    }
    fn current_pc(&self) -> u32 {
        self.base_pc.wrapping_add(self.pos as u32)
    }
    fn u16(&mut self) -> Option<u16> {
        let pair = self.bytes.get(self.pos..self.pos + 2)?;
        self.pos += 2;
        Some(u16::from_be_bytes([pair[0], pair[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        let quad = self.bytes.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_be_bytes([quad[0], quad[1], quad[2], quad[3]]))
    }
    fn imm(&mut self, size: Size) -> Option<String> {
        match size {
            Size::Byte => {
                let w = self.u16()?;
                if w <= 0x00ff {
                    Some(format!("#${w:02x}"))
                } else if (w >> 8) == 0xff {
                    Some(format!("#${w:04x}"))
                } else {
                    None
                }
            }
            Size::Word => Some(format!("#${:04x}", self.u16()?)),
            Size::Long => Some(format!("#${:08x}", self.u32()?)),
        }
    }
}

fn fmt_d16(d: i16) -> String {
    if d < 0 {
        format!("-${:04x}", d.unsigned_abs())
    } else {
        format!("${:04x}", d as u16)
    }
}

fn fmt_d8(d: i8) -> String {
    if d < 0 {
        format!("-${:02x}", d.unsigned_abs())
    } else {
        format!("${:02x}", d as u8)
    }
}

fn brief_index(ext: u16) -> Option<(String, i8)> {
    // Bits 10..8 are 000 on MC68000 (scale and full extension belong to 68020+).
    if ext & 0x0700 != 0 {
        return None;
    }
    let kind = if ext & 0x8000 != 0 { 'a' } else { 'd' };
    let reg = (ext >> 12) & 7;
    let size = if ext & 0x0800 != 0 { 'l' } else { 'w' };
    Some((format!("{kind}{reg}.{size}"), ext as u8 as i8))
}

#[derive(Clone, Copy)]
enum Allow {
    All,
    Data,
    DataNoImm,
    Alterable,
    DataAlt,
    MemAlt,
    Control,
    MovemDst,
    MovemSrc,
}

impl Allow {
    fn accepts(self, mode: u16, reg: u16, size: Option<Size>) -> bool {
        if mode == 7 && reg > 4 {
            return false;
        }
        if mode == 1 && size == Some(Size::Byte) {
            return false;
        }
        let is_data = mode != 1;
        let is_mem = matches!(mode, 2..=6) || (mode == 7 && reg <= 4);
        let is_ctrl = matches!(mode, 2 | 5 | 6) || (mode == 7 && reg <= 3);
        let is_alt = mode <= 6 || (mode == 7 && reg <= 1);
        match self {
            Self::All => true,
            Self::Data => is_data,
            Self::DataNoImm => is_data && !(mode == 7 && reg == 4),
            Self::Alterable => is_alt,
            Self::DataAlt => is_data && is_alt,
            Self::MemAlt => is_mem && is_alt,
            Self::Control => is_ctrl,
            Self::MovemDst => (is_ctrl && is_alt) || mode == 4,
            Self::MovemSrc => is_ctrl || mode == 3,
        }
    }
}

fn ea(
    cur: &mut Cursor<'_>,
    mode: u16,
    reg: u16,
    size: Option<Size>,
    allow: Allow,
) -> Option<String> {
    if !allow.accepts(mode, reg, size) {
        return None;
    }
    Some(match mode {
        0 => format!("d{reg}"),
        1 => format!("a{reg}"),
        2 => format!("(a{reg})"),
        3 => format!("(a{reg})+"),
        4 => format!("-(a{reg})"),
        5 => {
            let d = cur.u16()? as i16;
            format!("{}(a{reg})", fmt_d16(d))
        }
        6 => {
            let (idx, d) = brief_index(cur.u16()?)?;
            format!("{}(a{reg},{idx})", fmt_d8(d))
        }
        7 => match reg {
            0 => format!("${:04x}.w", cur.u16()?),
            1 => format!("${:06x}.l", cur.u32()?),
            2 => {
                let ext_pc = cur.current_pc();
                let d = cur.u16()? as i16;
                let target = ext_pc.wrapping_add_signed(i32::from(d));
                format!("${target:06x}(pc)")
            }
            3 => {
                let ext_pc = cur.current_pc();
                let (idx, d) = brief_index(cur.u16()?)?;
                let target = ext_pc.wrapping_add_signed(i32::from(d));
                format!("${target:06x}(pc,{idx})")
            }
            4 => cur.imm(size?)?,
            _ => return None,
        },
        _ => return None,
    })
}

fn format_reg_list(mask: u16, reversed: bool) -> Option<String> {
    if mask == 0 {
        return None;
    }
    let norm = if reversed { mask.reverse_bits() } else { mask };
    let mut parts = Vec::new();
    for (prefix, base) in [('d', 0u16), ('a', 8u16)] {
        let mut i = 0u16;
        while i < 8 {
            if (norm >> (base + i)) & 1 != 0 {
                let start = i;
                while i + 1 < 8 && (norm >> (base + i + 1)) & 1 != 0 {
                    i += 1;
                }
                if i > start {
                    parts.push(format!("{prefix}{start}-{prefix}{i}"));
                } else {
                    parts.push(format!("{prefix}{start}"));
                }
            }
            i += 1;
        }
    }
    Some(parts.join("/"))
}

pub(super) fn decode(bytes: &[u8], pc: u32) -> Option<(usize, String)> {
    if pc & 1 != 0 {
        return None;
    }
    let mut cur = Cursor::new(bytes, pc);
    let op = cur.u16()?;
    let text = match op >> 12 {
        0x0 => line0(op, &mut cur)?,
        0x1 => move_op(op, Size::Byte, &mut cur)?,
        0x2 => move_op(op, Size::Long, &mut cur)?,
        0x3 => move_op(op, Size::Word, &mut cur)?,
        0x4 => line4(op, &mut cur)?,
        0x5 => line5(op, &mut cur)?,
        0x6 => line6(op, &mut cur, pc)?,
        0x7 => line7(op)?,
        0x8 => line8(op, &mut cur)?,
        0x9 => add_sub(op, "sub", &mut cur)?,
        0xb => line_b(op, &mut cur)?,
        0xc => line_c(op, &mut cur)?,
        0xd => add_sub(op, "add", &mut cur)?,
        0xe => line_e(op, &mut cur)?,
        _ => return None,
    };
    Some((cur.pos, text))
}

fn line0(op: u16, cur: &mut Cursor<'_>) -> Option<String> {
    let mode = (op >> 3) & 7;
    let reg = op & 7;
    match op {
        0x003c => return Some(format!("ori {},ccr", cur.imm(Size::Byte)?)),
        0x007c => return Some(format!("ori {},sr", cur.imm(Size::Word)?)),
        0x023c => return Some(format!("andi {},ccr", cur.imm(Size::Byte)?)),
        0x027c => return Some(format!("andi {},sr", cur.imm(Size::Word)?)),
        0x0a3c => return Some(format!("eori {},ccr", cur.imm(Size::Byte)?)),
        0x0a7c => return Some(format!("eori {},sr", cur.imm(Size::Word)?)),
        _ => {}
    }
    if op & 0x0100 != 0 {
        let dn = (op >> 9) & 7;
        let sub = (op >> 6) & 3;
        if mode == 1 {
            let d = cur.u16()? as i16;
            let sz = if sub & 1 != 0 { "l" } else { "w" };
            return Some(if sub >= 2 {
                format!("movep.{sz} d{dn},{}(a{reg})", fmt_d16(d))
            } else {
                format!("movep.{sz} {}(a{reg}),d{dn}", fmt_d16(d))
            });
        }
        let name = ["btst", "bchg", "bclr", "bset"][sub as usize];
        let allow = if sub == 0 {
            Allow::Data
        } else {
            Allow::DataAlt
        };
        // Dynamic bit size is long for Dn and byte for memory.
        let sz = if mode == 0 { Size::Long } else { Size::Byte };
        let dst = ea(cur, mode, reg, Some(sz), allow)?;
        return Some(format!("{name} d{dn},{dst}"));
    }
    let group = (op >> 9) & 7;
    if group == 4 {
        let sub = (op >> 6) & 3;
        let bit_word = cur.u16()?;
        if (bit_word >> 8) != 0 {
            return None;
        }
        let name = ["btst", "bchg", "bclr", "bset"][sub as usize];
        let allow = if sub == 0 {
            Allow::DataNoImm
        } else {
            Allow::DataAlt
        };
        let dst = ea(cur, mode, reg, None, allow)?;
        return Some(format!("{name} #${bit_word:02x},{dst}"));
    }
    let name = match group {
        0 => "ori",
        1 => "andi",
        2 => "subi",
        3 => "addi",
        5 => "eori",
        6 => "cmpi",
        _ => return None,
    };
    let size = Size::from_bits((op >> 6) & 3)?;
    let imm = cur.imm(size)?;
    let allow = if group == 6 {
        Allow::DataNoImm
    } else {
        Allow::DataAlt
    };
    let dst = ea(cur, mode, reg, Some(size), allow)?;
    Some(format!("{name}.{} {imm},{dst}", size.suffix()))
}

fn move_op(op: u16, size: Size, cur: &mut Cursor<'_>) -> Option<String> {
    let src_mode = (op >> 3) & 7;
    let src_reg = op & 7;
    let dst_mode = (op >> 6) & 7;
    let dst_reg = (op >> 9) & 7;
    let src = ea(cur, src_mode, src_reg, Some(size), Allow::All)?;
    if dst_mode == 1 {
        if size == Size::Byte {
            return None;
        }
        return Some(format!("movea.{} {src},a{dst_reg}", size.suffix()));
    }
    let dst = ea(cur, dst_mode, dst_reg, Some(size), Allow::DataAlt)?;
    Some(format!("move.{} {src},{dst}", size.suffix()))
}

fn line4(op: u16, cur: &mut Cursor<'_>) -> Option<String> {
    match op {
        0x4afc => return Some("illegal".into()),
        0x4e70 => return Some("reset".into()),
        0x4e71 => return Some("nop".into()),
        0x4e72 => return Some(format!("stop #${:04x}", cur.u16()?)),
        0x4e73 => return Some("rte".into()),
        0x4e75 => return Some("rts".into()),
        0x4e76 => return Some("trapv".into()),
        0x4e77 => return Some("rtr".into()),
        0x4e40..=0x4e4f => return Some(format!("trap #${:x}", op & 15)),
        0x4e50..=0x4e57 => {
            let d = cur.u16()? as i16;
            return Some(format!("link a{},#{}", op & 7, fmt_d16(d)));
        }
        0x4e58..=0x4e5f => return Some(format!("unlk a{}", op & 7)),
        0x4e60..=0x4e67 => return Some(format!("move.l a{},usp", op & 7)),
        0x4e68..=0x4e6f => return Some(format!("move.l usp,a{}", op & 7)),
        0x4840..=0x4847 => return Some(format!("swap d{}", op & 7)),
        0x4880..=0x4887 => return Some(format!("ext.w d{}", op & 7)),
        0x48c0..=0x48c7 => return Some(format!("ext.l d{}", op & 7)),
        _ => {}
    }
    let mode = (op >> 3) & 7;
    let reg = op & 7;
    if op & 0xffc0 == 0x4e80 {
        return Some(format!("jsr {}", ea(cur, mode, reg, None, Allow::Control)?));
    }
    if op & 0xffc0 == 0x4ec0 {
        return Some(format!("jmp {}", ea(cur, mode, reg, None, Allow::Control)?));
    }
    if op & 0xffc0 == 0x4840 {
        return Some(format!("pea {}", ea(cur, mode, reg, None, Allow::Control)?));
    }
    if op & 0xf1c0 == 0x41c0 {
        let an = (op >> 9) & 7;
        return Some(format!(
            "lea {},a{an}",
            ea(cur, mode, reg, None, Allow::Control)?
        ));
    }
    if op & 0xf1c0 == 0x4180 {
        let dn = (op >> 9) & 7;
        return Some(format!(
            "chk.w {},d{dn}",
            ea(cur, mode, reg, Some(Size::Word), Allow::Data)?
        ));
    }
    if op & 0xfb80 == 0x4880 {
        let to_reg = op & 0x0400 != 0;
        let sz = if op & 0x0040 != 0 { "l" } else { "w" };
        let mask = cur.u16()?;
        if to_reg {
            let list = format_reg_list(mask, false)?;
            let src = ea(cur, mode, reg, None, Allow::MovemSrc)?;
            return Some(format!("movem.{sz} {src},{list}"));
        } else {
            let list = format_reg_list(mask, mode == 4)?;
            let dst = ea(cur, mode, reg, None, Allow::MovemDst)?;
            return Some(format!("movem.{sz} {list},{dst}"));
        }
    }
    match (op >> 8) & 0x0f {
        0x0 if (op >> 6) & 3 == 3 => Some(format!(
            "move.w sr,{}",
            ea(cur, mode, reg, Some(Size::Word), Allow::DataAlt)?
        )),
        0x4 if (op >> 6) & 3 == 3 => Some(format!(
            "move.w {},ccr",
            ea(cur, mode, reg, Some(Size::Word), Allow::Data)?
        )),
        0x6 if (op >> 6) & 3 == 3 => Some(format!(
            "move.w {},sr",
            ea(cur, mode, reg, Some(Size::Word), Allow::Data)?
        )),
        0x8 if (op >> 6) & 3 == 0 => Some(format!(
            "nbcd {}",
            ea(cur, mode, reg, Some(Size::Byte), Allow::DataAlt)?
        )),
        0xa if (op >> 6) & 3 == 3 => Some(format!(
            "tas {}",
            ea(cur, mode, reg, Some(Size::Byte), Allow::DataAlt)?
        )),
        sub @ (0x0 | 0x2 | 0x4 | 0x6 | 0xa) => {
            let size = Size::from_bits((op >> 6) & 3)?;
            let name = match sub {
                0x0 => "negx",
                0x2 => "clr",
                0x4 => "neg",
                0x6 => "not",
                _ => "tst",
            };
            let dst = ea(cur, mode, reg, Some(size), Allow::DataAlt)?;
            Some(format!("{name}.{} {dst}", size.suffix()))
        }
        _ => None,
    }
}

fn line5(op: u16, cur: &mut Cursor<'_>) -> Option<String> {
    let mode = (op >> 3) & 7;
    let reg = op & 7;
    if (op >> 6) & 3 == 3 {
        let cc = COND[((op >> 8) & 15) as usize];
        if mode == 1 {
            let disp = cur.u16()? as i16;
            if disp & 1 != 0 {
                return None;
            }
            let target = cur
                .base_pc
                .wrapping_add(2)
                .wrapping_add_signed(i32::from(disp));
            return Some(format!("db{cc} d{reg},${target:06x}"));
        }
        let dst = ea(cur, mode, reg, Some(Size::Byte), Allow::DataAlt)?;
        return Some(format!("s{cc} {dst}"));
    }
    let size = Size::from_bits((op >> 6) & 3)?;
    let raw_q = (op >> 9) & 7;
    let q = if raw_q == 0 { 8 } else { raw_q };
    let name = if op & 0x0100 != 0 { "subq" } else { "addq" };
    let dst = ea(cur, mode, reg, Some(size), Allow::Alterable)?;
    Some(format!("{name}.{} #${q:x},{dst}", size.suffix()))
}

fn line6(op: u16, cur: &mut Cursor<'_>, pc: u32) -> Option<String> {
    let cc = (op >> 8) & 15;
    let name = match cc {
        0 => "bra",
        1 => "bsr",
        _ => &format!("b{}", COND[cc as usize]),
    };
    let d8 = (op & 0xff) as u8 as i8;
    if d8 == 0 {
        let d16 = cur.u16()? as i16;
        if d16 & 1 != 0 {
            return None;
        }
        let target = pc.wrapping_add(2).wrapping_add_signed(i32::from(d16));
        Some(format!("{name}.w ${target:06x}"))
    } else {
        if d8 & 1 != 0 {
            return None;
        }
        let target = pc.wrapping_add(2).wrapping_add_signed(i32::from(d8));
        Some(format!("{name}.b ${target:06x}"))
    }
}

fn line7(op: u16) -> Option<String> {
    if op & 0x0100 != 0 {
        return None;
    }
    let dn = (op >> 9) & 7;
    let imm = (op & 0xff) as u8 as i8;
    Some(format!("moveq #{},d{dn}", fmt_d8(imm)))
}

fn line8(op: u16, cur: &mut Cursor<'_>) -> Option<String> {
    let rx = (op >> 9) & 7;
    let ooo = (op >> 6) & 7;
    let mode = (op >> 3) & 7;
    let ry = op & 7;
    match ooo {
        3 => Some(format!(
            "divu.w {},d{rx}",
            ea(cur, mode, ry, Some(Size::Word), Allow::Data)?
        )),
        7 => Some(format!(
            "divs.w {},d{rx}",
            ea(cur, mode, ry, Some(Size::Word), Allow::Data)?
        )),
        4 if mode == 0 => Some(format!("sbcd d{ry},d{rx}")),
        4 if mode == 1 => Some(format!("sbcd -(a{ry}),-(a{rx})")),
        0..=2 => {
            let sz = Size::from_bits(ooo)?;
            Some(format!(
                "or.{} {},d{rx}",
                sz.suffix(),
                ea(cur, mode, ry, Some(sz), Allow::Data)?
            ))
        }
        4..=6 => {
            let sz = Size::from_bits(ooo - 4)?;
            Some(format!(
                "or.{} d{rx},{}",
                sz.suffix(),
                ea(cur, mode, ry, Some(sz), Allow::MemAlt)?
            ))
        }
        _ => None,
    }
}

fn add_sub(op: u16, name: &str, cur: &mut Cursor<'_>) -> Option<String> {
    let rx = (op >> 9) & 7;
    let ooo = (op >> 6) & 7;
    let mode = (op >> 3) & 7;
    let ry = op & 7;
    match ooo {
        3 => Some(format!(
            "{name}a.w {},a{rx}",
            ea(cur, mode, ry, Some(Size::Word), Allow::All)?
        )),
        7 => Some(format!(
            "{name}a.l {},a{rx}",
            ea(cur, mode, ry, Some(Size::Long), Allow::All)?
        )),
        0..=2 => {
            let sz = Size::from_bits(ooo)?;
            Some(format!(
                "{name}.{} {},d{rx}",
                sz.suffix(),
                ea(cur, mode, ry, Some(sz), Allow::All)?
            ))
        }
        4..=6 if mode == 0 => {
            let sz = Size::from_bits(ooo - 4)?;
            Some(format!("{name}x.{} d{ry},d{rx}", sz.suffix()))
        }
        4..=6 if mode == 1 => {
            let sz = Size::from_bits(ooo - 4)?;
            Some(format!("{name}x.{} -(a{ry}),-(a{rx})", sz.suffix()))
        }
        4..=6 => {
            let sz = Size::from_bits(ooo - 4)?;
            Some(format!(
                "{name}.{} d{rx},{}",
                sz.suffix(),
                ea(cur, mode, ry, Some(sz), Allow::MemAlt)?
            ))
        }
        _ => None,
    }
}

fn line_b(op: u16, cur: &mut Cursor<'_>) -> Option<String> {
    let rx = (op >> 9) & 7;
    let ooo = (op >> 6) & 7;
    let mode = (op >> 3) & 7;
    let ry = op & 7;
    match ooo {
        3 => Some(format!(
            "cmpa.w {},a{rx}",
            ea(cur, mode, ry, Some(Size::Word), Allow::All)?
        )),
        7 => Some(format!(
            "cmpa.l {},a{rx}",
            ea(cur, mode, ry, Some(Size::Long), Allow::All)?
        )),
        0..=2 => {
            let sz = Size::from_bits(ooo)?;
            Some(format!(
                "cmp.{} {},d{rx}",
                sz.suffix(),
                ea(cur, mode, ry, Some(sz), Allow::All)?
            ))
        }
        4..=6 if mode == 1 => {
            let sz = Size::from_bits(ooo - 4)?;
            Some(format!("cmpm.{} (a{ry})+,(a{rx})+", sz.suffix()))
        }
        4..=6 => {
            let sz = Size::from_bits(ooo - 4)?;
            Some(format!(
                "eor.{} d{rx},{}",
                sz.suffix(),
                ea(cur, mode, ry, Some(sz), Allow::DataAlt)?
            ))
        }
        _ => None,
    }
}

fn line_c(op: u16, cur: &mut Cursor<'_>) -> Option<String> {
    let rx = (op >> 9) & 7;
    let ooo = (op >> 6) & 7;
    let mode = (op >> 3) & 7;
    let ry = op & 7;
    match ooo {
        3 => Some(format!(
            "mulu.w {},d{rx}",
            ea(cur, mode, ry, Some(Size::Word), Allow::Data)?
        )),
        7 => Some(format!(
            "muls.w {},d{rx}",
            ea(cur, mode, ry, Some(Size::Word), Allow::Data)?
        )),
        4 if mode == 0 => Some(format!("abcd d{ry},d{rx}")),
        4 if mode == 1 => Some(format!("abcd -(a{ry}),-(a{rx})")),
        5 if mode == 0 => Some(format!("exg d{rx},d{ry}")),
        5 if mode == 1 => Some(format!("exg a{rx},a{ry}")),
        6 if mode == 1 => Some(format!("exg d{rx},a{ry}")),
        0..=2 => {
            let sz = Size::from_bits(ooo)?;
            Some(format!(
                "and.{} {},d{rx}",
                sz.suffix(),
                ea(cur, mode, ry, Some(sz), Allow::Data)?
            ))
        }
        4..=6 => {
            let sz = Size::from_bits(ooo - 4)?;
            Some(format!(
                "and.{} d{rx},{}",
                sz.suffix(),
                ea(cur, mode, ry, Some(sz), Allow::MemAlt)?
            ))
        }
        _ => None,
    }
}

fn line_e(op: u16, cur: &mut Cursor<'_>) -> Option<String> {
    let dir = if op & 0x0100 != 0 { 'l' } else { 'r' };
    if (op >> 6) & 3 == 3 {
        let kind = match (op >> 9) & 7 {
            0 => "as",
            1 => "ls",
            2 => "rox",
            3 => "ro",
            _ => return None,
        };
        let mode = (op >> 3) & 7;
        let reg = op & 7;
        let dst = ea(cur, mode, reg, Some(Size::Word), Allow::MemAlt)?;
        return Some(format!("{kind}{dir}.w {dst}"));
    }
    let sz = Size::from_bits((op >> 6) & 3)?;
    let kind = ["as", "ls", "rox", "ro"][((op >> 3) & 3) as usize];
    let dy = op & 7;
    let cx = (op >> 9) & 7;
    if op & 0x0020 != 0 {
        Some(format!("{kind}{dir}.{} d{cx},d{dy}", sz.suffix()))
    } else {
        let count = if cx == 0 { 8 } else { cx };
        Some(format!("{kind}{dir}.{} #${count:x},d{dy}", sz.suffix()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_odd_addresses_68020_scales_and_line_f_padding() {
        assert!(decode(&[0x4e, 0x75], 1).is_none());
        assert!(decode(&[0xff, 0xff], 0).is_none());
        assert!(decode(&[0xa0, 0x00], 0).is_none());
        // Odd branch displacements are illegal on MC68000.
        assert!(decode(&[0x60, 0xff], 0).is_none());
        assert!(decode(&[0x60, 0x00, 0x00, 0x03], 0).is_none());
        // Scaled brief extension word (68020+) must not decode on MC68000.
        assert!(decode(&[0x30, 0x30, 0x02, 0x00], 0).is_none());
    }

    #[test]
    fn pc_relative_uses_extension_word_address_even_after_an_immediate_or_mask() {
        // btst #$05, $001014(pc): opcode at $1000, bit word at $1002, d16 at $1004 (+$10 = $1014).
        let bytes = [0x08, 0x3a, 0x00, 0x05, 0x00, 0x10];
        assert_eq!(
            decode(&bytes, 0x1000),
            Some((6, "btst #$05,$001014(pc)".into()))
        );
    }
}
