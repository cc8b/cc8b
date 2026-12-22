//! Native two-pass assembler for da8b's flat ROM listings.
#[path = "../asm_io.rs"]
mod asm_io;
#[path = "../asm_target.rs"]
mod asm_target;
#[allow(dead_code)]
#[path = "../dos_image.rs"]
mod dos_image;
#[allow(dead_code)]
#[path = "../targets/i386/mod.rs"]
mod i386;
use asm_target::{select as cpu, Codec as Cpu};
#[path = "../as8b/assemble.rs"]
mod assemble;
#[path = "../targets/m68k/assemble.rs"]
mod m68k;
#[path = "../targets/mc6809/assemble.rs"]
mod mc6809;
#[path = "../targets/mos6502/assemble.rs"]
mod mos6502;
#[path = "../targets/z80/assemble.rs"]
mod z80;

#[cfg(test)]
#[path = "../targets/m68k/disassemble.rs"]
mod m68k_decoder;
#[cfg(test)]
#[path = "../targets/mc6809/disassemble.rs"]
mod mc6809_decoder;
#[cfg(test)]
#[path = "../targets/mos6502/disassemble.rs"]
mod mos_decoder;
#[cfg(test)]
#[path = "../targets/z80/disassemble.rs"]
mod z80_decoder;

use std::{
    env, fs,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

const HELP: &str = "as8b — assemble a flat binary, DOS MZ or Commodore PRG from a da8b listing
Usage: as8b [--target CPU] [--format raw|prg|mz] input.asm [-o output.bin|output.prg]
  --target, --cpu CPU   Override the leading ; CPU: header
  --format raw|prg|mz   Override the leading ; Format: header (or output .prg extension)
  --list-targets        List available and reserved CPU identifiers
  -o, --output FILE     Default input name with .bin/.prg extension, or - for stdout
Supports one origin, instructions, labels, bytes, words and 32-bit longs.";

fn detect_format(source: &str) -> Result<Option<asm_io::Format>, String> {
    let mut selected = None;
    for line in source.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let Some(comment) = line.strip_prefix(';') else {
            break;
        };
        if let Some((key, value)) = comment.split_once(':') {
            if key.trim().eq_ignore_ascii_case("format") {
                let fmt = asm_io::parse_format(value)?;
                if selected.is_some_and(|s| s != fmt) {
                    return Err("conflicting Format headers".into());
                }
                selected = Some(fmt);
            }
        }
    }
    Ok(selected)
}

fn detect(source: &str) -> Result<Cpu, String> {
    let mut selected = None;
    for line in source.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let Some(comment) = line.strip_prefix(';') else {
            break;
        };
        if let Some((key, value)) = comment.split_once(':') {
            if key.trim().eq_ignore_ascii_case("cpu") {
                let chip = cpu(value)?;
                if selected.is_some_and(|s| s != chip) {
                    return Err("conflicting CPU headers".into());
                }
                selected = Some(chip);
            }
        }
    }
    selected.ok_or_else(|| {
        "missing CPU header, add '; CPU: <id>' at the top or pass --target".to_string()
    })
}

fn number(text: &str) -> Result<u16, String> {
    let value = if let Some(hex) = text.strip_prefix('$').or_else(|| text.strip_prefix("0x")) {
        u16::from_str_radix(hex, 16)
    } else {
        text.parse()
    };
    value.map_err(|_| format!("unknown label or invalid 16-bit number '{text}'"))
}

