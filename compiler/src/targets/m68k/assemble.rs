//! Encode the Motorola MC68000 dialect printed by da8b.
//! Every decoded MC68000 instruction reassembles to its exact byte sequence.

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
    fn parse(s: &str) -> Option<Self> {
        match s {
            "b" => Some(Self::Byte),
            "w" => Some(Self::Word),
            "l" => Some(Self::Long),
            _ => None,
        }
    }
    fn bits(self) -> u16 {
        match self {
            Self::Byte => 0,
            Self::Word => 1,
            Self::Long => 2,
        }
    }
}

fn parse_u32(s: &str) -> Result<u32, String> {
    let val = if let Some(hex) = s.strip_prefix('$').or_else(|| s.strip_prefix("0x")) {
        u32::from_str_radix(hex, 16)
    } else {
        s.parse()
    };
    val.map_err(|_| format!("invalid number '{s}'"))
}

fn parse_signed(s: &str) -> Result<i64, String> {
    if let Some(rest) = s.strip_prefix('-') {
        Ok(-i64::from(parse_u32(rest)?))
    } else if let Some(rest) = s.strip_prefix('+') {
        Ok(i64::from(parse_u32(rest)?))
    } else {
        Ok(i64::from(parse_u32(s)?))
    }
}

fn parse_i16(s: &str) -> Result<i16, String> {
    let v = parse_signed(s)?;
    if (-32768..=32767).contains(&v) {
        Ok(v as i16)
    } else if !s.starts_with('-') && (0..=65535).contains(&v) {
        Ok(v as u16 as i16)
    } else {
        Err(format!("16-bit displacement out of range '{s}'"))
    }
}

fn parse_i8(s: &str) -> Result<i8, String> {
    let v = parse_signed(s)?;
    if (-128..=127).contains(&v) {
        Ok(v as i8)
    } else {
        Err(format!("8-bit value out of range '{s}'"))
    }
}

fn data_reg(s: &str) -> Option<u16> {
    let d = s.strip_prefix('d')?;
    (d.len() == 1 && (b'0'..=b'7').contains(&d.as_bytes()[0]))
        .then(|| u16::from(d.as_bytes()[0] - b'0'))
}

fn addr_reg(s: &str) -> Option<u16> {
    if s == "sp" {
        return Some(7);
    }
    let a = s.strip_prefix('a')?;
    (a.len() == 1 && (b'0'..=b'7').contains(&a.as_bytes()[0]))
        .then(|| u16::from(a.as_bytes()[0] - b'0'))
}

