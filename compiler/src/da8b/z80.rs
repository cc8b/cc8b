//! Z80 encodings that Pasmo can reproduce byte for byte.

const REG: [&str; 8] = ["b", "c", "d", "e", "h", "l", "(hl)", "a"];
const PAIR: [&str; 4] = ["bc", "de", "hl", "sp"];
const STACK: [&str; 4] = ["bc", "de", "hl", "af"];
const COND: [&str; 8] = ["nz", "z", "nc", "c", "po", "pe", "p", "m"];
const ALU: [&str; 8] = [
    "add a,", "adc a,", "sub ", "sbc a,", "and ", "xor ", "or ", "cp ",
];

type Bytes<'a> = std::iter::Copied<std::slice::Iter<'a, u8>>;

fn word(bytes: &mut Bytes<'_>) -> Option<u16> {
    Some(u16::from_le_bytes([bytes.next()?, bytes.next()?]))
}

/// The middle and low three bits select registers, conditions or operations.
fn fields(op: u8) -> (usize, usize) {
    (usize::from((op >> 3) & 7), usize::from(op & 7))
}

/// Consume operands on a private iterator so a failed decode never commits
/// even the prefix byte. The caller decides how to represent raw bytes.
pub(super) fn decode(bytes: &[u8], pc: u16) -> Option<(usize, String)> {
    let mut input = bytes.iter().copied();
    let op = input.next()?;
    let text = match op {
        0xcb => {
            let sub = input.next()?;
            cb(sub, REG[usize::from(sub & 7)])?
        }
        0xed => extended(&mut input)?,
        0xdd => indexed(&mut input, "ix")?,
        0xfd => indexed(&mut input, "iy")?,
        _ => base(op, &mut input, pc)?,
    };
    Some((bytes.len() - input.len(), text))
}

/// Decode undocumented IX and IY halves only with an explicit opt-in.
/// Memory forms still use ordinary H and L,
/// and prefixes that have no effect must never create an instruction.
pub(super) fn decode_index_half(bytes: &[u8]) -> Option<(usize, String)> {
    let (prefix, rest) = bytes.split_first()?;
    let mut reg = REG;
    let (high, low) = match prefix {
        0xdd => ("ixh", "ixl"),
        0xfd => ("iyh", "iyl"),
        _ => return None,
    };
    reg[4] = high;
    reg[5] = low;
    let op = *rest.first()?;
    let (y, z) = fields(op);
    let text = match op {
        0x24 | 0x2c => format!("inc {}", reg[y]),
        0x25 | 0x2d => format!("dec {}", reg[y]),
        0x26 | 0x2e => return Some((3, format!("ld {},${:02x}", reg[y], rest.get(1)?))),
        0x40..=0x7f if y != 6 && z != 6 && (matches!(y, 4 | 5) || matches!(z, 4 | 5)) => {
            format!("ld {},{}", reg[y], reg[z])
        }
        0x80..=0xbf if matches!(z, 4 | 5) => format!("{}{}", ALU[y], reg[z]),
        _ => return None,
    };
    Some((2, text))
}

fn base(op: u8, bytes: &mut Bytes<'_>, pc: u16) -> Option<String> {
    let (y, z) = fields(op);
    let pair = PAIR[y >> 1];
    Some(match op {
        0x00 => "nop".into(),
        0x08 => "ex af,af'".into(),
        0x10 | 0x18 | 0x20 | 0x28 | 0x30 | 0x38 => {
            let branch = ["djnz ", "jr ", "jr nz,", "jr z,", "jr nc,", "jr c,"][y - 2];
            let target = pc
                .wrapping_add(2)
                .wrapping_add_signed(i16::from(bytes.next()? as i8));
            format!("{branch}${target:04x}")
        }
        0x01 | 0x11 | 0x21 | 0x31 => format!("ld {pair},${:04x}", word(bytes)?),
        0x09 | 0x19 | 0x29 | 0x39 => format!("add hl,{pair}"),
        0x02 | 0x12 => format!("ld ({pair}),a"),
        0x0a | 0x1a => format!("ld a,({pair})"),
        0x22 => format!("ld (${:04x}),hl", word(bytes)?),
        0x2a => format!("ld hl,(${:04x})", word(bytes)?),
        0x32 => format!("ld (${:04x}),a", word(bytes)?),
        0x3a => format!("ld a,(${:04x})", word(bytes)?),
        0x03 | 0x13 | 0x23 | 0x33 => format!("inc {pair}"),
        0x0b | 0x1b | 0x2b | 0x3b => format!("dec {pair}"),
        _ if op < 0x40 => match z {
            4 => format!("inc {}", REG[y]),
            5 => format!("dec {}", REG[y]),
            6 => format!("ld {},${:02x}", REG[y], bytes.next()?),
            7 => ["rlca", "rrca", "rla", "rra", "daa", "cpl", "scf", "ccf"][y].into(),
            _ => return None,
        },
        0x76 => "halt".into(),
        0x40..=0x75 | 0x77..=0x7f => format!("ld {},{}", REG[y], REG[z]),
        0x80..=0xbf => format!("{}{}", ALU[y], REG[z]),
        0xc1 | 0xd1 | 0xe1 | 0xf1 => format!("pop {}", STACK[y >> 1]),
        0xc5 | 0xd5 | 0xe5 | 0xf5 => format!("push {}", STACK[y >> 1]),
        0xc3 => format!("jp ${:04x}", word(bytes)?),
        0xc9 => "ret".into(),
        0xcd => format!("call ${:04x}", word(bytes)?),
        0xd3 => format!("out (${:02x}),a", bytes.next()?),
        0xd9 => "exx".into(),
        0xdb => format!("in a,(${:02x})", bytes.next()?),
        0xe3 => "ex (sp),hl".into(),
        0xe9 => "jp (hl)".into(),
        0xeb => "ex de,hl".into(),
        0xf3 => "di".into(),
        0xf9 => "ld sp,hl".into(),
        0xfb => "ei".into(),
        _ => match z {
            0 => format!("ret {}", COND[y]),
            2 => format!("jp {},${:04x}", COND[y], word(bytes)?),
            4 => format!("call {},${:04x}", COND[y], word(bytes)?),
            6 => format!("{}${:02x}", ALU[y], bytes.next()?),
            7 => format!("rst ${:02x}", op & 0x38),
            _ => return None,
        },
    })
}

