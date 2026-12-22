//! Intel integer instructions in a DOS code segment (16-bit defaults).
//!
//! Operand and address size can independently switch to 32 bits. Relative
//! destinations are expressed in the caller's linear listing coordinates.
//! A direct far address retains both parts, since distinct segment:offset
//! pairs can point to the same byte. The two directions of register-register
//! ALU and MOV instructions are also distinct encodings. The direction-bit
//! form uses ".ld", and an explicit ModR/M form with a shorter alternative
//! uses ".rm". The listing writer checks the final encoding before emitting
//! code, since redundant SIB bytes or alternate prefix orders can describe
//! exactly the same instruction. Unsupported opcodes, including x87, return
//! None.
#![allow(dead_code)] // Each CLI can include just this module.

mod address;
mod decode;
mod encode;
mod forms;

#[allow(unused_imports)] // The assembler builds just the encoder.
pub use decode::decode;
pub use encode::encode;

const BYTE: u8 = 1;
const WORD: u8 = 2;
const DWORD: u8 = 4;
const REG8: [&str; 8] = ["al", "cl", "dl", "bl", "ah", "ch", "dh", "bh"];
const REG16: [&str; 8] = ["ax", "cx", "dx", "bx", "sp", "bp", "si", "di"];
const REG32: [&str; 8] = ["eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi"];
const SEG: [&str; 6] = ["es", "cs", "ss", "ds", "fs", "gs"];
const OVERRIDE: [u8; 6] = [0x26, 0x2e, 0x36, 0x3e, 0x64, 0x65];

fn regs(size: u8) -> &'static [&'static str; 8] {
    match size {
        BYTE => &REG8,
        WORD => &REG16,
        DWORD => &REG32,
        _ => unreachable!(),
    }
}

fn width(size: u8) -> &'static str {
    match size {
        BYTE => "byte",
        WORD => "word",
        DWORD => "dword",
        _ => unreachable!(),
    }
}

fn strip_width(s: &str) -> (Option<u8>, &str) {
    for w in [BYTE, WORD, DWORD] {
        if let Some(tail) = s.strip_prefix(width(w)) {
            return (Some(w), tail);
        }
    }
    (None, s)
}

fn literal(s: &str) -> Option<i64> {
    let (sign, body) = if let Some(body) = s.strip_prefix('-') {
        (-1, body)
    } else {
        (1, s)
    };
    let n = if let Some(hex) = body.strip_prefix('$').or_else(|| body.strip_prefix("0x")) {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        body.parse::<u32>().ok()?
    };
    Some(i64::from(n) * sign)
}

fn fits(n: i64, size: u8) -> bool {
    let limit = 1i64 << (8 * size);
    (-limit / 2..limit).contains(&n)
}

fn integer(n: u32, size: u8) -> String {
    format!("${n:0digits$x}", digits = usize::from(size) * 2)
}

fn signed(n: u32, size: u8) -> i64 {
    match size {
        BYTE => i64::from(n as i8),
        WORD => i64::from(n as i16),
        DWORD => i64::from(n as i32),
        _ => unreachable!(),
    }
}

#[derive(Clone, Copy)]
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn byte(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }
    fn read(&mut self, size: u8) -> Option<u32> {
        let mut value = 0;
        for i in 0..size {
            value |= u32::from(self.byte()?) << (8 * i);
        }
        Some(value)
    }
}

fn write(out: &mut Vec<u8>, n: i64, size: u8) {
    out.extend_from_slice(&n.to_le_bytes()[..size as usize]);
}

#[cfg(test)]
mod tests;