fn encode_imm(s: &str, size: Size) -> Result<Vec<u8>, String> {
    let body = s
        .strip_prefix('#')
        .ok_or_else(|| format!("expected immediate '{s}'"))?;
    match size {
        Size::Byte => {
            let word = if body.starts_with('-') {
                let v = parse_i8(body)?;
                v as u8 as u16
            } else {
                let u = parse_u32(body)?;
                if u <= 0x00ff || (0xff00..=0xffff).contains(&u) {
                    u as u16
                } else {
                    return Err(format!("byte immediate out of range '{s}'"));
                }
            };
            Ok(word.to_be_bytes().to_vec())
        }
        Size::Word => {
            let w = if body.starts_with('-') {
                parse_i16(body)? as u16
            } else {
                u16::try_from(parse_u32(body)?)
                    .map_err(|_| format!("word immediate out of range '{s}'"))?
            };
            Ok(w.to_be_bytes().to_vec())
        }
        Size::Long => {
            let l = if body.starts_with('-') {
                let v = parse_signed(body)?;
                i32::try_from(v).map_err(|_| format!("long immediate out of range '{s}'"))? as u32
            } else {
                parse_u32(body)?
            };
            Ok(l.to_be_bytes().to_vec())
        }
    }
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

struct Ea {
    mode: u16,
    reg: u16,
    ext: Vec<u8>,
}

impl Ea {
    fn bits(&self) -> u16 {
        (self.mode << 3) | self.reg
    }

    fn parse(text: &str, ext_pc: u32, size: Option<Size>, allow: Allow) -> Result<Self, String> {
        let ea = Self::parse_raw(text, ext_pc, size)?;
        if !allow.accepts(ea.mode, ea.reg, size) {
            return Err(format!("addressing mode not permitted here: '{text}'"));
        }
        Ok(ea)
    }

    fn parse_raw(text: &str, ext_pc: u32, size: Option<Size>) -> Result<Self, String> {
        if let Some(reg) = data_reg(text) {
            return Ok(Self {
                mode: 0,
                reg,
                ext: Vec::new(),
            });
        }
        if let Some(reg) = addr_reg(text) {
            return Ok(Self {
                mode: 1,
                reg,
                ext: Vec::new(),
            });
        }
        if let Some(inner) = text.strip_prefix("-(").and_then(|s| s.strip_suffix(')')) {
            if let Some(reg) = addr_reg(inner) {
                return Ok(Self {
                    mode: 4,
                    reg,
                    ext: Vec::new(),
                });
            }
        }
        if let Some(inner) = text.strip_prefix('(').and_then(|s| s.strip_suffix(")+")) {
            if let Some(reg) = addr_reg(inner) {
                return Ok(Self {
                    mode: 3,
                    reg,
                    ext: Vec::new(),
                });
            }
        }
        if let Some(inner) = text.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            if let Some(reg) = addr_reg(inner) {
                return Ok(Self {
                    mode: 2,
                    reg,
                    ext: Vec::new(),
                });
            }
        }
        if text.starts_with('#') {
            let sz = size.ok_or_else(|| format!("immediate operand not allowed: '{text}'"))?;
            return Ok(Self {
                mode: 7,
                reg: 4,
                ext: encode_imm(text, sz)?,
            });
        }
        if !text.contains('(') {
            if let Some(addr) = text.strip_suffix(".w") {
                let v = parse_signed(addr)?;
                let w = if (-32768..=65535).contains(&v) {
                    v as u16
                } else if (0xffff_8000u32 as i64..=0xffff_ffffu32 as i64).contains(&v) {
                    (v & 0xffff) as u16
                } else {
                    return Err(format!("short absolute address out of range '{text}'"));
                };
                return Ok(Self {
                    mode: 7,
                    reg: 0,
                    ext: w.to_be_bytes().to_vec(),
                });
            }
            if let Some(addr) = text.strip_suffix(".l") {
                let l = parse_u32(addr)?;
                return Ok(Self {
                    mode: 7,
                    reg: 1,
                    ext: l.to_be_bytes().to_vec(),
                });
            }
        }
        if let Some((disp_str, rest)) = text.split_once('(') {
            let inside = rest
                .strip_suffix(')')
                .ok_or_else(|| format!("unclosed operand '{text}'"))?;
            if let Some((base, idx_spec)) = inside.split_once(',') {
                let idx_bits = parse_index_spec(idx_spec)?;
                if base == "pc" {
                    let target = parse_u32(disp_str)?;
                    let delta = target.wrapping_sub(ext_pc) as i32;
                    let d8 = i8::try_from(delta).map_err(|_| {
                        format!("PC-relative index displacement out of range '{text}'")
                    })?;
                    let ext = idx_bits | u16::from(d8 as u8);
                    return Ok(Self {
                        mode: 7,
                        reg: 3,
                        ext: ext.to_be_bytes().to_vec(),
                    });
                }
                let reg =
                    addr_reg(base).ok_or_else(|| format!("invalid base register '{text}'"))?;
                let d8 = if disp_str.is_empty() {
                    0
                } else {
                    parse_i8(disp_str)?
                };
                let ext = idx_bits | u16::from(d8 as u8);
                return Ok(Self {
                    mode: 6,
                    reg,
                    ext: ext.to_be_bytes().to_vec(),
                });
            } else {
                if inside == "pc" {
                    let target = parse_u32(disp_str)?;
                    let delta = target.wrapping_sub(ext_pc) as i32;
                    let d16 = i16::try_from(delta)
                        .map_err(|_| format!("PC-relative displacement out of range '{text}'"))?;
                    return Ok(Self {
                        mode: 7,
                        reg: 2,
                        ext: (d16 as u16).to_be_bytes().to_vec(),
                    });
                }
                let reg =
                    addr_reg(inside).ok_or_else(|| format!("invalid base register '{text}'"))?;
                let d16 = parse_i16(disp_str)?;
                return Ok(Self {
                    mode: 5,
                    reg,
                    ext: (d16 as u16).to_be_bytes().to_vec(),
                });
            }
        }
        Err(format!("invalid MC68000 operand '{text}'"))
    }
}

fn parse_index_spec(spec: &str) -> Result<u16, String> {
    let (reg_str, sz_str) = spec
        .split_once('.')
        .ok_or_else(|| format!("index register requires .w or .l: '{spec}'"))?;
    let sz_bit = match sz_str {
        "w" => 0,
        "l" => 0x0800,
        _ => return Err(format!("invalid index size '{spec}'")),
    };
    if let Some(d) = data_reg(reg_str) {
        Ok((d << 12) | sz_bit)
    } else if let Some(a) = addr_reg(reg_str) {
        Ok(0x8000 | (a << 12) | sz_bit)
    } else {
        Err(format!("invalid index register '{spec}'"))
    }
}

fn split_two(operands: &str) -> Result<(&str, &str), String> {
    let mut depth = 0i32;
    for (i, b) in operands.bytes().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b',' if depth == 0 => {
                let (a, rest) = operands.split_at(i);
                let b = &rest[1..];
                if a.is_empty() || b.is_empty() {
                    return Err(format!("malformed operand pair '{operands}'"));
                }
                return Ok((a, b));
            }
            _ => {}
        }
    }
    Err(format!("expected two operands in '{operands}'"))
}

