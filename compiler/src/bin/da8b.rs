//! Native, control-flow directed ROM disassembly for registered processors.
//! Instruction starts are independent: two valid paths can share operand bytes.
#[path = "../asm_io.rs"]
mod asm_io;
#[path = "../asm_target.rs"]
mod asm_target;
use asm_target::{select as cpu, Flat16 as Cpu};
#[path = "../da8b/flow.rs"]
mod flow;
#[path = "../targets/mos6502/disassemble.rs"]
mod mos6502;
#[path = "../targets/z80/disassemble.rs"]
mod z80;

use std::collections::{BTreeMap, BTreeSet};
use std::{
    env, fs,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

const HELP: &str = "da8b — disassemble a raw binary or Commodore PRG by following reachable code
Usage: da8b --target CPU [options] input.bin|input.prg [-o output.asm]
  --target, --cpu CPU    Select processor for this image
  --format raw|prg       Input format (default prg for .prg files, else raw)
  --origin ADDR          Load address for raw images (default 0)
  --entry ADDR           Seed a routine (default origin or BASIC SYS for PRG)
  --label ADDR=NAME      Name and seed a routine
  --comment ADDR=TEXT    Annotate an address without forcing a decode
  --raw                  Omit symbolic names and annotations, keep the same code paths
  --z80-index-halves     Also accept IXH, IXL, IYH and IYL instructions
  --data ADDR:LENGTH     Keep a byte range as data
  --table ADDR:COUNT     Read COUNT native 16-bit routine pointers
  --inline TARGET:LENGTH Skip inline bytes after calls to TARGET
  --noreturn TARGET      Suppress fallthrough for unconditional calls to TARGET
  --functions FILE       Write a tab-separated routine and caller index
  --list-targets         List available and reserved CPU identifiers
  -o, --output FILE      Write assembly (default stdout)
All hints may repeat. Numbers are decimal, 0xhex or $hex.
Flat 16-bit backends accept one image of up to 64 KiB.";

impl Cpu {
    fn decode(self, bytes: &[u8], pc: u16, index_halves: bool) -> Option<(usize, String)> {
        match self {
            Self::Mos => mos6502::decode(bytes, pc),
            Self::Z80 => z80::decode(bytes, pc).or_else(|| {
                if index_halves {
                    z80::decode_index_half(bytes)
                } else {
                    None
                }
            }),
        }
    }
}

#[derive(Default)]
struct Hints {
    format: asm_io::Format,
    raw: bool,
    index_halves: bool,
    roots: BTreeSet<u16>,
    names: BTreeMap<u16, String>,
    comments: BTreeMap<u16, String>,
    data: Vec<(u16, usize)>,
    tables: Vec<(u16, usize)>,
    inline: BTreeMap<u16, usize>,
    stops: BTreeSet<u16>,
}
fn number(s: &str) -> Result<usize, String> {
    let value = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix('$')) {
        usize::from_str_radix(hex, 16)
    } else {
        s.parse()
    };
    value.map_err(|_| format!("invalid number '{s}'"))
}
fn addr(s: &str) -> Result<u16, String> {
    u16::try_from(number(s)?).map_err(|_| format!("address out of range '{s}'"))
}
fn span(s: &str) -> Result<(u16, usize), String> {
    let (a, n) = s.split_once(':').ok_or("expected ADDR:COUNT")?;
    let n = number(n)?;
    if !(1..=65536).contains(&n) {
        return Err("count must be in 1..65536".into());
    }
    Ok((addr(a)?, n))
}
fn hint(s: &str) -> Result<(u16, String), String> {
    let (a, text) = s.split_once('=').ok_or("expected ADDR=TEXT")?;
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return Err("empty or multiline annotation".into());
    }
    Ok((addr(a)?, text.to_string()))
}
fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let (mut input, mut output, mut index) = (None, None, None);
    let (mut target, mut origin, mut format) = (None, None, None);
    let mut hints = Hints::default();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            "--list-targets" => {
                asm_target::list();
                return Ok(());
            }
            "--version" => {
                println!("da8b {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--target" | "--cpu" => target = Some(cpu(&value()?)?),
            "--format" => format = Some(asm_io::parse_format(&value()?)?),
            "--origin" => origin = Some(addr(&value()?)?),
            "--raw" => hints.raw = true,
            "--z80-index-halves" => hints.index_halves = true,
            "--entry" => {
                hints.roots.insert(addr(&value()?)?);
            }
            "--label" => {
                let (pc, name) = hint(&value()?)?;
                if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    return Err("labels require letters, digits or underscores".into());
                }
                hints.roots.insert(pc);
                hints.names.insert(pc, name);
            }
            "--comment" => {
                let (pc, text) = hint(&value()?)?;
                hints.comments.insert(pc, text);
            }
            "--data" => hints.data.push(span(&value()?)?),
            "--table" => hints.tables.push(span(&value()?)?),
            "--inline" => {
                let (a, n) = span(&value()?)?;
                hints.inline.insert(a, n);
            }
            "--noreturn" => {
                hints.stops.insert(addr(&value()?)?);
            }
            "--functions" => index = Some(PathBuf::from(value()?)),
            "-o" | "--output" => output = Some(PathBuf::from(value()?)),
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            _ if input.is_none() => input = Some(PathBuf::from(arg)),
            _ => return Err("expected one input file".into()),
        }
    }
    let target = target.ok_or("specify --target CPU, see --list-targets")?;
    if target != Cpu::Z80 && hints.index_halves {
        return Err("--z80-index-halves requires --target z80".into());
    }
    let input = input.ok_or("missing input binary")?;
    let file = output.as_deref().filter(|path| path.as_os_str() != "-");
    if file.is_some_and(|path| asm_io::same_file(path, &input))
        || index.as_ref().is_some_and(|path| {
            asm_io::same_file(path, &input)
                || file.is_some_and(|listing| asm_io::same_file(path, listing))
        })
    {
        return Err("use different files for input, listing and function index".into());
    }
    let raw_bytes = fs::read(&input).map_err(|e| format!("{}: {e}", input.display()))?;
    let format = format.unwrap_or_else(|| {
        if asm_io::is_prg_path(&input) {
            asm_io::Format::Prg
        } else {
            asm_io::Format::Bin
        }
    });
    hints.format = format;
    let (origin, image) = match format {
        asm_io::Format::Bin => (origin.unwrap_or(0), raw_bytes.as_slice()),
        asm_io::Format::Prg => {
            if origin.is_some() {
                return Err("--origin cannot be used with PRG input".into());
            }
            let (load, payload) = asm_io::parse_prg(&raw_bytes)?;
            if target == Cpu::Mos && hints.roots.is_empty() {
                if let Some((stub_len, entry)) = asm_io::basic_sys_stub(load, payload) {
                    hints.roots.insert(entry);
                    hints.data.push((load, stub_len));
                    hints
                        .comments
                        .entry(load)
                        .or_insert_with(|| format!("BASIC stub -> SYS ${entry:04x}"));
                }
            }
            (load, payload)
        }
    };
    let analysis = flow::analyze(target, origin, image, hints)?;
    let listing = analysis.listing();
    if let Some(path) = index {
        fs::write(&path, analysis.functions()).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    match output {
        Some(path) if path.as_os_str() != "-" => {
            fs::write(&path, listing).map_err(|e| format!("{}: {e}", path.display()))?
        }
        _ => io::stdout()
            .lock()
            .write_all(listing.as_bytes())
            .map_err(|e| e.to_string())?,
    }
    eprintln!("{}", analysis.summary());
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("da8b: {e}");
            ExitCode::FAILURE
        }
    }
}
