//! Two passes over the flat, one-origin assembly emitted by da8b.
//! The listing's byte columns are comments and never participate in encoding.
use super::asm_target::Addressing;
use super::{m68k, mc6809, mos6502, number, number32, z80, Cpu};
use std::collections::BTreeMap;

type Symbols = BTreeMap<String, u32>;

struct Statement {
    line: usize,
    label: Option<String>,
    operation: String,
    operands: String,
}

fn identifier(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn parse(source: &str, cpu: Cpu) -> Result<(Vec<Statement>, Symbols), String> {
    let mut symbols = Symbols::new();
    let mut statements = Vec::new();
    for (i, raw) in source.lines().enumerate() {
        let line = i + 1;
        let code = raw.split(';').next().unwrap().trim().to_ascii_lowercase();
        if code.is_empty() {
            continue;
        }
        let (label, rest) = match code.split_once(':') {
            // Ignore ca65's a: absolute operand qualifier.
            Some((name, body)) if identifier(name) => {
                if symbols.insert(name.into(), 0).is_some() {
                    return Err(format!("line {line}: duplicate label '{name}'"));
                }
                (Some(name.to_owned()), body.trim_start())
            }
            _ => (None, code.as_str()),
        };
        let (operation, operands) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        // DOS assemblers use DD for a little-endian doubleword.
        let operation = if cpu == Cpu::I386 && operation == "dd" {
            ".long"
        } else {
            operation
        };
        statements.push(Statement {
            line,
            label,
            operation: operation.into(),
            operands: if cpu == Cpu::I386 && !is_data_op(operation) {
                operands.trim().to_owned()
            } else {
                operands.split_whitespace().collect()
            },
        });
    }
    Ok((statements, symbols))
}

fn is_data_op(op: &str) -> bool {
    matches!(
        op,
        ".byte" | "db" | "dc.b" | "fcb" | ".word" | "dw" | "dc.w" | "fdb" | ".long" | "dl" | "dc.l"
    )
}

// The first pass substitutes the current PC for each relative label, even a
// backward reference, giving branches a valid displacement and fixed width.
// Absolute short (.w) and data-directive operands use zero during layout.
fn resolve(cpu: Cpu, op: &str, text: &str, symbols: &Symbols, placeholder: Option<u32>) -> String {
    let is_32 = cpu.target().addressing != Addressing::Flat16;
    let mut output = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let n = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '$')
            .unwrap_or(rest.len());
        if n == 0 {
            let c = rest.chars().next().unwrap();
            output.push(c);
            rest = &rest[c.len_utf8()..];
        } else {
            let (token, tail) = rest.split_at(n);
            if let Some(&address) = symbols.get(token) {
                let value = match placeholder {
                    Some(_) if is_data_op(op) || tail.starts_with(".w") => 0,
                    Some(pc) => pc,
                    None => address,
                };
                if is_32 {
                    output.push_str(&format!("${value:06x}"));
                } else {
                    output.push_str(&format!("${value:04x}"));
                }
            } else {
                output.push_str(token);
            }
            rest = tail;
        }
    }
    output
}

