//! Encode the Motorola MC6809 dialect printed by da8b.
//! Every decoded MC6809 instruction reassembles to its exact byte sequence.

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

fn parse_u8_or_i8(s: &str) -> Result<u8, String> {
    let v = parse_signed(s)?;
    if s.starts_with('-') {
        if (-128..=127).contains(&v) {
            Ok(v as i8 as u8)
        } else {
            Err(format!("8-bit value out of range '{s}'"))
        }
    } else if (0..=255).contains(&v) {
        Ok(v as u8)
    } else {
        Err(format!("8-bit value out of range '{s}'"))
    }
}

fn parse_i8(s: &str) -> Result<i8, String> {
    let v = parse_signed(s)?;
    if (-128..=127).contains(&v) {
        Ok(v as i8)
    } else {
        Err(format!("8-bit displacement out of range '{s}'"))
    }
}

fn parse_u16_or_i16(s: &str) -> Result<u16, String> {
    let v = parse_signed(s)?;
    if s.starts_with('-') {
        if (-32768..=32767).contains(&v) {
            Ok(v as i16 as u16)
        } else {
            Err(format!("16-bit value out of range '{s}'"))
        }
    } else if (0..=65535).contains(&v) {
        Ok(v as u16)
    } else {
        Err(format!("16-bit value out of range '{s}'"))
    }
}

fn reg_code(name: &str) -> Option<u8> {
    Some(match name {
        "d" => 0x0,
        "x" => 0x1,
        "y" => 0x2,
        "u" => 0x3,
        "s" => 0x4,
        "pc" => 0x5,
        "a" => 0x8,
        "b" => 0x9,
        "cc" => 0xa,
        "dp" => 0xb,
        _ => return None,
    })
}

fn encode_reg_pair(operand: &str) -> Result<u8, String> {
    let (lhs, rhs) = operand
        .split_once(',')
        .ok_or_else(|| format!("expected register pair '{operand}'"))?;
    let r1 = reg_code(lhs).ok_or_else(|| format!("unknown 6809 register '{lhs}'"))?;
    let r2 = reg_code(rhs).ok_or_else(|| format!("unknown 6809 register '{rhs}'"))?;
    if (r1 < 8) != (r2 < 8) {
        return Err(format!("mismatched register sizes in '{operand}'"));
    }
    Ok((r1 << 4) | r2)
}

fn encode_stack_mask(operand: &str, user_stack: bool) -> Result<u8, String> {
    if let Some(imm) = operand.strip_prefix('#') {
        return parse_u8_or_i8(imm);
    }
    let mut mask = 0u8;
    for item in operand.split(',') {
        let bits = match item {
            "cc" => 0x01,
            "a" => 0x02,
            "b" => 0x04,
            "d" => 0x06,
            "dp" => 0x08,
            "x" => 0x10,
            "y" => 0x20,
            "u" if !user_stack => 0x40,
            "s" if user_stack => 0x40,
            "pc" => 0x80,
            _ => return Err(format!("invalid stack register '{item}' in '{operand}'")),
        };
        if (mask & bits) != 0 {
            return Err(format!("duplicate stack register '{item}' in '{operand}'"));
        }
        mask |= bits;
    }
    Ok(mask)
}

fn idx_reg(s: &str) -> Option<u8> {
    Some(match s {
        "x" => 0,
        "y" => 1,
        "u" => 2,
        "s" => 3,
        _ => return None,
    })
}

