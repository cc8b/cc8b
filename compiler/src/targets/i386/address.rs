//! ModR/M addressing, with the optional SIB when address size is 32 bits.
use super::*;

const PAIRS: [&str; 8] = ["bx+si", "bx+di", "bp+si", "bp+di", "si", "di", "bp", "bx"];

/// The caller fills ModR/M bits 3..5. Displacements are little-endian.
/// A bare absolute offset also works with A0..A3 (which have no ModR/M).
pub(super) struct Memory {
    pub segment: Option<u8>,
    pub address_size: u8,
    pub mod_rm: u8,
    pub suffix: Vec<u8>,
    pub absolute: bool,
}

impl Memory {
    pub fn parse(mut s: &str, address_override: bool) -> Option<Self> {
        let mut segment = None;
        // Accept both ds:[si] and [ds:si]. Segment bytes are prefixes.
        if let Some((left, right)) = s.split_once(':') {
            if !left.contains('[') {
                segment = Some(segment_code(left)?);
                s = right;
            }
        }
        let inner = s.strip_prefix('[')?.strip_suffix(']')?;
        let inner = if let Some((left, right)) = inner.split_once(':') {
            if segment.is_some() {
                return None;
            }
            segment = Some(segment_code(left)?);
            right
        } else {
            inner
        };

        // Inside brackets a width hint selects the displacement field,
        // independent of the size of the data transferred by the instruction.
        let (disp_width, mut rest) = strip_width(inner);
        let mut displacement = 0i64;
        let mut bases = Vec::new();
        let mut scaled = None;
        let mut address_size = address_override.then_some(DWORD);
        if rest.is_empty() {
            return None;
        }
        while !rest.is_empty() {
            let negative = rest.starts_with('-');
            if rest.starts_with(['+', '-']) {
                rest = &rest[1..];
            }
            let end = rest.find(['+', '-']).unwrap_or(rest.len());
            let (term, tail) = rest.split_at(end);
            rest = tail;
            if let Some(n) = literal(term) {
                displacement = displacement.checked_add(if negative { -n } else { n })?;
                continue;
            }
            if negative {
                return None;
            }
            let (name, scale) = if let Some((name, scale)) = term.split_once('*') {
                (
                    name,
                    Some(match scale {
                        "1" => 0,
                        "2" => 1,
                        "4" => 2,
                        "8" => 3,
                        _ => return None,
                    }),
                )
            } else {
                (term, None)
            };
            let w = if REG32.contains(&name) {
                DWORD
            } else if REG16.contains(&name) {
                WORD
            } else {
                return None;
            };
            if address_size.replace(w).is_some_and(|prev| prev != w) {
                return None;
            }
            if let Some(shift) = scale {
                let index = reg32(name)?;
                if index == 4 || scaled.replace((index, shift)).is_some() {
                    return None;
                }
            } else {
                bases.push(name);
                if bases.len() > 2 {
                    return None;
                }
            }
        }
        let size = address_size.unwrap_or(if disp_width == Some(DWORD) {
            DWORD
        } else {
            WORD
        });
        if !fits(displacement, size) {
            return None;
        }
        let absolute = bases.is_empty() && scaled.is_none();
        let mut suffix = Vec::new();
        let (rm, no_base, implicit_zero) = if size == WORD {
            if absolute {
                (6, true, false)
            } else {
                bases.sort_unstable_by_key(|r| matches!(*r, "si" | "di"));
                let pair = bases.join("+");
                let code = PAIRS.iter().position(|p| *p == pair)? as u8;
                (code, false, code == 6)
            }
        } else if absolute {
            (5, true, false)
        } else {
            if bases.len() == 2 {
                if scaled.is_some() {
                    return None;
                }
                if bases[1] == "esp" {
                    bases.swap(0, 1);
                }
                let index = reg32(bases[1])?;
                if index == 4 {
                    return None;
                }
                scaled = Some((index, 0));
            }
            let base = if bases.is_empty() {
                5
            } else {
                reg32(bases[0])?
            };
            let rm = if base == 4 || scaled.is_some() {
                let (index, shift) = scaled.unwrap_or((4, 0));
                suffix.push((shift << 6) | (index << 3) | base);
                4
            } else {
                base
            };
            (rm, bases.is_empty(), base == 5)
        };
        let (mode, len) = if no_base {
            if disp_width.is_some_and(|d| d != size) {
                return None;
            }
            (0, size)
        } else {
            let short = (-128..=127).contains(&displacement);
            match disp_width {
                Some(BYTE) if short => (1, BYTE),
                Some(w) if w == size => (2, size),
                Some(_) => return None,
                None if displacement == 0 && !implicit_zero => (0, 0),
                None if short => (1, BYTE),
                None => (2, size),
            }
        };
        write(&mut suffix, displacement, len);
        Some(Self {
            segment,
            address_size: size,
            mod_rm: (mode << 6) | rm,
            suffix,
            absolute: absolute && disp_width.is_none(),
        })
    }
}