fn number32(text: &str) -> Result<u32, String> {
    let value = if let Some(hex) = text.strip_prefix('$').or_else(|| text.strip_prefix("0x")) {
        u32::from_str_radix(hex, 16)
    } else {
        text.parse()
    };
    value.map_err(|_| format!("unknown label or invalid 32-bit number '{text}'"))
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let (mut input, mut output, mut target, mut format) = (None, None, None, None);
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
                println!("as8b {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--target" | "--cpu" => target = Some(cpu(&value()?)?),
            "--format" => format = Some(asm_io::parse_format(&value()?)?),
            "-o" | "--output" => output = Some(PathBuf::from(value()?)),
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            _ if input.is_none() => input = Some(PathBuf::from(arg)),
            _ if output.is_none() => output = Some(PathBuf::from(arg)),
            _ => return Err("expected one input and one output".into()),
        }
    }
    let input = input.ok_or(HELP)?;
    let source = fs::read_to_string(&input).map_err(|e| format!("{}: {e}", input.display()))?;
    let source = source.trim_start_matches('\u{feff}');
    let target = match target {
        Some(chip) => chip,
        None => detect(source)?,
    };
    let format = match format {
        Some(fmt) => fmt,
        None => detect_format(source)?.unwrap_or_else(|| {
            if output.as_deref().is_some_and(asm_io::is_prg_path) {
                asm_io::Format::Prg
            } else {
                asm_io::Format::Bin
            }
        }),
    };
    if format == asm_io::Format::Prg && target.target().addressing != asm_target::Addressing::Flat16
    {
        return Err("PRG format requires a 16-bit target".into());
    }
    let output = output.unwrap_or_else(|| {
        input.with_extension(match format {
            asm_io::Format::Bin | asm_io::Format::Mz => "bin",
            asm_io::Format::Prg => "prg",
        })
    });
    if asm_io::same_file(&input, &output) {
        return Err("use different input and output files".into());
    }
    let (origin, binary) =
        assemble::assemble(source, target).map_err(|e| format!("{}: {e}", input.display()))?;
    let bytes = match format {
        asm_io::Format::Bin => binary,
        asm_io::Format::Mz => {
            if target != Cpu::I386 || origin != 0 {
                return Err("MZ requires --target 386 and origin zero".into());
            }
            dos_image::parse(&binary)?;
            binary
        }
        asm_io::Format::Prg => asm_io::encode_prg(origin as u16, &binary),
    };
    if output.as_os_str() == "-" {
        io::stdout()
            .lock()
            .write_all(&bytes)
            .map_err(|e| e.to_string())?;
    } else {
        fs::write(&output, bytes).map_err(|e| format!("{}: {e}", output.display()))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("as8b: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assemble::assemble;

    #[test]
    fn header_must_be_metadata_before_the_first_statement() {
        assert_eq!(detect("\n; about\n ; cpu: Z80\norg $100"), Ok(Cpu::Z80));
        assert_eq!(detect("; CPU: 6502\n"), Ok(Cpu::Mos));
        assert_eq!(detect("; CPU: mc6809\n"), Ok(Cpu::Mc6809));
        assert_eq!(detect("; CPU: 68000\n"), Ok(Cpu::M68k));
        for text in [
            "; CPU: 8080",
            "; CPU: z80\n; CPU: 6502",
            "; notes: CPU: z80",
            "ret ; CPU: z80",
            "db 1\n; CPU: z80",
        ] {
            assert!(detect(text).is_err());
        }
    }
    #[test]
    fn resolve_both_directions_and_ignore_every_listing_byte_comment() {
        let src = "ORG $8000\nloop: JR NZ, end ; $8000 ff 01\ndb $01, 2\nend: jp loop\ndw end";
        assert_eq!(
            assemble(src, Cpu::Z80).unwrap(),
            (0x8000, vec![0x20, 2, 1, 2, 0xc3, 0, 0x80, 4, 0x80])
        );
        let src = ".org $0100\nloop: jsr last\nbne loop\nlast: RTS";
        assert_eq!(
            assemble(src, Cpu::Mos).unwrap(),
            (0x0100, vec![0x20, 5, 1, 0xd0, 0xfb, 0x60])
        );
        let src = "org $03a000\nloop: bsr.w done\ndbf d0,loop\ndc.l done\ndone: rts";
        assert_eq!(
            assemble(src, Cpu::M68k).unwrap(),
            (
                0x03a000,
                vec![
                    0x61, 0x00, 0x00, 0x0a, // bsr.w $03a00c
                    0x51, 0xc8, 0xff, 0xfa, // dbf d0,$03a000
                    0x00, 0x03, 0xa0, 0x0c, // dc.l $03a00c
                    0x4e, 0x75, // rts
                ]
            )
        );
    }
    #[test]
    fn no_unknown_symbols_or_truncated_addresses() {
        for src in [
            "dw missing",
            "jp nowhere",
            "db 256",
            "org $ffff\ndw 42",
            "first: ret\nfirst: inc c",
            "org 4\norg 5\nret",
            "jr $4000",
            "; nothing",
        ] {
            assert!(assemble(src, Cpu::Z80).is_err(), "{src}");
        }
    }
}