/// Encode an MC6809 indexed operand. `op_len` is the number of opcode/prefix bytes
/// preceding the postbyte (1 for Page 1, 2 for Page 2/3) and `pc` is the address
/// of the first opcode byte.
fn encode_indexed(operand: &str, op_len: usize, pc: u16) -> Result<Vec<u8>, String> {
    let (ind, body) = if let Some(inner) = operand.strip_prefix('[') {
        let inner = inner
            .strip_suffix(']')
            .ok_or_else(|| format!("unclosed indirect operand '{operand}'"))?;
        (true, inner)
    } else {
        (false, operand)
    };
    let ind_bit = if ind { 0x10u8 } else { 0u8 };

    // Extended indirect [$hhhh] has no comma.
    if ind && !body.contains(',') {
        let body = body.strip_prefix('>').unwrap_or(body);
        let addr = parse_u16_or_i16(body)?;
        let [hi, lo] = addr.to_be_bytes();
        return Ok(vec![0x9f, hi, lo]);
    }

    let (lhs, rhs) = body
        .split_once(',')
        .ok_or_else(|| format!("invalid 6809 indexed operand '{operand}'"))?;

    // PC-relative: <addr,pcr or >addr,pcr or addr,pcr (also accepts ,pc)
    if matches!(rhs, "pcr" | "pc") {
        if let Some(rest) = lhs.strip_prefix('<') {
            let target = parse_u16_or_i16(rest)?;
            let next_pc = pc.wrapping_add((op_len + 2) as u16);
            let delta = target.wrapping_sub(next_pc) as i16;
            let rel8 =
                i8::try_from(delta).map_err(|_| format!("8-bit pcr out of range '{operand}'"))?;
            return Ok(vec![0x8c | ind_bit, rel8 as u8]);
        }
        let rest = lhs.strip_prefix('>').unwrap_or(lhs);
        let target = parse_u16_or_i16(rest)?;
        let next_pc = pc.wrapping_add((op_len + 3) as u16);
        let delta = target.wrapping_sub(next_pc) as i16;
        let [hi, lo] = delta.to_be_bytes();
        return Ok(vec![0x8d | ind_bit, hi, lo]);
    }

    // Auto-increment / auto-decrement when lhs is empty
    if lhs.is_empty() {
        if let Some(reg) = rhs.strip_suffix("++") {
            let rr = idx_reg(reg).ok_or_else(|| format!("invalid index register '{rhs}'"))?;
            return Ok(vec![0x81 | (rr << 5) | ind_bit]);
        }
        if let Some(reg) = rhs.strip_suffix('+') {
            if ind {
                return Err(format!(
                    "indirect post-increment by 1 is invalid '{operand}'"
                ));
            }
            let rr = idx_reg(reg).ok_or_else(|| format!("invalid index register '{rhs}'"))?;
            return Ok(vec![0x80 | (rr << 5)]);
        }
        if let Some(reg) = rhs.strip_prefix("--") {
            let rr = idx_reg(reg).ok_or_else(|| format!("invalid index register '{rhs}'"))?;
            return Ok(vec![0x83 | (rr << 5) | ind_bit]);
        }
        if let Some(reg) = rhs.strip_prefix('-') {
            if ind {
                return Err(format!(
                    "indirect pre-decrement by 1 is invalid '{operand}'"
                ));
            }
            let rr = idx_reg(reg).ok_or_else(|| format!("invalid index register '{rhs}'"))?;
            return Ok(vec![0x82 | (rr << 5)]);
        }
        let rr = idx_reg(rhs).ok_or_else(|| format!("invalid index register '{rhs}'"))?;
        return Ok(vec![0x84 | (rr << 5) | ind_bit]);
    }

    let rr = idx_reg(rhs).ok_or_else(|| format!("invalid index register '{rhs}'"))?;
    let rbits = rr << 5;

    // Accumulator offsets
    match lhs {
        "a" => return Ok(vec![0x86 | rbits | ind_bit]),
        "b" => return Ok(vec![0x85 | rbits | ind_bit]),
        "d" => return Ok(vec![0x8b | rbits | ind_bit]),
        _ => {}
    }

    // Forced 8-bit or 16-bit constant offset
    if let Some(rest) = lhs.strip_prefix('<') {
        let off = parse_i8(rest)?;
        return Ok(vec![0x88 | rbits | ind_bit, off as u8]);
    }
    if let Some(rest) = lhs.strip_prefix('>') {
        let off = parse_u16_or_i16(rest)?;
        let [hi, lo] = off.to_be_bytes();
        return Ok(vec![0x89 | rbits | ind_bit, hi, lo]);
    }

    // Unprefixed constant offset: 5-bit when non-indirect and in -16..=15, else 8-bit or 16-bit
    let val = parse_signed(lhs)?;
    if !ind && (-16..=15).contains(&val) {
        return Ok(vec![rbits | ((val as i8 as u8) & 0x1f)]);
    }
    if (-128..=127).contains(&val) {
        return Ok(vec![0x88 | rbits | ind_bit, val as i8 as u8]);
    }
    let off = parse_u16_or_i16(lhs)?;
    let [hi, lo] = off.to_be_bytes();
    Ok(vec![0x89 | rbits | ind_bit, hi, lo])
}

