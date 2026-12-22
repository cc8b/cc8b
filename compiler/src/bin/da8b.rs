//! Native, control-flow directed ROM disassembly for registered processors.
//! Instruction starts are independent: two valid paths can share operand bytes.
#[path = "../asm_io.rs"]
mod asm_io;
#[path = "../asm_target.rs"]
mod asm_target;
#[path = "../dos_image.rs"]
mod dos_image;
#[allow(dead_code)]
#[path = "../targets/i386/mod.rs"]
mod i386;
use asm_target::{select as cpu, Addressing, Codec as Cpu};
#[path = "../da8b/flow.rs"]
mod flow;
#[path = "../targets/m68k/disassemble.rs"]
mod m68k;
#[path = "../targets/mc6809/disassemble.rs"]
mod mc6809;
#[path = "../targets/mos6502/disassemble.rs"]
mod mos6502;
#[path = "../da8b/overlays.rs"]
mod overlays;
#[path = "../targets/z80/disassemble.rs"]
mod z80;

use std::collections::{BTreeMap, BTreeSet};
use std::{
    env, fs,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

const HELP: &str =
    "da8b — disassemble a raw binary, DOS MZ or Commodore PRG by following reachable code
Usage: da8b --target CPU [options] input.bin|input.prg|input.exe [-o output.asm]
  --target, --cpu CPU    Select processor for this image
  --format raw|prg|mz    Default prg for .prg, MZ for 386 .exe, otherwise raw
  --origin ADDR          Load address for raw images (default 0)
  --entry ADDR           Seed a routine (default origin, MZ entry or BASIC SYS)
  --label ADDR=NAME      Name and seed a routine
  --comment ADDR=TEXT    Annotate an address without forcing a decode
  --all-exports          Seed every Borland FBOV export in a DOS MZ file
  --raw                  Omit symbolic names and annotations, keep the same code paths
  --z80-index-halves     Also accept IXH, IXL, IYH and IYL instructions
  --data ADDR:LENGTH     Keep a byte range as data
  --table ADDR:COUNT     Read COUNT native routine pointers (16- or 32-bit)
  --rel-table ADDR:COUNT[@BASE] Read COUNT signed 16-bit offsets from BASE (default ADDR)
  --inline TARGET:LENGTH Skip inline bytes after calls to TARGET
  --noreturn TARGET      Suppress fallthrough for unconditional calls to TARGET
  --functions FILE       Write a tab-separated routine and caller index
  --list-targets         List available and reserved CPU identifiers
  -o, --output FILE      Write assembly (default stdout)
All hints may repeat. Numbers are decimal, 0xhex or $hex.";

impl Cpu {
    fn decode(self, bytes: &[u8], pc: u32, index_halves: bool) -> Option<(usize, String)> {
        match self {
            Self::Mos => mos6502::decode(bytes, pc as u16),
            Self::Z80 => z80::decode(bytes, pc as u16).or_else(|| {
                if index_halves {
                    z80::decode_index_half(bytes)
                } else {
                    None
                }
            }),
            Self::Mc6809 => mc6809::decode(bytes, pc as u16),
            Self::M68k => m68k::decode(bytes, pc),
            Self::I386 => i386::decode(bytes, pc),
        }
    }
}

#[derive(Default)]
struct Hints {
    format: asm_io::Format,
    raw: bool,
    index_halves: bool,
    dos_load: u32,
    overlays: overlays::Overlays,
    all_exports: bool,
    roots: BTreeSet<u32>,
    names: BTreeMap<u32, String>,
    comments: BTreeMap<u32, String>,
    data: Vec<(u32, usize)>,
    tables: Vec<(u32, usize)>,
    rel_tables: Vec<(u32, usize, Option<u32>)>,
    inline: BTreeMap<u32, usize>,
    stops: BTreeSet<u32>,
}

fn number(s: &str) -> Result<u64, String> {
    let value = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix('$')) {
        u64::from_str_radix(hex, 16)
    } else {
        s.parse()
    };
    value.map_err(|_| format!("invalid number '{s}'"))
}

fn addr32(s: &str) -> Result<u32, String> {
    u32::try_from(number(s)?).map_err(|_| format!("address out of range '{s}'"))
}

fn span(s: &str) -> Result<(u32, usize), String> {
    let (a, n) = s.split_once(':').ok_or("expected ADDR:COUNT")?;
    let n = usize::try_from(number(n)?).map_err(|_| format!("count out of range '{n}'"))?;
    if n == 0 {
        return Err("count must be at least 1".into());
    }
    Ok((addr32(a)?, n))
}