fn cb(op: u8, operand: &str) -> Option<String> {
    let (y, _) = fields(op);
    Some(match op {
        0x00..=0x2f => format!("{} {operand}", ["rlc", "rrc", "rl", "rr", "sla", "sra"][y]),
        0x30..=0x37 => return None, // undocumented SLL
        0x38..=0x3f => format!("srl {operand}"),
        0x40..=0x7f => format!("bit {y},{operand}"),
        0x80..=0xbf => format!("res {y},{operand}"),
        _ => format!("set {y},{operand}"),
    })
}

fn extended(bytes: &mut Bytes<'_>) -> Option<String> {
    let op = bytes.next()?;
    let (y, _) = fields(op);
    let pair = PAIR[y >> 1];
    Some(match op {
        0x40 | 0x48 | 0x50 | 0x58 | 0x60 | 0x68 | 0x78 => format!("in {},(c)", REG[y]),
        0x41 | 0x49 | 0x51 | 0x59 | 0x61 | 0x69 | 0x79 => format!("out (c),{}", REG[y]),
        0x42 | 0x52 | 0x62 | 0x72 => format!("sbc hl,{pair}"),
        0x4a | 0x5a | 0x6a | 0x7a => format!("adc hl,{pair}"),
        // Pasmo always uses the shorter unprefixed encodings for HL (ED 63/6B).
        0x43 | 0x53 | 0x73 => format!("ld (${:04x}),{pair}", word(bytes)?),
        0x4b | 0x5b | 0x7b => format!("ld {pair},(${:04x})", word(bytes)?),
        0x44 => "neg".into(),
        0x45 => "retn".into(),
        0x4d => "reti".into(),
        0x46 => "im 0".into(),
        0x56 => "im 1".into(),
        0x5e => "im 2".into(),
        0x47 => "ld i,a".into(),
        0x4f => "ld r,a".into(),
        0x57 => "ld a,i".into(),
        0x5f => "ld a,r".into(),
        0x67 => "rrd".into(),
        0x6f => "rld".into(),
        0xa0..=0xbb if op & 4 == 0 => {
            let block = [
                ["ldi", "cpi", "ini", "outi"],
                ["ldd", "cpd", "ind", "outd"],
                ["ldir", "cpir", "inir", "otir"],
                ["lddr", "cpdr", "indr", "otdr"],
            ];
            block[y - 4][usize::from(op & 3)].into()
        }
        _ => return None,
    })
}