fn inherent(text: &str) -> Option<&'static [u8]> {
    Some(match text {
        "nop" => &[0x12],
        "sync" => &[0x13],
        "daa" => &[0x19],
        "sex" => &[0x1d],
        "rts" => &[0x39],
        "abx" => &[0x3a],
        "rti" => &[0x3b],
        "mul" => &[0x3d],
        "swi" => &[0x3f],
        "swi2" => &[0x10, 0x3f],
        "swi3" => &[0x11, 0x3f],
        "nega" => &[0x40],
        "coma" => &[0x43],
        "lsra" => &[0x44],
        "rora" => &[0x46],
        "asra" => &[0x47],
        "lsla" | "asla" => &[0x48],
        "rola" => &[0x49],
        "deca" => &[0x4a],
        "inca" => &[0x4c],
        "tsta" => &[0x4d],
        "clra" => &[0x4f],
        "negb" => &[0x50],
        "comb" => &[0x53],
        "lsrb" => &[0x54],
        "rorb" => &[0x56],
        "asrb" => &[0x57],
        "lslb" | "aslb" => &[0x58],
        "rolb" => &[0x59],
        "decb" => &[0x5a],
        "incb" => &[0x5c],
        "tstb" => &[0x5d],
        "clrb" => &[0x5f],
        _ => return None,
    })
}

fn short_branch(op: &str) -> Option<u8> {
    Some(match op {
        "bra" => 0x20,
        "brn" => 0x21,
        "bhi" => 0x22,
        "bls" => 0x23,
        "bcc" | "bhs" => 0x24,
        "bcs" | "blo" => 0x25,
        "bne" => 0x26,
        "beq" => 0x27,
        "bvc" => 0x28,
        "bvs" => 0x29,
        "bpl" => 0x2a,
        "bmi" => 0x2b,
        "bge" => 0x2c,
        "blt" => 0x2d,
        "bgt" => 0x2e,
        "ble" => 0x2f,
        "bsr" => 0x8d,
        _ => return None,
    })
}

fn long_branch(op: &str) -> Option<&'static [u8]> {
    Some(match op {
        "lbra" => &[0x16],
        "lbsr" => &[0x17],
        "lbrn" => &[0x10, 0x21],
        "lbhi" => &[0x10, 0x22],
        "lbls" => &[0x10, 0x23],
        "lbcc" | "lbhs" => &[0x10, 0x24],
        "lbcs" | "lblo" => &[0x10, 0x25],
        "lbne" => &[0x10, 0x26],
        "lbeq" => &[0x10, 0x27],
        "lbvc" => &[0x10, 0x28],
        "lbvs" => &[0x10, 0x29],
        "lbpl" => &[0x10, 0x2a],
        "lbmi" => &[0x10, 0x2b],
        "lbge" => &[0x10, 0x2c],
        "lblt" => &[0x10, 0x2d],
        "lbgt" => &[0x10, 0x2e],
        "lble" => &[0x10, 0x2f],
        _ => return None,
    })
}

