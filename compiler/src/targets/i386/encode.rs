use super::{
    address::{self, Memory},
    forms::{self, Field::*, Form},
    *,
};

#[derive(Default, Clone, Copy)]
struct Prefixes {
    segment: Option<u8>,
    repeat: Option<u8>,
    address32: bool,
    operand32: bool,
}

impl Prefixes {
    fn put(&self, bytes: &mut Vec<u8>, wide: bool) {
        if let Some(s) = self.segment {
            bytes.push(s);
        }
        if self.address32 {
            bytes.push(0x67);
        }
        if self.repeat == Some(0xf0) {
            bytes.push(0xf0);
        }
        if wide {
            bytes.push(0x66);
        }
        if let Some(r @ (0xf2 | 0xf3)) = self.repeat {
            bytes.push(r);
        }
    }
}

fn alias(s: &str) -> &str {
    match s {
        "jz" => "je",
        "jnz" => "jne",
        "jc" | "jnae" => "jb",
        "jnc" | "jnb" => "jae",
        "jna" => "jbe",
        "jnbe" => "ja",
        "jpe" => "jp",
        "jpo" => "jnp",
        "jnge" => "jl",
        "jnl" => "jge",
        "jng" => "jle",
        "jnle" => "jg",
        "loopnz" => "loopne",
        "loopz" => "loope",
        "sal" => "shl",
        "xlat" => "xlatb",
        "retn" => "ret",
        "pushaw" => "pusha",
        "popaw" => "popa",
        "pushfw" => "pushf",
        "popfw" => "popf",
        "iretw" => "iret",
        "setc" => "setb",
        "setnc" => "setae",
        "setz" => "sete",
        "setnz" => "setne",
        _ => s,
    }
}

