//! Documented NMOS 6502 encodings for the ca65 syntax emitted by da8b.
use super::number;

fn inherent(text: &str) -> Option<u8> {
    Some(match text {
        "brk" => 0x00,
        "php" => 0x08,
        "asl" | "asl a" => 0x0a,
        "clc" => 0x18,
        "plp" => 0x28,
        "rol" | "rol a" => 0x2a,
        "sec" => 0x38,
        "rti" => 0x40,
        "pha" => 0x48,
        "lsr" | "lsr a" => 0x4a,
        "cli" => 0x58,
        "rts" => 0x60,
        "pla" => 0x68,
        "ror" | "ror a" => 0x6a,
        "sei" => 0x78,
        "dey" => 0x88,
        "txa" => 0x8a,
        "tya" => 0x98,
        "txs" => 0x9a,
        "tay" => 0xa8,
        "tax" => 0xaa,
        "clv" => 0xb8,
        "tsx" => 0xba,
        "iny" => 0xc8,
        "dex" => 0xca,
        "cld" => 0xd8,
        "inx" => 0xe8,
        "nop" => 0xea,
        "sed" => 0xf8,
        _ => return None,
    })
}

fn branch(op: &str) -> Option<u8> {
    Some(match op {
        "bpl" => 0x10,
        "bmi" => 0x30,
        "bvc" => 0x50,
        "bvs" => 0x70,
        "bcc" => 0x90,
        "bcs" => 0xb0,
        "bne" => 0xd0,
        "beq" => 0xf0,
        _ => return None,
    })
}

enum Mode {
    Immediate,
    Zero,
    ZeroX,
    ZeroY,
    Absolute,
    AbsoluteX,
    AbsoluteY,
    IndirectX,
    IndirectY,
}

// Each row follows Mode order. $ff is unused on the documented NMOS part.
fn opcode(op: &str, mode: Mode) -> Option<u8> {
    const X: u8 = 0xff;
    #[rustfmt::skip]
    let row = match op {
        //        imm   zp    zp,x  zp,y  abs   abs,x abs,y (z,x) (z),y
        "adc" => [0x69, 0x65, 0x75, X,    0x6d, 0x7d, 0x79, 0x61, 0x71],
        "and" => [0x29, 0x25, 0x35, X,    0x2d, 0x3d, 0x39, 0x21, 0x31],
        "asl" => [X,    0x06, 0x16, X,    0x0e, 0x1e, X,    X,    X   ],
        "bit" => [X,    0x24, X,    X,    0x2c, X,    X,    X,    X   ],
        "cmp" => [0xc9, 0xc5, 0xd5, X,    0xcd, 0xdd, 0xd9, 0xc1, 0xd1],
        "cpx" => [0xe0, 0xe4, X,    X,    0xec, X,    X,    X,    X   ],
        "cpy" => [0xc0, 0xc4, X,    X,    0xcc, X,    X,    X,    X   ],
        "dec" => [X,    0xc6, 0xd6, X,    0xce, 0xde, X,    X,    X   ],
        "eor" => [0x49, 0x45, 0x55, X,    0x4d, 0x5d, 0x59, 0x41, 0x51],
        "inc" => [X,    0xe6, 0xf6, X,    0xee, 0xfe, X,    X,    X   ],
        "jmp" => [X,    X,    X,    X,    0x4c, X,    X,    X,    X   ],
        "jsr" => [X,    X,    X,    X,    0x20, X,    X,    X,    X   ],
        "lda" => [0xa9, 0xa5, 0xb5, X,    0xad, 0xbd, 0xb9, 0xa1, 0xb1],
        "ldx" => [0xa2, 0xa6, X,    0xb6, 0xae, X,    0xbe, X,    X   ],
        "ldy" => [0xa0, 0xa4, 0xb4, X,    0xac, 0xbc, X,    X,    X   ],
        "lsr" => [X,    0x46, 0x56, X,    0x4e, 0x5e, X,    X,    X   ],
        "ora" => [0x09, 0x05, 0x15, X,    0x0d, 0x1d, 0x19, 0x01, 0x11],
        "rol" => [X,    0x26, 0x36, X,    0x2e, 0x3e, X,    X,    X   ],
        "ror" => [X,    0x66, 0x76, X,    0x6e, 0x7e, X,    X,    X   ],
        "sbc" => [0xe9, 0xe5, 0xf5, X,    0xed, 0xfd, 0xf9, 0xe1, 0xf1],
        "sta" => [X,    0x85, 0x95, X,    0x8d, 0x9d, 0x99, 0x81, 0x91],
        "stx" => [X,    0x86, X,    0x96, 0x8e, X,    X,    X,    X   ],
        "sty" => [X,    0x84, 0x94, X,    0x8c, X,    X,    X,    X   ],
        _ => return None,
    };
    let byte = row[mode as usize];
    (byte != X).then_some(byte)
}

