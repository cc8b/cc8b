//! Encode the Z80 dialect printed by da8b. Operand fields and prefixes are
//! selected from the instruction itself, including IXH/IXL and IYH/IYL.

use super::number;

type Encoding = Result<Vec<u8>, String>;
const REG: [&str; 8] = ["b", "c", "d", "e", "h", "l", "(hl)", "a"];

fn field(names: &[&str], operand: &str) -> Option<u8> {
    names
        .iter()
        .position(|&name| name == operand)
        .map(|i| i as u8)
}

fn byte(text: &str) -> Result<u8, String> {
    u8::try_from(number(text)?).map_err(|_| format!("byte out of range: {text}"))
}

fn memory(text: &str) -> Option<&str> {
    text.strip_prefix('(')?.strip_suffix(')')
}

fn word(mut bytes: Vec<u8>, value: &str) -> Encoding {
    bytes.extend(number(value)?.to_le_bytes());
    Ok(bytes)
}

fn pair(text: &str) -> Option<u8> {
    field(&["bc", "de", "hl", "sp"], text)
}

fn hl_op(reg: &str, op: u8) -> Encoding {
    match reg {
        "hl" => Ok(vec![op]),
        "ix" => Ok(vec![0xdd, op]),
        "iy" => Ok(vec![0xfd, op]),
        _ => Err(format!("expected hl, ix or iy, got {reg}")),
    }
}

// Registers and indirect byte operands use the same three-bit field. Code 6
// denotes memory. Only an indexed memory operand carries a displacement.
#[derive(Clone, Copy)]
struct Reg {
    code: u8,
    prefix: Option<u8>,
    displacement: Option<u8>,
}

impl Reg {
    fn parse(text: &str) -> Result<Option<Self>, String> {
        if let Some(code) = field(&REG, text) {
            return Ok(Some(Self {
                code,
                prefix: None,
                displacement: None,
            }));
        }
        for (index, prefix) in [("ix", 0xdd), ("iy", 0xfd)] {
            if let Some(half @ ("h" | "l")) = text.strip_prefix(index) {
                return Ok(Some(Self {
                    code: if half == "h" { 4 } else { 5 },
                    prefix: Some(prefix),
                    displacement: None,
                }));
            }
            if let Some(offset) = memory(text).and_then(|s| s.strip_prefix(index)) {
                if offset.contains("++") || offset.contains("-+") {
                    return Err(format!("invalid indexed operand: {text}"));
                }
                let signed = if offset.is_empty() {
                    0
                } else if let Some(n) = offset.strip_prefix('-') {
                    -i32::from(number(n)?)
                } else if let Some(n) = offset.strip_prefix('+') {
                    i32::from(number(n)?)
                } else {
                    return Err(format!("invalid indexed operand: {text}"));
                };
                let d = i8::try_from(signed)
                    .map_err(|_| format!("displacement out of range: {text}"))?;
                return Ok(Some(Self {
                    code: 6,
                    prefix: Some(prefix),
                    displacement: Some(d as u8),
                }));
            }
        }
        Ok(None)
    }

    fn emit(self, opcode: u8) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(4);
        bytes.extend(self.prefix);
        bytes.push(opcode);
        bytes.extend(self.displacement);
        bytes
    }

    fn conflicts_with_half(self, other: Self) -> bool {
        self.prefix.is_some()
            && self.displacement.is_none()
            && (other.code == 6 || matches!(other.code, 4 | 5) && self.prefix != other.prefix)
    }
}