fn rel_span(s: &str) -> Result<(u32, usize, Option<u32>), String> {
    let (main, base) = match s.split_once('@') {
        Some((lhs, rhs)) => (lhs, Some(addr32(rhs)?)),
        None => (s, None),
    };
    let (a, n) = span(main)?;
    Ok((a, n, base))
}

fn hint(s: &str) -> Result<(u32, String), String> {
    let (a, text) = s.split_once('=').ok_or("expected ADDR=TEXT")?;
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return Err("empty or multiline annotation".into());
    }
    Ok((addr32(a)?, text.to_string()))
}

fn check_flat16_bounds(target: Cpu, origin: Option<u32>, hints: &Hints) -> Result<(), String> {
    if target.target().addressing != Addressing::Flat16 {
        return Ok(());
    }
    let check_a = |a: u32| -> Result<(), String> {
        if a > 0xffff {
            return Err(format!("address out of range '${a:x}'"));
        }
        Ok(())
    };
    if let Some(o) = origin {
        check_a(o)?;
    }
    for &a in hints
        .roots
        .iter()
        .chain(hints.names.keys())
        .chain(hints.comments.keys())
        .chain(hints.inline.keys())
        .chain(hints.stops.iter())
    {
        check_a(a)?;
    }
    for &(a, n) in hints.data.iter().chain(hints.tables.iter()) {
        check_a(a)?;
        if n > 65536 {
            return Err("count must be in 1..65536".into());
        }
    }
    for &(a, n, base) in &hints.rel_tables {
        check_a(a)?;
        if let Some(b) = base {
            check_a(b)?;
        }
        if n > 65536 {
            return Err("count must be in 1..65536".into());
        }
    }
    for &n in hints.inline.values() {
        if n > 65536 {
            return Err("count must be in 1..65536".into());
        }
    }
    Ok(())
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
            "--origin" => origin = Some(addr32(&value()?)?),
            "--raw" => hints.raw = true,
            "--all-exports" => hints.all_exports = true,
            "--z80-index-halves" => hints.index_halves = true,
            "--entry" => {
                hints.roots.insert(addr32(&value()?)?);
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
            "--rel-table" => hints.rel_tables.push(rel_span(&value()?)?),
            "--inline" => {
                let (a, n) = span(&value()?)?;
                hints.inline.insert(a, n);
            }
            "--noreturn" => {
                hints.stops.insert(addr32(&value()?)?);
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
    check_flat16_bounds(target, origin, &hints)?;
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
        if target == Cpu::I386
            && input
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
        {
            asm_io::Format::Mz
        } else if asm_io::is_prg_path(&input) {
            asm_io::Format::Prg
        } else {
            asm_io::Format::Bin
        }
    });
    if hints.all_exports && format != asm_io::Format::Mz {
        return Err("--all-exports requires DOS MZ input".into());
    }
    hints.format = format;
    let (origin, image) = match format {
        asm_io::Format::Bin => (origin.unwrap_or(0), raw_bytes.as_slice()),
        asm_io::Format::Mz => {
            if target != Cpu::I386 || origin.is_some() {
                return Err("MZ requires --target 386 and file offsets without --origin".into());
            }
            let mz = dos_image::parse(&raw_bytes)?;
            hints.dos_load = mz.load as u32;
            hints.data.push((0, mz.load));
            hints.overlays = overlays::parse(&raw_bytes, &mz)?;
            if hints.roots.is_empty() {
                hints.roots.insert(mz.entry as u32);
            }
            if hints.all_exports {
                if hints.overlays.gates.is_empty() {
                    return Err("no FBOV exports found".into());
                }
                hints.roots.extend(hints.overlays.gates.values().copied());
            }
            let mut end = mz.end;
            for range in &hints.overlays.blocks {
                if range.start > end {
                    hints.data.push((end as u32, range.start - end));
                }
                end = range.end;
            }
            if end < raw_bytes.len() {
                hints.data.push((end as u32, raw_bytes.len() - end));
            }
            (0, raw_bytes.as_slice())
        }
        asm_io::Format::Prg => {
            if target.target().addressing != Addressing::Flat16 {
                return Err("PRG format requires a 16-bit target".into());
            }
            if origin.is_some() {
                return Err("--origin cannot be used with PRG input".into());
            }
            let (load, payload) = asm_io::parse_prg(&raw_bytes)?;
            if target == Cpu::Mos && hints.roots.is_empty() {
                if let Some((stub_len, entry)) = asm_io::basic_sys_stub(load, payload) {
                    let load32 = u32::from(load);
                    let entry32 = u32::from(entry);
                    hints.roots.insert(entry32);
                    hints.data.push((load32, stub_len));
                    hints
                        .comments
                        .entry(load32)
                        .or_insert_with(|| format!("BASIC stub -> SYS ${entry:04x}"));
                }
            }
            (u32::from(load), payload)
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