fn parse_reg_list(spec: &str, reversed: bool) -> Result<u16, String> {
    let mut mask = 0u16;
    for item in spec.split('/') {
        let single = |name: &str| -> Result<u16, String> {
            if let Some(d) = data_reg(name) {
                Ok(d)
            } else if let Some(a) = addr_reg(name) {
                Ok(8 + a)
            } else {
                Err(format!("invalid register in list '{spec}'"))
            }
        };
        if let Some((lo, hi)) = item.split_once('-') {
            let a = single(lo)?;
            let b = single(hi)?;
            if a > b || (a < 8 && b >= 8) {
                return Err(format!("invalid register range '{item}'"));
            }
            for bit in a..=b {
                mask |= 1 << bit;
            }
        } else {
            mask |= 1 << single(item)?;
        }
    }
    if mask == 0 {
        return Err("empty movem register list".into());
    }
    Ok(if reversed { mask.reverse_bits() } else { mask })
}

fn emit(op: u16, ext: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + ext.len());
    out.extend_from_slice(&op.to_be_bytes());
    out.extend_from_slice(ext);
    out
}

fn parse_quick(s: &str) -> Result<u16, String> {
    let body = s
        .strip_prefix('#')
        .ok_or_else(|| format!("expected quick immediate '{s}'"))?;
    let q = parse_u32(body)?;
    if !(1..=8).contains(&q) {
        return Err(format!("quick count must be 1..8, got '{s}'"));
    }
    Ok(if q == 8 { 0 } else { q as u16 })
}