fn encode(cpu: Cpu, stmt: &Statement, pc: u32, operands: &str) -> Result<Vec<u8>, String> {
    let op = stmt.operation.as_str();
    match op {
        "" => Ok(Vec::new()),
        ".setcpu" if cpu == Cpu::Mos && operands == "\"6502\"" => Ok(Vec::new()),
        ".segment" if cpu == Cpu::Mos && operands == "\"code\"" => Ok(Vec::new()),
        ".byte" | "db" | "dc.b" | "fcb" | ".word" | "dw" | "dc.w" | "fdb" | ".long" | "dl"
        | "dc.l" => {
            if matches!(op, ".long" | "dl" | "dc.l")
                && cpu.target().addressing == Addressing::Flat16
            {
                return Err(format!("directive '{op}' requires a 32-bit target"));
            }
            let mut data = Vec::new();
            for value in operands.split(',') {
                if matches!(op, ".long" | "dl" | "dc.l") {
                    let n = number32(value)?;
                    let bytes = match cpu.target().order {
                        super::asm_target::WordOrder::Big => n.to_be_bytes(),
                        super::asm_target::WordOrder::Little => n.to_le_bytes(),
                    };
                    data.extend_from_slice(&bytes);
                } else if matches!(op, "dw" | ".word" | "dc.w" | "fdb") {
                    let n = number(value)?;
                    data.extend_from_slice(&cpu.target().order.swap_if_big(n.to_le_bytes()));
                } else {
                    let n = number(value)?;
                    data.push(u8::try_from(n).map_err(|_| format!("byte out of range '{value}'"))?);
                }
            }
            Ok(data)
        }
        _ => {
            if !pc.is_multiple_of(u32::from(cpu.target().instruction_alignment)) {
                return Err("unaligned instruction address".into());
            }
            let text = if operands.is_empty() {
                op.to_owned()
            } else {
                format!("{op} {operands}")
            };
            match cpu {
                Cpu::Mos => mos6502::encode(&text, pc as u16),
                Cpu::Z80 => z80::encode(&text, pc as u16),
                Cpu::Mc6809 => mc6809::encode(&text, pc as u16),
                Cpu::M68k => m68k::encode(&text, pc),
                Cpu::I386 => super::i386::encode(&text, pc),
            }
        }
    }
}

pub(super) fn assemble(source: &str, cpu: Cpu) -> Result<(u32, Vec<u8>), String> {
    let is_32 = cpu.target().addressing != Addressing::Flat16;
    let max_space: u64 = if is_32 { 0x1_0000_0000 } else { 65_536 };
    let (statements, mut symbols) = parse(source, cpu)?;
    let mut binary = Vec::new();
    let mut lengths = Vec::new();
    let mut origin = 0u32;
    for layout in [true, false] {
        let mut pc = 0u64;
        let mut origin_allowed = true;
        for (index, stmt) in statements.iter().enumerate() {
            let line = stmt.line;
            if matches!(stmt.operation.as_str(), "org" | ".org") {
                if !origin_allowed || stmt.label.is_some() {
                    return Err(format!(
                        "line {line}: expected one origin before labels and code"
                    ));
                }
                let start = if is_32 {
                    number32(&stmt.operands)
                } else {
                    number(&stmt.operands).map(u32::from)
                }
                .map_err(|e| format!("line {line}: {e}"))?;
                origin = start;
                pc = u64::from(start);
                origin_allowed = false;
                if layout {
                    lengths.push(0);
                }
                continue;
            }
            if pc >= max_space {
                let bound = if is_32 { "$ffffffff" } else { "$ffff" };
                return Err(format!("line {line}: address past {bound}"));
            }
            let address = pc as u32;
            if let Some(name) = &stmt.label {
                origin_allowed = false;
                if layout {
                    symbols.insert(name.clone(), address);
                }
            }
            let operands = resolve(
                cpu,
                &stmt.operation,
                &stmt.operands,
                &symbols,
                layout.then_some(address),
            );
            let data = encode(cpu, stmt, address, &operands).map_err(|err| {
                if is_32 {
                    format!("line {line} at ${address:06x}: {err}")
                } else {
                    format!("line {line} at ${address:04x}: {err}")
                }
            })?;
            if !data.is_empty() {
                origin_allowed = false;
            }
            pc += data.len() as u64;
            if pc > max_space {
                let space = if is_32 { "32-bit" } else { "16-bit" };
                return Err(format!("line {line}: image exceeds {space} address space"));
            }
            if layout {
                lengths.push(data.len());
            } else {
                if data.len() != lengths[index] {
                    return Err(format!(
                        "line {line}: instruction width changed after label resolution"
                    ));
                }
                binary.extend_from_slice(&data);
            }
        }
    }
    if binary.is_empty() {
        return Err("no code or data to assemble".into());
    }
    Ok((origin, binary))
}