fn rmw_low(op: &str) -> Option<u8> {
    Some(match op {
        "neg" => 0x0,
        "com" => 0x3,
        "lsr" => 0x4,
        "ror" => 0x6,
        "asr" => 0x7,
        "lsl" | "asl" => 0x8,
        "rol" => 0x9,
        "dec" => 0xa,
        "inc" => 0xc,
        "tst" => 0xd,
        "jmp" => 0xe,
        "clr" => 0xf,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
struct AluSpec {
    prefix: Option<u8>,
    base: u8, // immediate base ($8x or $Cx), with direct=+$10, indexed=+$20, extended=+$30
    is_16: bool,
    allow_imm: bool,
}

fn alu_spec(op: &str) -> Option<AluSpec> {
    let p1 = |base, is_16, allow_imm| AluSpec {
        prefix: None,
        base,
        is_16,
        allow_imm,
    };
    let p2 = |base, is_16, allow_imm| AluSpec {
        prefix: Some(0x10),
        base,
        is_16,
        allow_imm,
    };
    let p3 = |base, is_16, allow_imm| AluSpec {
        prefix: Some(0x11),
        base,
        is_16,
        allow_imm,
    };
    Some(match op {
        "suba" => p1(0x80, false, true),
        "cmpa" => p1(0x81, false, true),
        "sbca" => p1(0x82, false, true),
        "subd" => p1(0x83, true, true),
        "anda" => p1(0x84, false, true),
        "bita" => p1(0x85, false, true),
        "lda" => p1(0x86, false, true),
        "sta" => p1(0x87, false, false),
        "eora" => p1(0x88, false, true),
        "adca" => p1(0x89, false, true),
        "ora" => p1(0x8a, false, true),
        "adda" => p1(0x8b, false, true),
        "cmpx" => p1(0x8c, true, true),
        "jsr" => p1(0x8d, false, false),
        "ldx" => p1(0x8e, true, true),
        "stx" => p1(0x8f, true, false),
        "subb" => p1(0xc0, false, true),
        "cmpb" => p1(0xc1, false, true),
        "sbcb" => p1(0xc2, false, true),
        "addd" => p1(0xc3, true, true),
        "andb" => p1(0xc4, false, true),
        "bitb" => p1(0xc5, false, true),
        "ldb" => p1(0xc6, false, true),
        "stb" => p1(0xc7, false, false),
        "eorb" => p1(0xc8, false, true),
        "adcb" => p1(0xc9, false, true),
        "orb" => p1(0xca, false, true),
        "addb" => p1(0xcb, false, true),
        "ldd" => p1(0xcc, true, true),
        "std" => p1(0xcd, true, false),
        "ldu" => p1(0xce, true, true),
        "stu" => p1(0xcf, true, false),
        "cmpd" => p2(0x83, true, true),
        "cmpy" => p2(0x8c, true, true),
        "ldy" => p2(0x8e, true, true),
        "sty" => p2(0x8f, true, false),
        "lds" => p2(0xce, true, true),
        "sts" => p2(0xcf, true, false),
        "cmpu" => p3(0x83, true, true),
        "cmps" => p3(0x8c, true, true),
        _ => return None,
    })
}

fn is_indexed_operand(operand: &str) -> bool {
    operand.starts_with('[') || operand.contains(',')
}

pub(super) fn encode(text: &str, pc: u16) -> Result<Vec<u8>, String> {
    if let Some(bytes) = inherent(text) {
        return Ok(bytes.to_vec());
    }
    let invalid = || format!("invalid MC6809 instruction or addressing mode: {text}");
    let (op, operand) = text.split_once(' ').ok_or_else(invalid)?;

    if let Some(byte) = short_branch(op) {
        let target = parse_u16_or_i16(operand)?;
        let delta = target.wrapping_sub(pc.wrapping_add(2)) as i16;
        let rel = i8::try_from(delta).map_err(|_| format!("branch out of range: {text}"))?;
        return Ok(vec![byte, rel as u8]);
    }

    if let Some(hdr) = long_branch(op) {
        let target = parse_u16_or_i16(operand)?;
        let next = pc.wrapping_add((hdr.len() + 2) as u16);
        let delta = target.wrapping_sub(next) as i16;
        let [hi, lo] = delta.to_be_bytes();
        let mut out = hdr.to_vec();
        out.extend([hi, lo]);
        return Ok(out);
    }

    match op {
        "orcc" => {
            let imm = operand.strip_prefix('#').ok_or_else(invalid)?;
            return Ok(vec![0x1a, parse_u8_or_i8(imm)?]);
        }
        "andcc" => {
            let imm = operand.strip_prefix('#').ok_or_else(invalid)?;
            return Ok(vec![0x1c, parse_u8_or_i8(imm)?]);
        }
        "cwai" => {
            let imm = operand.strip_prefix('#').ok_or_else(invalid)?;
            return Ok(vec![0x3c, parse_u8_or_i8(imm)?]);
        }
        "exg" => return Ok(vec![0x1e, encode_reg_pair(operand)?]),
        "tfr" => return Ok(vec![0x1f, encode_reg_pair(operand)?]),
        "pshs" => return Ok(vec![0x34, encode_stack_mask(operand, false)?]),
        "puls" => return Ok(vec![0x35, encode_stack_mask(operand, false)?]),
        "pshu" => return Ok(vec![0x36, encode_stack_mask(operand, true)?]),
        "pulu" => return Ok(vec![0x37, encode_stack_mask(operand, true)?]),
        "leax" | "leay" | "leau" | "leas" => {
            let opcode = match op {
                "leax" => 0x30,
                "leay" => 0x31,
                "leau" => 0x32,
                _ => 0x33,
            };
            if !is_indexed_operand(operand) {
                return Err(invalid());
            }
            let mut out = vec![opcode];
            out.extend(encode_indexed(operand, 1, pc)?);
            return Ok(out);
        }
        _ => {}
    }

    if let Some(low) = rmw_low(op) {
        if operand.starts_with('#') {
            return Err(invalid());
        }
        if is_indexed_operand(operand) {
            let mut out = vec![0x60 | low];
            out.extend(encode_indexed(operand, 1, pc)?);
            return Ok(out);
        }
        if let Some(dir) = operand.strip_prefix('<') {
            return Ok(vec![low, parse_u8_or_i8(dir)?]);
        }
        let ext = operand.strip_prefix('>').unwrap_or(operand);
        let [hi, lo] = parse_u16_or_i16(ext)?.to_be_bytes();
        return Ok(vec![0x70 | low, hi, lo]);
    }

    if let Some(spec) = alu_spec(op) {
        let push_op = |mode_delta: u8| -> Vec<u8> {
            let mut v = Vec::with_capacity(5);
            if let Some(p) = spec.prefix {
                v.push(p);
            }
            v.push(spec.base + mode_delta);
            v
        };
        if let Some(imm) = operand.strip_prefix('#') {
            if !spec.allow_imm {
                return Err(invalid());
            }
            let mut out = push_op(0);
            if spec.is_16 {
                let [hi, lo] = parse_u16_or_i16(imm)?.to_be_bytes();
                out.extend([hi, lo]);
            } else {
                out.push(parse_u8_or_i8(imm)?);
            }
            return Ok(out);
        }
        if is_indexed_operand(operand) {
            let mut out = push_op(0x20);
            let op_len = out.len();
            out.extend(encode_indexed(operand, op_len, pc)?);
            return Ok(out);
        }
        if let Some(dir) = operand.strip_prefix('<') {
            let mut out = push_op(0x10);
            out.push(parse_u8_or_i8(dir)?);
            return Ok(out);
        }
        let ext = operand.strip_prefix('>').unwrap_or(operand);
        let [hi, lo] = parse_u16_or_i16(ext)?.to_be_bytes();
        let mut out = push_op(0x30);
        out.extend([hi, lo]);
        return Ok(out);
    }

    Err(invalid())
}

#[cfg(test)]
mod tests {
    use super::encode;
    use crate::mc6809_decoder::decode;

    #[test]
    fn every_documented_page_and_postbyte_round_trips_across_address_boundaries() {
        for pc in [0x0000u16, 0x7fff, 0xfffb] {
            let mut count = 0usize;
            // Page 1 opcodes and all 256 possible postbytes
            for op in 0..=255u8 {
                if matches!(op, 0x10 | 0x11) {
                    continue;
                }
                for pb in 0..=255u8 {
                    let bytes = [op, pb, 0x80, 0x42, 0xfe];
                    if let Some((len, text)) = decode(&bytes, pc) {
                        assert_eq!(
                            encode(&text, pc).unwrap(),
                            &bytes[..len],
                            "p1 op={op:02x} pb={pb:02x} pc={pc:04x} text={text}"
                        );
                        count += 1;
                    }
                }
            }
            // Page 2 ($10 xx) and Page 3 ($11 xx) with all 256 postbytes
            for prefix in [0x10u8, 0x11] {
                for op2 in 0..=255u8 {
                    for pb in 0..=255u8 {
                        let bytes = [prefix, op2, pb, 0x7f, 0xff];
                        if let Some((len, text)) = decode(&bytes, pc) {
                            assert_eq!(
                                encode(&text, pc).unwrap(),
                                &bytes[..len],
                                "prefix={prefix:02x} op2={op2:02x} pb={pb:02x} pc={pc:04x} text={text}"
                            );
                            count += 1;
                        }
                    }
                }
            }
            assert!(count > 40_000);
        }
    }
}
