//! NMOS encodings only. In particular, the 65C02's BRA, STZ and extra
//! addressing modes must not silently turn a data region into a code path.
use Mode::*;

#[derive(Clone, Copy)]
enum Mode {
    Implied,
    Accumulator,
    Immediate,
    ZeroPage,
    ZeroX,
    ZeroY,
    Absolute,
    AbsX,
    AbsY,
    Indirect,
    IndexedIndirect,
    IndirectIndexed,
    Relative,
}

fn opcode(op: u8) -> Option<(&'static str, Mode)> {
    let row = usize::from(op >> 5);
    let column = (op >> 2) & 7;
    // The main ALU group has one hole: STA immediate.
    if op & 3 == 1 && op != 0x89 {
        let name = ["ora", "and", "eor", "adc", "sta", "lda", "cmp", "sbc"][row];
        let mode = [
            IndexedIndirect,
            ZeroPage,
            Immediate,
            Absolute,
            IndirectIndexed,
            ZeroX,
            AbsY,
            AbsX,
        ];
        return Some((name, mode[usize::from(column)]));
    }
    if op & 0x1f == 0x10 {
        return Some((
            ["bpl", "bmi", "bvc", "bvs", "bcc", "bcs", "bne", "beq"][row],
            Relative,
        ));
    }
    if op & 3 == 2 {
        let name = ["asl", "rol", "lsr", "ror", "stx", "ldx", "dec", "inc"][row];
        let mode = match column {
            0 if op == 0xa2 => Some(Immediate),
            1 => Some(ZeroPage),
            2 if row < 4 => Some(Accumulator),
            3 => Some(Absolute),
            5 if matches!(row, 4 | 5) => Some(ZeroY),
            5 => Some(ZeroX),
            7 if row == 5 => Some(AbsY),
            7 if row != 4 => Some(AbsX),
            _ => None,
        };
        if let Some(mode) = mode {
            return Some((name, mode));
        }
    }
    Some(match op {
        0x00 => ("brk", Implied),
        0x08 => ("php", Implied),
        0x18 => ("clc", Implied),
        0x20 => ("jsr", Absolute),
        0x24 => ("bit", ZeroPage),
        0x28 => ("plp", Implied),
        0x2c => ("bit", Absolute),
        0x38 => ("sec", Implied),
        0x40 => ("rti", Implied),
        0x48 => ("pha", Implied),
        0x4c => ("jmp", Absolute),
        0x58 => ("cli", Implied),
        0x60 => ("rts", Implied),
        0x68 => ("pla", Implied),
        0x6c => ("jmp", Indirect),
        0x78 => ("sei", Implied),
        0x84 => ("sty", ZeroPage),
        0x88 => ("dey", Implied),
        0x8a => ("txa", Implied),
        0x8c => ("sty", Absolute),
        0x94 => ("sty", ZeroX),
        0x98 => ("tya", Implied),
        0x9a => ("txs", Implied),
        0xa0 => ("ldy", Immediate),
        0xa4 => ("ldy", ZeroPage),
        0xa8 => ("tay", Implied),
        0xaa => ("tax", Implied),
        0xac => ("ldy", Absolute),
        0xb4 => ("ldy", ZeroX),
        0xb8 => ("clv", Implied),
        0xba => ("tsx", Implied),
        0xbc => ("ldy", AbsX),
        0xc0 => ("cpy", Immediate),
        0xc4 => ("cpy", ZeroPage),
        0xc8 => ("iny", Implied),
        0xca => ("dex", Implied),
        0xcc => ("cpy", Absolute),
        0xd8 => ("cld", Implied),
        0xe0 => ("cpx", Immediate),
        0xe4 => ("cpx", ZeroPage),
        0xe8 => ("inx", Implied),
        0xea => ("nop", Implied),
        0xec => ("cpx", Absolute),
        0xf8 => ("sed", Implied),
        _ => return None,
    })
}

pub(super) fn decode(bytes: &[u8], pc: u16) -> Option<(usize, String)> {
    let (name, mode) = opcode(*bytes.first()?)?;
    if matches!(mode, Implied) {
        return Some((1, name.into()));
    }
    if matches!(mode, Accumulator) {
        return Some((1, format!("{name} a")));
    }
    let b = *bytes.get(1)?;
    let operand = match mode {
        Immediate => format!("#${b:02x}"),
        ZeroPage => format!("${b:02x}"),
        ZeroX => format!("${b:02x},x"),
        ZeroY => format!("${b:02x},y"),
        IndexedIndirect => format!("(${b:02x},x)"),
        IndirectIndexed => format!("(${b:02x}),y"),
        Relative => format!(
            "${:04x}",
            pc.wrapping_add(2).wrapping_add_signed(i16::from(b as i8))
        ),
        Absolute | AbsX | AbsY | Indirect => {
            let addr = u16::from_le_bytes([b, *bytes.get(2)?]);
            // Force ca65 to keep the long encoding below $0100.
            let width = if addr < 256 && name != "jmp" && name != "jsr" {
                "a:"
            } else {
                ""
            };
            let operand = match mode {
                AbsX => format!("{width}${addr:04x},x"),
                AbsY => format!("{width}${addr:04x},y"),
                Indirect => format!("(${addr:04x})"),
                _ => format!("{width}${addr:04x}"),
            };
            return Some((3, format!("{name} {operand}")));
        }
        Implied | Accumulator => unreachable!(),
    };
    Some((2, format!("{name} {operand}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn documented_space_and_operand_lengths() {
        let mut counts = [0; 4];
        for op in 0..=255 {
            let bytes = [op, 0x80, 0x12];
            if let Some((size, _)) = decode(&bytes, 0) {
                counts[size] += 1;
                for n in 0..size {
                    assert!(decode(&bytes[..n], 0).is_none());
                }
            }
        }
        assert_eq!(counts, [0, 29, 74, 48]);
        assert_eq!(decode(&[0xd0, 0xfd], 0).unwrap().1, "bne $ffff");
        assert_eq!(decode(&[0x6c, 0xff, 0x01], 0).unwrap().1, "jmp ($01ff)");
        assert!(decode(&[0x80, 0x00], 0).is_none());
    }
}
