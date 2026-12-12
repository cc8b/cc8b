//! Two passes over the flat, one-origin assembly emitted by da8b.
//! The listing's byte columns are comments and never participate in encoding.
use super::{mos6502, number, z80, Cpu};
use std::collections::BTreeMap;

type Symbols = BTreeMap<String, u16>;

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

fn parse(source: &str) -> Result<(Vec<Statement>, Symbols), String> {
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
        statements.push(Statement {
            line,
            label,
            operation: operation.into(),
            operands: operands.split_whitespace().collect(),
        });
    }
    Ok((statements, symbols))
}

// The first pass substitutes the current PC for each label, even a backward
// reference. This gives branches a valid displacement and a fixed width.
// The second pass checks the true displacement and emits the final bytes.
fn resolve(text: &str, symbols: &Symbols, placeholder: Option<u16>) -> String {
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
                output.push_str(&format!("${:04x}", placeholder.unwrap_or(address)));
            } else {
                output.push_str(token);
            }
            rest = tail;
        }
    }
    output
}

fn encode(cpu: Cpu, stmt: &Statement, pc: u16, operands: &str) -> Result<Vec<u8>, String> {
    let op = stmt.operation.as_str();
    match op {
        "" => Ok(Vec::new()),
        ".setcpu" if cpu == Cpu::Mos && operands == "\"6502\"" => Ok(Vec::new()),
        ".segment" if cpu == Cpu::Mos && operands == "\"code\"" => Ok(Vec::new()),
        ".byte" | "db" | ".word" | "dw" => {
            let mut data = Vec::new();
            for value in operands.split(',') {
                let n = number(value)?;
                if matches!(op, "dw" | ".word") {
                    data.extend_from_slice(&cpu.target().order.swap_if_big(n.to_le_bytes()));
                } else {
                    data.push(u8::try_from(n).map_err(|_| format!("byte out of range '{value}'"))?);
                }
            }
            Ok(data)
        }
        _ => {
            if !pc.is_multiple_of(u16::from(cpu.target().instruction_alignment)) {
                return Err("unaligned instruction address".into());
            }
            let text = if operands.is_empty() {
                op.to_owned()
            } else {
                format!("{op} {operands}")
            };
            match cpu {
                Cpu::Mos => mos6502::encode(&text, pc),
                Cpu::Z80 => z80::encode(&text, pc),
            }
        }
    }
}

pub(super) fn assemble(source: &str, cpu: Cpu) -> Result<(u16, Vec<u8>), String> {
    let (statements, mut symbols) = parse(source)?;
    let mut binary = Vec::new();
    let mut lengths = Vec::new();
    let mut origin = 0u16;
    for layout in [true, false] {
        let mut pc = 0usize;
        let mut origin_allowed = true;
        for (index, stmt) in statements.iter().enumerate() {
            let line = stmt.line;
            if matches!(stmt.operation.as_str(), "org" | ".org") {
                if !origin_allowed || stmt.label.is_some() {
                    return Err(format!(
                        "line {line}: expected one origin before labels and code"
                    ));
                }
                let start = number(&stmt.operands).map_err(|e| format!("line {line}: {e}"))?;
                origin = start;
                pc = usize::from(start);
                origin_allowed = false;
                if layout {
                    lengths.push(0);
                }
                continue;
            }
            let address =
                u16::try_from(pc).map_err(|_| format!("line {line}: address past $ffff"))?;
            if let Some(name) = &stmt.label {
                origin_allowed = false;
                if layout {
                    symbols.insert(name.clone(), address);
                }
            }
            let operands = resolve(&stmt.operands, &symbols, layout.then_some(address));
            let data = encode(cpu, stmt, address, &operands)
                .map_err(|err| format!("line {line} at ${pc:04x}: {err}"))?;
            if !data.is_empty() {
                origin_allowed = false;
            }
            pc += data.len();
            if pc > 65536 {
                return Err(format!("line {line}: image exceeds 16-bit address space"));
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