pub fn encode(text: &str, pc: u32) -> Result<Vec<u8>, String> {
    let lower = text.trim().to_ascii_lowercase();
    let mut rest = lower.as_str();
    let mut prefix = Prefixes::default();
    let op = loop {
        let (word, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        rest = tail.trim_start();
        match word {
            "a32" if !prefix.address32 => prefix.address32 = true,
            "o32" if !prefix.operand32 => prefix.operand32 = true,
            "lock" if prefix.repeat.is_none() => prefix.repeat = Some(0xf0),
            "repne" | "repnz" if prefix.repeat.is_none() => prefix.repeat = Some(0xf2),
            "rep" | "repe" | "repz" if prefix.repeat.is_none() => prefix.repeat = Some(0xf3),
            "jecxz" => {
                prefix.address32 = true;
                break "jcxz";
            }
            s if SEG.contains(&s) && prefix.segment.is_none() => {
                prefix.segment = address::segment_code(s)
            }
            _ => break word,
        }
    };
    let (op, suffix) = op.split_once('.').unwrap_or((op, ""));
    let op = alias(op);
    if !matches!(suffix, "" | "ld" | "rm") {
        return Err(format!("invalid i386 operation suffix '.{suffix}'"));
    }
    let compact = rest.split_whitespace().collect::<String>();
    let mut args: Vec<&str> = if compact.is_empty() {
        vec![]
    } else {
        compact.split(',').collect()
    };
    if args.is_empty() && matches!(op, "aam" | "aad") {
        args.push("10");
    }
    // A two-operand immediate IMUL names the destination as both registers.
    if op == "imul" && args.len() == 2 && literal(strip_width(args[1]).1).is_some() {
        args.insert(0, args[0]);
    }
    if op == "xchg"
        && suffix.is_empty()
        && args.len() == 2
        && (args[1].contains('[') || matches!(args[1], "ax" | "eax") && !args[0].contains('['))
    {
        args.swap(0, 1);
    }
    for form in forms::all() {
        if form.name != op || form.fields.len() != args.len() || prefix.operand32 && !form.wide {
            continue;
        }
        if suffix == "ld" && !form.directional() || suffix == "rm" && !form.modrm() {
            continue;
        }
        if let Some(bytes) = assemble(form, &args, prefix, pc) {
            return Ok(bytes);
        }
    }
    Err(format!(
        "unknown or invalid i386 instruction, operands or range: '{text}'"
    ))
}

fn register(w: u8, text: &str) -> Option<u8> {
    regs(w).iter().position(|s| *s == text).map(|n| n as u8)
}

fn immediate(text: &str, w: u8) -> Option<i64> {
    let (hint, value) = strip_width(text.strip_prefix("strict").unwrap_or(text));
    if hint.is_some_and(|h| h != w) {
        return None;
    }
    let n = literal(value)?;
    fits(n, w).then_some(n)
}

fn assemble(form: &Form, args: &[&str], mut prefix: Prefixes, pc: u32) -> Option<Vec<u8>> {
    let mut mod_rm = form.extension.unwrap_or(0) << 3;
    let mut tail = Vec::new();
    let mut relative = None;
    for (field, &text) in form.fields.iter().zip(args) {
        match *field {
            Fixed(want) => {
                if text != want {
                    return None;
                }
            }
            Reg(w) => mod_rm |= register(w, text)? << 3,
            Segment => {
                let seg = SEG.iter().position(|r| *r == text)? as u8;
                if form.opcode == 0x8e && seg == 1 {
                    return None;
                }
                mod_rm |= seg << 3;
            }
            Rm(w) if register(w, text).is_some() => mod_rm |= 0xc0 | register(w, text)?,
            Mem | FarMem(_) | Rm(_) | Absolute(_) => {
                if form.opcode == 0x8c && form.wide {
                    return None; // Segment-to-memory MOV always writes a word.
                }
                let text = match field {
                    FarMem(_) => text.strip_prefix("far")?,
                    Rm(_) if matches!(form.name, "call" | "jmp") => {
                        text.strip_prefix("near").unwrap_or(text)
                    }
                    _ => text,
                };
                let (size, expr) = strip_width(text);
                match *field {
                    Mem if size.is_some() => return None,
                    FarMem(w) if size.unwrap_or(WORD) != w => return None,
                    Rm(w) | Absolute(w) if size.is_some_and(|hint| hint != w) => return None,
                    Rm(w)
                        if size.is_none()
                            && !form.rm_inferred()
                            && !(w == WORD
                                && matches!(form.name, "call" | "jmp" | "push" | "pop")
                                || form.name.starts_with("set")) =>
                    {
                        return None
                    }
                    _ => {}
                }
                let mem = Memory::parse(expr, prefix.address32)?;
                if let Some(seg) = mem.segment {
                    if prefix.segment.replace(seg).is_some() {
                        return None;
                    }
                }
                prefix.address32 = mem.address_size == DWORD;
                if matches!(field, Absolute(_)) {
                    if !mem.absolute {
                        return None;
                    }
                } else {
                    mod_rm |= mem.mod_rm;
                }
                tail.extend_from_slice(&mem.suffix);
            }
            Imm(w) => write(&mut tail, immediate(text, w)?, w),
            SignedByte => {
                let n = immediate(text, BYTE)?;
                if n > 127 {
                    return None;
                }
                tail.push(n as u8);
            }
            Relative(w) => {
                let (hint, operand) = if let Some(s) = text.strip_prefix("short") {
                    (Some(BYTE), s)
                } else if let Some(s) = text.strip_prefix("near") {
                    (Some(WORD), s)
                } else {
                    (None, text)
                };
                let (size, operand) = strip_width(operand);
                let default = if prefix.operand32 {
                    DWORD
                } else if matches!(form.name, "jmp" | "call") {
                    WORD
                } else {
                    BYTE
                };
                if hint == Some(BYTE) && w != BYTE
                    || hint == Some(WORD) && w == BYTE
                    || size.or(hint).unwrap_or(default) != w
                {
                    return None;
                }
                relative = Some((u32::try_from(literal(operand)?).ok()?, w));
            }
            Far(w) => {
                let s = text.strip_prefix("far").unwrap_or(text);
                let (size, s) = strip_width(s);
                if size.unwrap_or(WORD) != w {
                    return None;
                }
                let (seg, off) = s.split_once(':')?;
                write(&mut tail, immediate(off, w)?, w);
                write(&mut tail, immediate(seg, WORD)?, WORD);
            }
        }
    }
    if prefix.repeat == Some(0xf0) && (mod_rm >= 0xc0 || !form.lockable()) {
        return None;
    }
    let mut result = Vec::with_capacity(15);
    prefix.put(&mut result, form.wide);
    if form.opcode > 255 {
        result.push(0x0f);
    }
    result.push(form.opcode as u8);
    if form.modrm() {
        result.push(mod_rm);
    }
    result.extend_from_slice(&tail);
    if let Some((target, w)) = relative {
        let next = pc.wrapping_add(result.len() as u32 + u32::from(w));
        let delta = target.wrapping_sub(next) as i32;
        if w == BYTE && i8::try_from(delta).is_err() || w == WORD && i16::try_from(delta).is_err() {
            return None;
        }
        write(&mut result, i64::from(delta), w);
    }
    (result.len() <= 15).then_some(result)
}