fn reg32(name: &str) -> Option<u8> {
    REG32.iter().position(|r| *r == name).map(|r| r as u8)
}

pub(super) fn segment_code(name: &str) -> Option<u8> {
    SEG.iter().position(|r| *r == name).map(|r| OVERRIDE[r])
}

fn bracket(segment: Option<u8>, displacement: &str) -> String {
    if let Some(code) = segment {
        let index = OVERRIDE.iter().position(|p| *p == code).unwrap();
        format!("[{}:{displacement}]", SEG[index])
    } else {
        format!("[{displacement}]")
    }
}

pub(super) fn absolute(reader: &mut Reader, size: u8, segment: Option<u8>) -> Option<String> {
    let n = reader.read(size)?;
    Some(bracket(segment, &integer(n, size)))
}

/// Mode 3 (register in the r/m field) is handled by the instruction decoder.
pub(super) fn decode(
    reader: &mut Reader,
    mod_rm: u8,
    size: u8,
    segment: Option<u8>,
    avoid_moffs: bool,
) -> Option<String> {
    let mode = mod_rm >> 6;
    let rm = usize::from(mod_rm & 7);
    let (base, no_base) = if size == WORD {
        let absent = mode == 0 && rm == 6;
        ((if absent { "" } else { PAIRS[rm] }).to_owned(), absent)
    } else {
        let sib = if rm == 4 { Some(reader.byte()?) } else { None };
        let base = sib.map_or(rm, |s| usize::from(s & 7));
        let absent = base == 5 && mode == 0;
        let mut parts = Vec::new();
        if !absent {
            parts.push(REG32[base].to_owned());
        }
        if let Some(sib) = sib {
            let idx = usize::from((sib >> 3) & 7);
            if idx != 4 {
                parts.push(format!("{}*{}", REG32[idx], 1 << (sib >> 6)));
            }
        }
        (parts.join("+"), absent)
    };
    let disp_size = match mode {
        0 if no_base => size,
        0 => 0,
        1 => BYTE,
        2 => size,
        _ => return None,
    };
    let value = reader.read(disp_size)?;
    let mut expr = base;
    if expr.is_empty() {
        // Distinguish absolute ModR/M forms of MOV from the shorter
        // accumulator opcode via an explicit displacement size.
        if avoid_moffs {
            expr = format!("{} ", width(size));
        }
        expr.push_str(&integer(value, size));
    } else if disp_size != 0 {
        let disp = signed(value, disp_size);
        let default_zero = if size == WORD {
            rm == 6
        } else {
            expr.starts_with("ebp")
        };
        if mode == 1 && disp == 0 && !default_zero || mode == 2 && (-128..=127).contains(&disp) {
            expr = format!("{} {expr}", width(disp_size));
        }
        if disp != 0 || no_base {
            expr.push(if disp < 0 { '-' } else { '+' });
            expr.push_str(&integer(disp.unsigned_abs() as u32, disp_size));
        }
    }
    Some(bracket(segment, &expr))
}