fn load(dst: &str, src: &str) -> Encoding {
    match (dst, src) {
        ("a", "(bc)") => return Ok(vec![0x0a]),
        ("a", "(de)") => return Ok(vec![0x1a]),
        ("(bc)", "a") => return Ok(vec![0x02]),
        ("(de)", "a") => return Ok(vec![0x12]),
        ("i", "a") => return Ok(vec![0xed, 0x47]),
        ("r", "a") => return Ok(vec![0xed, 0x4f]),
        ("a", "i") => return Ok(vec![0xed, 0x57]),
        ("a", "r") => return Ok(vec![0xed, 0x5f]),
        ("sp", "hl" | "ix" | "iy") => return hl_op(src, 0xf9),
        _ => {}
    }

    let left = Reg::parse(dst)?;
    let right = Reg::parse(src)?;
    if let (Some(d), Some(s)) = (left, right) {
        // 76 is HALT. A half-register prefix replaces *both* H and L,
        // except that indexed loads to/from memory always use plain H/L.
        if (d.code == 6 && s.code == 6) || d.conflicts_with_half(s) || s.conflicts_with_half(d) {
            return Err(format!("incompatible byte operands: {dst},{src}"));
        }
        let operand = if d.prefix.is_some() { d } else { s };
        return Ok(operand.emit(0x40 | d.code << 3 | s.code));
    }

    // Direct memory transfers to/from a register or pair. HL has a
    // dedicated shorter form than the ED pair-load family.
    if let Some((addr, reg, read)) = memory(src).map(|addr| (addr, dst, true)).or_else(|| {
        memory(dst)
            .map(|addr| (addr, src, false))
            .filter(|_| left.is_none())
    }) {
        let direction = if read { 8 } else { 0 };
        let op = match reg {
            "a" => vec![0x32 | direction],
            "hl" | "ix" | "iy" => hl_op(reg, 0x22 | direction)?,
            _ => {
                let rr =
                    pair(reg).ok_or_else(|| format!("invalid memory transfer: {dst},{src}"))?;
                vec![0xed, 0x43 | rr << 4 | direction]
            }
        };
        return word(op, addr);
    }
    if let Some(d) = left {
        let mut result = d.emit(0x06 | d.code << 3);
        result.push(byte(src)?);
        return Ok(result);
    }
    if let Some(rr) = pair(dst) {
        return word(vec![0x01 | rr << 4], src);
    }
    word(hl_op(dst, 0x21)?, src)
}

fn alu(op: &str, src: &str) -> Encoding {
    let code = field(&["add", "adc", "sub", "sbc", "and", "xor", "or", "cp"], op)
        .ok_or_else(|| format!("unknown arithmetic operation: {op}"))?
        << 3;
    match Reg::parse(src)? {
        Some(reg) => Ok(reg.emit(0x80 | code | reg.code)),
        None => Ok(vec![0xc6 | code, byte(src)?]),
    }
}

fn bit_op(code: u8, operand: &str) -> Encoding {
    let reg = Reg::parse(operand)?.ok_or_else(|| format!("invalid bit operand: {operand}"))?;
    match (reg.prefix, reg.displacement) {
        (None, None) => Ok(vec![0xcb, code | reg.code]),
        (Some(prefix), Some(d)) => Ok(vec![prefix, 0xcb, d, code | 6]),
        _ => Err(format!(
            "index half is invalid for a bit operation: {operand}"
        )),
    }
}

fn branch(op: &str, condition: Option<&str>, target: &str, pc: u16) -> Encoding {
    if op == "jp" && condition.is_none() {
        if let Some(reg) = memory(target) {
            return hl_op(reg, 0xe9);
        }
    }
    let cc = condition.map(condition_field).transpose()?;
    let opcode = match (op, cc) {
        ("jp", None) => 0xc3,
        ("jp", Some(c)) => 0xc2 | c,
        ("call", None) => 0xcd,
        ("call", Some(c)) => 0xc4 | c,
        ("jr", None) => 0x18,
        ("jr", Some(c)) if c < 0x20 => 0x20 | c,
        ("djnz", None) => 0x10,
        _ => return Err(format!("invalid condition for {op}")),
    };
    if matches!(op, "jp" | "call") {
        return word(vec![opcode], target);
    }
    let delta = number(target)?.wrapping_sub(pc.wrapping_add(2)) as i16;
    let d = i8::try_from(delta).map_err(|_| format!("relative branch out of range: {target}"))?;
    Ok(vec![opcode, d as u8])
}

fn condition_field(text: &str) -> Result<u8, String> {
    field(&["nz", "z", "nc", "c", "po", "pe", "p", "m"], text)
        .map(|i| i << 3)
        .ok_or_else(|| format!("invalid condition: {text}"))
}