pub(super) fn encode(text: &str, pc: u16) -> Result<Vec<u8>, String> {
    use Mode::*;
    if let Some(op) = inherent(text) {
        return Ok(vec![op]);
    }
    let invalid = || format!("invalid NMOS 6502 instruction or addressing mode: {text}");
    let (op, operand) = text.split_once(' ').ok_or_else(invalid)?;
    if let Some(byte) = branch(op) {
        // Branches count from the following instruction, even across $ffff.
        let delta = number(operand)?.wrapping_sub(pc.wrapping_add(2)) as i16;
        let rel = i8::try_from(delta).map_err(|_| format!("branch out of range: {text}"))?;
        return Ok(vec![byte, rel as u8]);
    }
    let short = |mode, value| {
        let byte = opcode(op, mode).ok_or_else(invalid)?;
        let arg = u8::try_from(number(value)?).map_err(|_| format!("byte out of range: {text}"))?;
        Ok(vec![byte, arg])
    };
    if let Some(value) = operand.strip_prefix('#') {
        return short(Immediate, value);
    }
    if let Some(inner) = operand.strip_prefix('(') {
        if let Some(value) = inner.strip_suffix(",x)") {
            return short(IndirectX, value);
        }
        if let Some(value) = inner.strip_suffix("),y") {
            return short(IndirectY, value);
        }
        if op != "jmp" {
            return Err(invalid());
        }
        let [low, high] = number(inner.strip_suffix(')').ok_or_else(invalid)?)?.to_le_bytes();
        return Ok(vec![0x6c, low, high]);
    }
    let (value, zero, absolute) = if let Some(value) = operand.strip_suffix(",x") {
        (value, ZeroX, AbsoluteX)
    } else if let Some(value) = operand.strip_suffix(",y") {
        (value, ZeroY, AbsoluteY)
    } else {
        (operand, Zero, Absolute)
    };
    // The resolver spells symbols as $hhhh in both passes. Preserve that
    // width even for labels below $0100. da8b spells zero-page accesses $hh.
    let forced = value.strip_prefix("a:");
    let wide = forced.is_some() || (value.starts_with('$') && value.len() == 5);
    let [low, high] = number(forced.unwrap_or(value))?.to_le_bytes();
    if !wide && high == 0 {
        if let Some(byte) = opcode(op, zero) {
            return Ok(vec![byte, low]);
        }
    }
    Ok(vec![opcode(op, absolute).ok_or_else(invalid)?, low, high])
}

#[cfg(test)]
mod tests {
    use super::encode;
    use crate::mos_decoder::decode;

    #[test]
    fn every_documented_encoding_round_trips_at_both_address_boundaries() {
        for (pc, low, high) in [(0, 0x80, 0), (0x8000, 0x7f, 0x12), (0xfffe, 0xff, 0xff)] {
            let mut total = 0;
            for opcode in 0..=255 {
                let bytes = [opcode, low, high];
                if let Some((len, text)) = decode(&bytes, pc) {
                    assert_eq!(encode(&text, pc).unwrap(), bytes[..len], "{text}");
                    total += 1;
                }
            }
            assert_eq!(total, 151);
        }
    }

    #[test]
    fn widths_and_index_registers_choose_the_documented_mode() {
        for (source, bytes) in [
            ("asl", &[0x0a][..]),
            ("lda #255", &[0xa9, 0xff]),
            ("lda 0x20", &[0xa5, 0x20]),
            ("lda $0020", &[0xad, 0x20, 0]),
            ("lda a:$20", &[0xad, 0x20, 0]),
            ("lda $20,y", &[0xb9, 0x20, 0]),
            ("ldx $20,y", &[0xb6, 0x20]),
            ("ldx a:$20,y", &[0xbe, 0x20, 0]),
            ("sta ($fe,x)", &[0x81, 0xfe]),
            ("sta ($fe),y", &[0x91, 0xfe]),
            ("jmp ($ff)", &[0x6c, 0xff, 0]),
            ("jsr $00", &[0x20, 0, 0]),
        ] {
            assert_eq!(encode(source, 0).unwrap(), bytes, "{source}");
        }
    }

    #[test]
    fn branches_use_signed_offsets_modulo_the_address_space() {
        assert_eq!(encode("bne $ffff", 0).unwrap(), [0xd0, 0xfd]);
        assert_eq!(encode("beq $0000", 0xfffe).unwrap(), [0xf0, 0]);
        assert_eq!(encode("bcc $4081", 0x4000).unwrap(), [0x90, 0x7f]);
        assert_eq!(encode("bcs $3f82", 0x4000).unwrap(), [0xb0, 0x80]);
        for source in ["bcc $4082", "bcs $3f81"] {
            assert!(encode(source, 0x4000).is_err());
        }
    }

    #[test]
    fn rejects_unsupported_modes_and_truncation() {
        for text in [
            "lda",
            "lda #256",
            "lda ($100,x)",
            "lda ($100),y",
            "sta #1",
            "stx a:$20,y",
            "sty $100,x",
            "bit #1",
            "jmp ($1234,x)",
            "lda ($20)",
            "stz $20",
            "bra $10",
            "inc a",
            "brk $01",
            "rts a",
        ] {
            assert!(encode(text, 0).is_err(), "{text}");
        }
    }
}