fn indexed(bytes: &mut Bytes<'_>, index: &str) -> Option<String> {
    let op = bytes.next()?;
    let (y, z) = fields(op);
    Some(match op {
        0x09 | 0x19 | 0x29 | 0x39 => {
            let pair = ["bc", "de", index, "sp"][y >> 1];
            format!("add {index},{pair}")
        }
        0x21 => format!("ld {index},${:04x}", word(bytes)?),
        0x22 => format!("ld (${:04x}),{index}", word(bytes)?),
        0x2a => format!("ld {index},(${:04x})", word(bytes)?),
        0x23 => format!("inc {index}"),
        0x2b => format!("dec {index}"),
        0xe1 => format!("pop {index}"),
        0xe3 => format!("ex (sp),{index}"),
        0xe5 => format!("push {index}"),
        0xe9 => format!("jp ({index})"),
        0xf9 => format!("ld sp,{index}"),
        _ => {
            let offset = bytes.next()? as i8;
            let sign = if offset < 0 { '-' } else { '+' };
            let mem = format!("({index}{sign}${:02x})", offset.unsigned_abs());
            match op {
                0x34 => format!("inc {mem}"),
                0x35 => format!("dec {mem}"),
                0x36 => format!("ld {mem},${:02x}", bytes.next()?),
                0x46 | 0x4e | 0x56 | 0x5e | 0x66 | 0x6e | 0x7e => format!("ld {},{mem}", REG[y]),
                0x70..=0x75 | 0x77 => format!("ld {mem},{}", REG[z]),
                0x80..=0xbf if z == 6 => format!("{}{mem}", ALU[y]),
                0xcb => {
                    // DD/FD CB d op. Only the memory-only form is documented.
                    let sub = bytes.next()?;
                    if sub & 7 != 6 {
                        return None;
                    }
                    cb(sub, &mem)?
                }
                _ => return None,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{decode, decode_index_half};
    use std::{env, fs, process};

    #[test]
    fn signed_offsets_and_wrapping_targets() {
        for (pc, bytes, text) in [
            (0, &[0x18, 0xfd][..], "jr $ffff"),
            (0xfffe, &[0x38, 0x7f], "jr c,$007f"),
            (0x4000, &[0x10, 0x80], "djnz $3f82"),
            (0, &[0xdd, 0x36, 0x80, 0xff], "ld (ix-$80),$ff"),
            (0, &[0xfd, 0xcb, 0x7f, 0x7e], "bit 7,(iy+$7f)"),
            (0, &[0xdd, 0xcb, 0, 6], "rlc (ix+$00)"),
        ] {
            assert_eq!(decode(bytes, pc), Some((bytes.len(), text.to_owned())));
        }
    }

    #[test]
    fn rejects_ignored_prefixes_undocumented_forms_and_aliases() {
        for bytes in [
            [0xdd, 0xdd, 0x21, 0],
            [0xdd, 0xfd, 0x21, 0],
            [0xfd, 0x76, 0, 0],
            [0xdd, 0x44, 0, 0],
            [0xfd, 0xed, 0x44, 0],
            [0xcb, 0x36, 0, 0],
            [0xfd, 0xcb, 0, 0x36],
            [0xdd, 0xcb, 0, 0x40],
            [0xed, 0x4c, 0, 0],
            [0xed, 0x63, 0, 0],
            [0xed, 0x6b, 0, 0],
        ] {
            assert_eq!(decode(&bytes, 0), None, "{bytes:02x?}");
        }
    }

    #[test]
    fn all_opcode_forms_round_trip_and_require_all_their_bytes() {
        let mut assembly = String::from("org $4000\n");
        let mut image = Vec::new();
        for (prefix, expected) in [
            (&[][..], 252),
            (&[0xcb], 248),
            (&[0xed], 56),
            (&[0xdd], 39),
            (&[0xfd], 39),
            (&[0xdd, 0xcb, 0x80], 31),
            (&[0xfd, 0xcb, 0x7f], 31),
        ] {
            let mut count = 0;
            for op in 0..=255 {
                if (prefix.is_empty() && matches!(op, 0xcb | 0xed | 0xdd | 0xfd))
                    || (matches!(prefix, [0xdd] | [0xfd]) && op == 0xcb)
                {
                    continue;
                }
                let bytes = [prefix, &[op, 0x80, 0xab]].concat();
                let pc = 0x4000 + image.len() as u16;
                let Some((len, text)) = decode(&bytes, pc) else {
                    continue;
                };
                for end in 0..len {
                    assert_eq!(decode(&bytes[..end], pc), None, "{text} at {end}");
                }
                assembly.push_str(&text);
                assembly.push('\n');
                image.extend_from_slice(&bytes[..len]);
                count += 1;
            }
            assert_eq!(count, expected, "prefix {prefix:02x?}");
        }

        for prefix in [0xdd, 0xfd] {
            let mut count = 0;
            for op in 0..=255 {
                let bytes = [prefix, op, 0xa5];
                if let Some((len, text)) = decode_index_half(&bytes) {
                    assert_eq!(decode(&bytes, 0), None, "{text}");
                    assert_eq!(decode_index_half(&bytes[..len - 1]), None, "{text}");
                    assembly.push_str(&text);
                    assembly.push('\n');
                    image.extend_from_slice(&bytes[..len]);
                    count += 1;
                }
            }
            assert_eq!(count, 46);
        }

        let dir = env::temp_dir().join(format!("da8b-z80-{}", process::id()));
        fs::create_dir(&dir).unwrap();
        let source = dir.join("input.asm");
        let output = dir.join("output.bin");
        fs::write(&source, assembly).unwrap();
        let assembler = env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into());
        let result = process::Command::new(assembler)
            .arg("--bin")
            .arg(source)
            .arg(&output)
            .output();
        let binary = fs::read(output);
        fs::remove_dir_all(dir).unwrap();
        let result = result.unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(binary.unwrap(), image);
    }
}