fn fixed(op: &str) -> Encoding {
    let opcode: u16 = match op {
        "nop" => 0x00,
        "rlca" => 0x07,
        "rrca" => 0x0f,
        "rla" => 0x17,
        "rra" => 0x1f,
        "daa" => 0x27,
        "cpl" => 0x2f,
        "scf" => 0x37,
        "ccf" => 0x3f,
        "halt" => 0x76,
        "ret" => 0xc9,
        "exx" => 0xd9,
        "di" => 0xf3,
        "ei" => 0xfb,
        "neg" => 0xed44,
        "retn" => 0xed45,
        "reti" => 0xed4d,
        "rrd" => 0xed67,
        "rld" => 0xed6f,
        "ldi" => 0xeda0,
        "cpi" => 0xeda1,
        "ini" => 0xeda2,
        "outi" => 0xeda3,
        "ldd" => 0xeda8,
        "cpd" => 0xeda9,
        "ind" => 0xedaa,
        "outd" => 0xedab,
        "ldir" => 0xedb0,
        "cpir" => 0xedb1,
        "inir" => 0xedb2,
        "otir" => 0xedb3,
        "lddr" => 0xedb8,
        "cpdr" => 0xedb9,
        "indr" => 0xedba,
        "otdr" => 0xedbb,
        _ => return Err(format!("unknown instruction or missing operands: {op}")),
    };
    let [prefix, code] = opcode.to_be_bytes();
    Ok(if prefix == 0 {
        vec![code]
    } else {
        vec![prefix, code]
    })
}

pub(super) fn encode(text: &str, pc: u16) -> Encoding {
    let Some((op, args)) = text.split_once(' ') else {
        return fixed(text);
    };
    let operands: Vec<_> = args.split(',').collect();
    match (op, operands.as_slice()) {
        ("ld", [dst, src]) => load(dst, src),
        ("ex", ["af", "af'"]) => Ok(vec![0x08]),
        ("ex", ["de", "hl"]) => Ok(vec![0xeb]),
        ("ex", ["(sp)", reg]) => hl_op(reg, 0xe3),
        ("push" | "pop", [reg]) => {
            let base = if op == "push" { 0xc5 } else { 0xc1 };
            match field(&["bc", "de", "hl", "af"], reg) {
                Some(p) => Ok(vec![base | p << 4]),
                None => hl_op(reg, base | 0x20),
            }
        }
        ("inc" | "dec", [operand]) => {
            let dec = u8::from(op == "dec");
            if let Some(r) = Reg::parse(operand)? {
                return Ok(r.emit(0x04 | dec | r.code << 3));
            }
            let base = 0x03 | dec << 3;
            match pair(operand) {
                Some(p) => Ok(vec![base | p << 4]),
                None => hl_op(operand, base | 0x20),
            }
        }
        ("add", [dst @ ("hl" | "ix" | "iy"), src]) => {
            let p = field(&["bc", "de", dst, "sp"], src)
                .ok_or_else(|| format!("invalid register pair: {src}"))?;
            hl_op(dst, 0x09 | p << 4)
        }
        ("adc" | "sbc", ["hl", src]) => {
            let p = pair(src).ok_or_else(|| format!("invalid register pair: {src}"))?;
            let base = if op == "adc" { 0x4a } else { 0x42 };
            Ok(vec![0xed, base | p << 4])
        }
        ("add" | "adc" | "sbc", ["a", src]) | ("sub" | "and" | "xor" | "or" | "cp", [src]) => {
            alu(op, src)
        }
        ("rlc" | "rrc" | "rl" | "rr" | "sla" | "sra" | "srl", [src]) => {
            let shift = field(&["rlc", "rrc", "rl", "rr", "sla", "sra", "", "srl"], op).unwrap();
            bit_op(shift << 3, src)
        }
        ("bit" | "res" | "set", [bit, src]) => {
            let n = number(bit)?;
            if n > 7 {
                return Err(format!("bit number out of range: {n}"));
            }
            let base = match op {
                "bit" => 0x40,
                "res" => 0x80,
                _ => 0xc0,
            };
            bit_op(base | (n as u8) << 3, src)
        }
        ("jp" | "call" | "jr" | "djnz", [target]) => branch(op, None, target, pc),
        ("jp" | "call" | "jr", [cc, target]) => branch(op, Some(cc), target, pc),
        ("ret", [cc]) => Ok(vec![0xc0 | condition_field(cc)?]),
        ("rst", [target]) => {
            let n = byte(target)?;
            if n & !0x38 != 0 {
                return Err(format!("invalid restart address: {target}"));
            }
            Ok(vec![0xc7 | n])
        }
        ("im", [mode]) => Ok(vec![
            0xed,
            match number(mode)? {
                0 => 0x46,
                1 => 0x56,
                2 => 0x5e,
                _ => return Err(format!("invalid interrupt mode: {mode}")),
            },
        ]),
        ("in", [reg, "(c)"]) | ("out", ["(c)", reg]) => {
            let code = field(&REG, reg)
                .filter(|&code| code != 6)
                .ok_or_else(|| format!("invalid port register: {reg}"))?;
            Ok(vec![0xed, 0x40 | code << 3 | u8::from(op == "out")])
        }
        ("in", ["a", port]) | ("out", [port, "a"]) => {
            let port = memory(port).ok_or_else(|| format!("invalid port: {port}"))?;
            Ok(vec![if op == "in" { 0xdb } else { 0xd3 }, byte(port)?])
        }
        _ => Err(format!("unsupported Z80 instruction: {text}")),
    }
}