pub(super) fn encode(text: &str, pc: u32) -> Result<Vec<u8>, String> {
    if pc & 1 != 0 {
        return Err("unaligned MC68000 instruction address".into());
    }
    let (mnem, operands) = match text.split_once(' ') {
        Some((m, o)) => (m, o),
        None => {
            let op: u16 = match text {
                "illegal" => 0x4afc,
                "reset" => 0x4e70,
                "nop" => 0x4e71,
                "rte" => 0x4e73,
                "rts" => 0x4e75,
                "trapv" => 0x4e76,
                "rtr" => 0x4e77,
                _ => return Err(format!("unknown MC68000 instruction '{text}'")),
            };
            return Ok(op.to_be_bytes().to_vec());
        }
    };

    let (base, size_opt) = match mnem.split_once('.') {
        Some((b, s)) => (b, Some(s)),
        None => (mnem, None),
    };

    match base {
        "stop" if size_opt.is_none() => {
            let ext = encode_imm(operands, Size::Word)?;
            return Ok(emit(0x4e72, &ext));
        }
        "trap" if size_opt.is_none() => {
            let body = operands
                .strip_prefix('#')
                .ok_or_else(|| format!("expected trap vector '{operands}'"))?;
            let v = parse_u32(body)?;
            if v > 15 {
                return Err(format!("trap vector out of range '{operands}'"));
            }
            return Ok(emit(0x4e40 | v as u16, &[]));
        }
        "link" if size_opt.is_none() => {
            let (a, imm) = split_two(operands)?;
            let an = addr_reg(a).ok_or_else(|| format!("expected address register '{a}'"))?;
            let ext = encode_imm(imm, Size::Word)?;
            return Ok(emit(0x4e50 | an, &ext));
        }
        "unlk" if size_opt.is_none() => {
            let an = addr_reg(operands)
                .ok_or_else(|| format!("expected address register '{operands}'"))?;
            return Ok(emit(0x4e58 | an, &[]));
        }
        "swap" if size_opt.is_none() => {
            let dn =
                data_reg(operands).ok_or_else(|| format!("expected data register '{operands}'"))?;
            return Ok(emit(0x4840 | dn, &[]));
        }
        "ext" => {
            let sz =
                Size::parse(size_opt.ok_or("ext requires .w or .l")?).ok_or("invalid ext size")?;
            let dn =
                data_reg(operands).ok_or_else(|| format!("expected data register '{operands}'"))?;
            let op = match sz {
                Size::Word => 0x4880 | dn,
                Size::Long => 0x48c0 | dn,
                Size::Byte => return Err("ext.b does not exist".into()),
            };
            return Ok(emit(op, &[]));
        }
        "pea" if size_opt.is_none() => {
            let ea = Ea::parse(operands, pc.wrapping_add(2), None, Allow::Control)?;
            return Ok(emit(0x4840 | ea.bits(), &ea.ext));
        }
        "jsr" if size_opt.is_none() => {
            let ea = Ea::parse(operands, pc.wrapping_add(2), None, Allow::Control)?;
            return Ok(emit(0x4e80 | ea.bits(), &ea.ext));
        }
        "jmp" if size_opt.is_none() => {
            let ea = Ea::parse(operands, pc.wrapping_add(2), None, Allow::Control)?;
            return Ok(emit(0x4ec0 | ea.bits(), &ea.ext));
        }
        "lea" if size_opt.is_none() => {
            let (src, dst) = split_two(operands)?;
            let an = addr_reg(dst).ok_or_else(|| format!("expected address register '{dst}'"))?;
            let ea = Ea::parse(src, pc.wrapping_add(2), None, Allow::Control)?;
            return Ok(emit(0x41c0 | (an << 9) | ea.bits(), &ea.ext));
        }
        "chk" => {
            if size_opt != Some("w") && size_opt.is_some() {
                return Err("MC68000 chk only supports .w".into());
            }
            let (src, dst) = split_two(operands)?;
            let dn = data_reg(dst).ok_or_else(|| format!("expected data register '{dst}'"))?;
            let ea = Ea::parse(src, pc.wrapping_add(2), Some(Size::Word), Allow::Data)?;
            return Ok(emit(0x4180 | (dn << 9) | ea.bits(), &ea.ext));
        }
        "nbcd" | "tas" if size_opt.is_none() => {
            let ea = Ea::parse(
                operands,
                pc.wrapping_add(2),
                Some(Size::Byte),
                Allow::DataAlt,
            )?;
            let prefix = if base == "nbcd" { 0x4800 } else { 0x4ac0 };
            return Ok(emit(prefix | ea.bits(), &ea.ext));
        }
        "negx" | "clr" | "neg" | "not" | "tst" => {
            let sz =
                Size::parse(size_opt.ok_or("missing size suffix")?).ok_or("invalid size suffix")?;
            let ea = Ea::parse(operands, pc.wrapping_add(2), Some(sz), Allow::DataAlt)?;
            let hi = match base {
                "negx" => 0x4000,
                "clr" => 0x4200,
                "neg" => 0x4400,
                "not" => 0x4600,
                _ => 0x4a00,
            };
            return Ok(emit(hi | (sz.bits() << 6) | ea.bits(), &ea.ext));
        }
        "movem" => {
            let sz = Size::parse(size_opt.ok_or("movem requires .w or .l")?)
                .ok_or("invalid movem size")?;
            let sz_bit = match sz {
                Size::Word => 0,
                Size::Long => 0x0040,
                Size::Byte => return Err("movem.b does not exist".into()),
            };
            let (lhs, rhs) = split_two(operands)?;
            // If rhs parses as a register list and lhs is not a register list, it's mem -> reg.
            if let Ok(ea) = Ea::parse(rhs, pc.wrapping_add(4), None, Allow::MovemDst) {
                if parse_reg_list(lhs, false).is_ok() {
                    let mask = parse_reg_list(lhs, ea.mode == 4)?;
                    let mut ext = mask.to_be_bytes().to_vec();
                    ext.extend_from_slice(&ea.ext);
                    return Ok(emit(0x4880 | sz_bit | ea.bits(), &ext));
                }
            }
            let mask = parse_reg_list(rhs, false)?;
            let ea = Ea::parse(lhs, pc.wrapping_add(4), None, Allow::MovemSrc)?;
            let mut ext = mask.to_be_bytes().to_vec();
            ext.extend_from_slice(&ea.ext);
            return Ok(emit(0x4c80 | sz_bit | ea.bits(), &ext));
        }
        "movep" => {
            let sz = Size::parse(size_opt.ok_or("movep requires .w or .l")?)
                .ok_or("invalid movep size")?;
            let sz_bit = match sz {
                Size::Word => 0,
                Size::Long => 0x0040,
                Size::Byte => return Err("movep.b does not exist".into()),
            };
            let (lhs, rhs) = split_two(operands)?;
            if let Some(dn) = data_reg(lhs) {
                let ea = Ea::parse(rhs, pc.wrapping_add(2), None, Allow::Control)?;
                if ea.mode != 5 {
                    return Err("movep requires d16(An)".into());
                }
                return Ok(emit(0x0188 | (dn << 9) | sz_bit | ea.reg, &ea.ext));
            }
            let dn = data_reg(rhs).ok_or("movep destination must be Dn")?;
            let ea = Ea::parse(lhs, pc.wrapping_add(2), None, Allow::Control)?;
            if ea.mode != 5 {
                return Err("movep requires d16(An)".into());
            }
            return Ok(emit(0x0108 | (dn << 9) | sz_bit | ea.reg, &ea.ext));
        }
        "btst" | "bchg" | "bclr" | "bset" if size_opt.is_none() => {
            let sub = match base {
                "btst" => 0u16,
                "bchg" => 1,
                "bclr" => 2,
                _ => 3,
            };
            let (bit_op, target_op) = split_two(operands)?;
            if let Some(dn) = data_reg(bit_op) {
                let allow = if sub == 0 {
                    Allow::Data
                } else {
                    Allow::DataAlt
                };
                let sz = if data_reg(target_op).is_some() {
                    Size::Long
                } else {
                    Size::Byte
                };
                let ea = Ea::parse(target_op, pc.wrapping_add(2), Some(sz), allow)?;
                return Ok(emit(0x0100 | (dn << 9) | (sub << 6) | ea.bits(), &ea.ext));
            }
            let bit_body = bit_op
                .strip_prefix('#')
                .ok_or_else(|| format!("expected bit number '{bit_op}'"))?;
            let bit_num = u8::try_from(parse_u32(bit_body)?)
                .map_err(|_| format!("bit number out of range '{bit_op}'"))?;
            let allow = if sub == 0 {
                Allow::DataNoImm
            } else {
                Allow::DataAlt
            };
            let ea = Ea::parse(target_op, pc.wrapping_add(4), None, allow)?;
            let mut ext = vec![0, bit_num];
            ext.extend_from_slice(&ea.ext);
            return Ok(emit(0x0800 | (sub << 6) | ea.bits(), &ext));
        }
        "ori" | "andi" | "subi" | "addi" | "eori" | "cmpi" => {
            let (imm_op, dst_op) = split_two(operands)?;
            if dst_op == "ccr" && matches!(base, "ori" | "andi" | "eori") {
                if size_opt.is_some() && size_opt != Some("b") {
                    return Err("ccr immediate requires byte size".into());
                }
                let ext = encode_imm(imm_op, Size::Byte)?;
                let op = match base {
                    "ori" => 0x003c,
                    "andi" => 0x023c,
                    _ => 0x0a3c,
                };
                return Ok(emit(op, &ext));
            }
            if dst_op == "sr" && matches!(base, "ori" | "andi" | "eori") {
                if size_opt.is_some() && size_opt != Some("w") {
                    return Err("sr immediate requires word size".into());
                }
                let ext = encode_imm(imm_op, Size::Word)?;
                let op = match base {
                    "ori" => 0x007c,
                    "andi" => 0x027c,
                    _ => 0x0a7c,
                };
                return Ok(emit(op, &ext));
            }
            let sz =
                Size::parse(size_opt.ok_or("missing size suffix")?).ok_or("invalid size suffix")?;
            let mut ext = encode_imm(imm_op, sz)?;
            let allow = if base == "cmpi" {
                Allow::DataNoImm
            } else {
                Allow::DataAlt
            };
            let ea = Ea::parse(
                dst_op,
                pc.wrapping_add(2 + ext.len() as u32),
                Some(sz),
                allow,
            )?;
            ext.extend_from_slice(&ea.ext);
            let group = match base {
                "ori" => 0x0000,
                "andi" => 0x0200,
                "subi" => 0x0400,
                "addi" => 0x0600,
                "eori" => 0x0a00,
                _ => 0x0c00,
            };
            return Ok(emit(group | (sz.bits() << 6) | ea.bits(), &ext));
        }
        "move" => {
            let (src_op, dst_op) = split_two(operands)?;
            if dst_op == "usp" && matches!(size_opt, None | Some("l")) {
                let an = addr_reg(src_op).ok_or("move to usp requires An")?;
                return Ok(emit(0x4e60 | an, &[]));
            }
            if src_op == "usp" && matches!(size_opt, None | Some("l")) {
                let an = addr_reg(dst_op).ok_or("move from usp requires An")?;
                return Ok(emit(0x4e68 | an, &[]));
            }
            if src_op == "sr" && matches!(size_opt, None | Some("w")) {
                let ea = Ea::parse(dst_op, pc.wrapping_add(2), Some(Size::Word), Allow::DataAlt)?;
                return Ok(emit(0x40c0 | ea.bits(), &ea.ext));
            }
            if dst_op == "ccr" && matches!(size_opt, None | Some("w")) {
                let ea = Ea::parse(src_op, pc.wrapping_add(2), Some(Size::Word), Allow::Data)?;
                return Ok(emit(0x44c0 | ea.bits(), &ea.ext));
            }
            if dst_op == "sr" && matches!(size_opt, None | Some("w")) {
                let ea = Ea::parse(src_op, pc.wrapping_add(2), Some(Size::Word), Allow::Data)?;
                return Ok(emit(0x46c0 | ea.bits(), &ea.ext));
            }
            let sz = Size::parse(size_opt.ok_or("move requires .b, .w or .l")?)
                .ok_or("invalid move size")?;
            let src = Ea::parse(src_op, pc.wrapping_add(2), Some(sz), Allow::All)?;
            let dst = Ea::parse(
                dst_op,
                pc.wrapping_add(2 + src.ext.len() as u32),
                Some(sz),
                Allow::DataAlt,
            )?;
            let line = match sz {
                Size::Byte => 0x1000,
                Size::Long => 0x2000,
                Size::Word => 0x3000,
            };
            let op = line | (dst.reg << 9) | (dst.mode << 6) | src.bits();
            let mut ext = src.ext;
            ext.extend_from_slice(&dst.ext);
            return Ok(emit(op, &ext));
        }
        "movea" => {
            let sz = Size::parse(size_opt.ok_or("movea requires .w or .l")?)
                .ok_or("invalid movea size")?;
            let line = match sz {
                Size::Word => 0x3000,
                Size::Long => 0x2000,
                Size::Byte => return Err("movea.b does not exist".into()),
            };
            let (src_op, dst_op) = split_two(operands)?;
            let an = addr_reg(dst_op).ok_or("movea destination must be An")?;
            let src = Ea::parse(src_op, pc.wrapping_add(2), Some(sz), Allow::All)?;
            return Ok(emit(line | (an << 9) | (1 << 6) | src.bits(), &src.ext));
        }
        "moveq" if matches!(size_opt, None | Some("l")) => {
            let (imm_op, dst_op) = split_two(operands)?;
            let body = imm_op
                .strip_prefix('#')
                .ok_or_else(|| format!("expected immediate '{imm_op}'"))?;
            let val = parse_i8(body)?;
            let dn = data_reg(dst_op).ok_or("moveq destination must be Dn")?;
            return Ok(emit(0x7000 | (dn << 9) | u16::from(val as u8), &[]));
        }
        "addq" | "subq" => {
            let sz =
                Size::parse(size_opt.ok_or("missing size suffix")?).ok_or("invalid size suffix")?;
            let (q_op, dst_op) = split_two(operands)?;
            let q = parse_quick(q_op)?;
            let ea = Ea::parse(dst_op, pc.wrapping_add(2), Some(sz), Allow::Alterable)?;
            let sub_bit = if base == "subq" { 0x0100 } else { 0 };
            return Ok(emit(
                0x5000 | (q << 9) | sub_bit | (sz.bits() << 6) | ea.bits(),
                &ea.ext,
            ));
        }
        "adda" | "suba" | "cmpa" => {
            let sz =
                Size::parse(size_opt.ok_or("missing size suffix")?).ok_or("invalid size suffix")?;
            let ooo = match sz {
                Size::Word => 3u16,
                Size::Long => 7,
                Size::Byte => return Err(format!("{base}.b does not exist")),
            };
            let (src_op, dst_op) = split_two(operands)?;
            let an = addr_reg(dst_op).ok_or_else(|| format!("{base} destination must be An"))?;
            let ea = Ea::parse(src_op, pc.wrapping_add(2), Some(sz), Allow::All)?;
            let hi = match base {
                "suba" => 0x9000,
                "cmpa" => 0xb000,
                _ => 0xd000,
            };
            return Ok(emit(hi | (an << 9) | (ooo << 6) | ea.bits(), &ea.ext));
        }
        "addx" | "subx" => {
            let sz =
                Size::parse(size_opt.ok_or("missing size suffix")?).ok_or("invalid size suffix")?;
            let (src_op, dst_op) = split_two(operands)?;
            let hi = if base == "addx" { 0xd100 } else { 0x9100 };
            if let (Some(ry), Some(rx)) = (data_reg(src_op), data_reg(dst_op)) {
                return Ok(emit(hi | (rx << 9) | (sz.bits() << 6) | ry, &[]));
            }
            let sy = src_op
                .strip_prefix("-(")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(addr_reg);
            let dx = dst_op
                .strip_prefix("-(")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(addr_reg);
            if let (Some(ry), Some(rx)) = (sy, dx) {
                return Ok(emit(hi | (rx << 9) | (sz.bits() << 6) | 0x0008 | ry, &[]));
            }
            return Err(format!("invalid {base} operands '{operands}'"));
        }
        "abcd" | "sbcd" if matches!(size_opt, None | Some("b")) => {
            let (src_op, dst_op) = split_two(operands)?;
            let hi = if base == "abcd" { 0xc100 } else { 0x8100 };
            if let (Some(ry), Some(rx)) = (data_reg(src_op), data_reg(dst_op)) {
                return Ok(emit(hi | (rx << 9) | ry, &[]));
            }
            let sy = src_op
                .strip_prefix("-(")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(addr_reg);
            let dx = dst_op
                .strip_prefix("-(")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(addr_reg);
            if let (Some(ry), Some(rx)) = (sy, dx) {
                return Ok(emit(hi | (rx << 9) | 0x0008 | ry, &[]));
            }
            return Err(format!("invalid {base} operands '{operands}'"));
        }
        "exg" if matches!(size_opt, None | Some("l")) => {
            let (lhs, rhs) = split_two(operands)?;
            if let (Some(rx), Some(ry)) = (data_reg(lhs), data_reg(rhs)) {
                return Ok(emit(0xc140 | (rx << 9) | ry, &[]));
            }
            if let (Some(rx), Some(ry)) = (addr_reg(lhs), addr_reg(rhs)) {
                return Ok(emit(0xc148 | (rx << 9) | ry, &[]));
            }
            if let (Some(rx), Some(ry)) = (data_reg(lhs), addr_reg(rhs)) {
                return Ok(emit(0xc188 | (rx << 9) | ry, &[]));
            }
            return Err(format!("invalid exg operands '{operands}'"));
        }
        "cmpm" => {
            let sz =
                Size::parse(size_opt.ok_or("missing size suffix")?).ok_or("invalid size suffix")?;
            let (lhs, rhs) = split_two(operands)?;
            let ay = lhs
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(")+"))
                .and_then(addr_reg)
                .ok_or("cmpm requires (Ay)+,(Ax)+")?;
            let ax = rhs
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(")+"))
                .and_then(addr_reg)
                .ok_or("cmpm requires (Ay)+,(Ax)+")?;
            return Ok(emit(0xb108 | (ax << 9) | (sz.bits() << 6) | ay, &[]));
        }
        "divu" | "divs" | "mulu" | "muls" => {
            if size_opt.is_some() && size_opt != Some("w") {
                return Err(format!("MC68000 {base} only supports .w"));
            }
            let (src_op, dst_op) = split_two(operands)?;
            let dn = data_reg(dst_op).ok_or_else(|| format!("{base} destination must be Dn"))?;
            let ea = Ea::parse(src_op, pc.wrapping_add(2), Some(Size::Word), Allow::Data)?;
            let hi = match base {
                "divu" => 0x80c0,
                "divs" => 0x81c0,
                "mulu" => 0xc0c0,
                _ => 0xc1c0,
            };
            return Ok(emit(hi | (dn << 9) | ea.bits(), &ea.ext));
        }
        "add" | "sub" | "and" | "or" | "cmp" | "eor" => {
            let sz =
                Size::parse(size_opt.ok_or("missing size suffix")?).ok_or("invalid size suffix")?;
            let (src_op, dst_op) = split_two(operands)?;
            let hi = match base {
                "or" => 0x8000,
                "sub" => 0x9000,
                "cmp" | "eor" => 0xb000,
                "and" => 0xc000,
                _ => 0xd000,
            };
            if base == "eor" {
                let dn = data_reg(src_op).ok_or("eor source must be Dn")?;
                let ea = Ea::parse(dst_op, pc.wrapping_add(2), Some(sz), Allow::DataAlt)?;
                return Ok(emit(
                    hi | (dn << 9) | 0x0100 | (sz.bits() << 6) | ea.bits(),
                    &ea.ext,
                ));
            }
            if let Some(dn) = data_reg(dst_op) {
                let allow = if matches!(base, "and" | "or") {
                    Allow::Data
                } else {
                    Allow::All
                };
                let ea = Ea::parse(src_op, pc.wrapping_add(2), Some(sz), allow)?;
                return Ok(emit(hi | (dn << 9) | (sz.bits() << 6) | ea.bits(), &ea.ext));
            }
            if base == "cmp" {
                return Err("cmp destination must be Dn".into());
            }
            let dn =
                data_reg(src_op).ok_or_else(|| format!("{base} memory form requires Dn source"))?;
            let ea = Ea::parse(dst_op, pc.wrapping_add(2), Some(sz), Allow::MemAlt)?;
            return Ok(emit(
                hi | (dn << 9) | 0x0100 | (sz.bits() << 6) | ea.bits(),
                &ea.ext,
            ));
        }
        "asl" | "asr" | "lsl" | "lsr" | "roxl" | "roxr" | "rol" | "ror" => {
            let dir_bit = if base.ends_with('l') { 0x0100 } else { 0 };
            let kind = match &base[..base.len() - 1] {
                "as" => 0u16,
                "ls" => 1,
                "rox" => 2,
                _ => 3,
            };
            if operands.contains(',')
                && (!operands.contains('(')
                    || operands.starts_with('#')
                    || data_reg(operands.split_once(',').unwrap().0).is_some())
            {
                let sz = Size::parse(size_opt.ok_or("register shift requires size suffix")?)
                    .ok_or("invalid shift size")?;
                let (cnt_op, dst_op) = split_two(operands)?;
                let dy = data_reg(dst_op).ok_or("register shift destination must be Dn")?;
                if let Some(dx) = data_reg(cnt_op) {
                    return Ok(emit(
                        0xe020 | (dx << 9) | dir_bit | (sz.bits() << 6) | (kind << 3) | dy,
                        &[],
                    ));
                }
                let q = parse_quick(cnt_op)?;
                return Ok(emit(
                    0xe000 | (q << 9) | dir_bit | (sz.bits() << 6) | (kind << 3) | dy,
                    &[],
                ));
            }
            if size_opt.is_some() && size_opt != Some("w") {
                return Err("memory shift only supports .w".into());
            }
            let ea = Ea::parse(
                operands,
                pc.wrapping_add(2),
                Some(Size::Word),
                Allow::MemAlt,
            )?;
            return Ok(emit(0xe0c0 | (kind << 9) | dir_bit | ea.bits(), &ea.ext));
        }
        _ => {}
    }

    // Branches: bra, bsr, b<cc> (.b/.s or .w)
    if let Some(cc) = match base {
        "bra" => Some(0u16),
        "bsr" => Some(1),
        _ => base
            .strip_prefix('b')
            .and_then(|c| COND.iter().position(|&k| k == c))
            .filter(|&i| i >= 2)
            .map(|i| i as u16),
    } {
        let target = parse_u32(operands)?;
        let delta = target.wrapping_sub(pc.wrapping_add(2)) as i32;
        if delta & 1 != 0 {
            return Err(format!("odd branch displacement in '{text}'"));
        }
        return match size_opt {
            Some("b" | "s") => {
                if delta == 0 {
                    return Err("short branch cannot encode zero displacement".into());
                }
                let d8 = i8::try_from(delta)
                    .map_err(|_| format!("short branch out of range '{text}'"))?;
                Ok(emit(0x6000 | (cc << 8) | u16::from(d8 as u8), &[]))
            }
            Some("w") | None => {
                let d16 = i16::try_from(delta)
                    .map_err(|_| format!("word branch out of range '{text}'"))?;
                Ok(emit(0x6000 | (cc << 8), &(d16 as u16).to_be_bytes()))
            }
            _ => Err(format!("invalid branch size in '{text}'")),
        };
    }

    // DBcc (including dbra alias for dbf)
    if let Some(cc) = if base == "dbra" {
        Some(1u16)
    } else {
        base.strip_prefix("db")
            .and_then(|c| COND.iter().position(|&k| k == c))
            .map(|i| i as u16)
    } {
        if size_opt.is_some() && size_opt != Some("w") {
            return Err(format!("invalid dbcc size in '{text}'"));
        }
        let (reg_op, target_op) = split_two(operands)?;
        let dn = data_reg(reg_op).ok_or("dbcc requires Dn counter")?;
        let target = parse_u32(target_op)?;
        let delta = target.wrapping_sub(pc.wrapping_add(2)) as i32;
        if delta & 1 != 0 {
            return Err(format!("odd dbcc displacement in '{text}'"));
        }
        let d16 = i16::try_from(delta).map_err(|_| format!("dbcc out of range '{text}'"))?;
        return Ok(emit(0x50c8 | (cc << 8) | dn, &(d16 as u16).to_be_bytes()));
    }

    // Scc
    if let Some(cc) = base
        .strip_prefix('s')
        .and_then(|c| COND.iter().position(|&k| k == c))
        .map(|i| i as u16)
    {
        if size_opt.is_some() && size_opt != Some("b") {
            return Err(format!("invalid scc size in '{text}'"));
        }
        let ea = Ea::parse(
            operands,
            pc.wrapping_add(2),
            Some(Size::Byte),
            Allow::DataAlt,
        )?;
        return Ok(emit(0x50c0 | (cc << 8) | ea.bits(), &ea.ext));
    }

    Err(format!("unknown MC68000 instruction '{text}'"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::m68k_decoder::decode;

    #[test]
    fn all_65536_opcode_words_round_trip_exactly_across_extensions_and_pcs() {
        let tails: [[u8; 8]; 3] = [
            [0x00, 0x54, 0x00, 0x12, 0x34, 0x56, 0x78, 0x9a],
            [0xff, 0xde, 0xff, 0xfc, 0x00, 0x03, 0xa3, 0x18],
            [0x80, 0x04, 0x7f, 0xfe, 0xff, 0xff, 0x80, 0x00],
        ];
        let mut decoded_count = 0usize;
        for pc in [0x000000u32, 0x03a000] {
            for tail in &tails {
                for op in 0..=u16::MAX {
                    let [hi, lo] = op.to_be_bytes();
                    let buf = [
                        hi, lo, tail[0], tail[1], tail[2], tail[3], tail[4], tail[5], tail[6],
                        tail[7],
                    ];
                    if let Some((len, text)) = decode(&buf, pc) {
                        let rebuilt = encode(&text, pc).unwrap_or_else(|e| {
                            panic!("op ${op:04x} -> '{text}' at ${pc:06x}: {e}")
                        });
                        assert_eq!(
                            rebuilt,
                            &buf[..len],
                            "op ${op:04x} -> '{text}' at ${pc:06x}"
                        );
                        decoded_count += 1;
                    }
                }
            }
        }
        assert!(
            decoded_count > 150_000,
            "unexpectedly few valid opcodes: {decoded_count}"
        );
    }

    #[test]
    fn rejects_68020_odd_branches_and_bad_addressing_modes() {
        for bad in [
            "move.b a0,d0",
            "movea.b d0,a0",
            "bra.b $001002",   // zero displacement from $1000
            "bra.b $001003",   // odd displacement
            "add.w d0,a1",     // must use adda.w
            "eor.w #$1234,d0", // must use eori.w
            "jmp d0",
            "jsr #$1234",
        ] {
            assert!(encode(bad, 0x1000).is_err(), "accepted invalid '{bad}'");
        }
    }
}