#[cfg(test)]
mod tests {
    use super::encode;
    use crate::z80_decoder::{decode, decode_index_half};

    #[test]
    fn every_supported_instruction_reassembles() {
        let mut count = 0;
        for prefix in [
            &[][..],
            &[0xcb],
            &[0xed],
            &[0xdd],
            &[0xfd],
            &[0xdd, 0xcb, 0x80],
            &[0xfd, 0xcb, 0x7f],
        ] {
            for op in 0..=255 {
                if (prefix.is_empty() && matches!(op, 0xcb | 0xed | 0xdd | 0xfd))
                    || (matches!(prefix, [0xdd] | [0xfd]) && op == 0xcb)
                {
                    continue;
                }
                let bytes = [prefix, &[op, 0x80, 0xab]].concat();
                let pc = 0x4020;
                if let Some((size, text)) = decode(&bytes, pc).or_else(|| decode_index_half(&bytes))
                {
                    assert_eq!(encode(&text, pc).unwrap(), bytes[..size], "{text}");
                    count += 1;
                }
            }
        }
        assert_eq!(count, 788);
    }

    #[test]
    fn signed_offsets_wrap_only_at_memory_boundaries() {
        for n in -128i16..=127 {
            let operand = format!("(ix{n:+})");
            assert_eq!(
                encode(&format!("ld {operand},0xff"), 0).unwrap(),
                [0xdd, 0x36, n as u8, 0xff]
            );
            assert_eq!(
                encode(&format!("set 7,{operand}"), 0).unwrap(),
                [0xdd, 0xcb, n as u8, 0xfe]
            );
            for pc in [0u16, 0x8000, 0xfffe] {
                let dest = pc.wrapping_add(2).wrapping_add_signed(n);
                assert_eq!(
                    encode(&format!("jr c,${dest:04x}"), pc).unwrap(),
                    [0x38, n as u8]
                );
            }
        }
    }

    #[test]
    fn rejects_overflow_mixed_prefixes_and_illegal_operands() {
        for text in [
            "ld a,256",
            "ld bc,$10000",
            "out ($100),a",
            "ld (ix+128),a",
            "ld a,(iy-129)",
            "ld a,(ix++1)",
            "ld (iy-+5),b",
            "bit 8,(hl)",
            "set 1,ixl",
            "rst 7",
            "rst $40",
            "im 3",
            "jr m,$1000",
            "jr $1082",
            "djnz $0f81",
            "jp (ix+1)",
            "add ix,hl",
            "adc iy,bc",
            "ld (hl),(hl)",
            "ld h,ixh",
            "ld ixl,l",
            "ld iyh,ixl",
            "ld ixh,(ix+3)",
            "ld (iy-1),iyl",
            "ld (hl),ixh",
            "ld a,",
            "ld ,a",
            "nop 1",
            "",
        ] {
            assert!(encode(text, 0x1000).is_err(), "{text}");
        }
    }
}
