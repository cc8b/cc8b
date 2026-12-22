//! Shared file checks for the native assembler and disassembler.
#[cfg(unix)]
use std::fs;
use std::path::{Path, PathBuf};

// Canonicalize the parent as well, since two not-yet-created outputs can
// refer to the same file, for example via a symlink to a directory.
fn resolved(path: &Path) -> PathBuf {
    if let Ok(existing) = path.canonicalize() {
        return existing;
    }
    if let Some(name) = path.file_name() {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(dir) = parent.canonicalize() {
            return dir.join(name);
        }
    }
    path.to_owned()
}

pub(super) fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    if let (Ok(a), Ok(b)) = (fs::metadata(a), fs::metadata(b)) {
        use std::os::unix::fs::MetadataExt;
        return a.ino() == b.ino() && a.dev() == b.dev();
    }
    resolved(a) == resolved(b)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Format {
    #[default]
    Bin,
    Prg,
    Mz,
}

pub(super) fn parse_format(name: &str) -> Result<Format, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "raw" | "bin" => Ok(Format::Bin),
        "prg" => Ok(Format::Prg),
        "mz" => Ok(Format::Mz),
        other => Err(format!(
            "unknown image format '{other}', expected raw, prg or mz"
        )),
    }
}

pub(super) fn is_prg_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("prg"))
}

#[allow(dead_code)]
pub(super) fn parse_prg(bytes: &[u8]) -> Result<(u16, &[u8]), String> {
    if bytes.len() < 3 {
        return Err(
            "PRG image requires a 2-byte load address and at least one payload byte".into(),
        );
    }
    Ok((u16::from_le_bytes([bytes[0], bytes[1]]), &bytes[2..]))
}

#[allow(dead_code)]
pub(super) fn encode_prg(origin: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + payload.len());
    out.extend_from_slice(&origin.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Detect a Commodore BASIC stub (linked lines containing a decimal SYS token)
/// at the start of a PRG payload. Returns `(stub_bytes, entry_address)`.
#[allow(dead_code)]
pub(super) fn basic_sys_stub(origin: u16, payload: &[u8]) -> Option<(usize, u16)> {
    let mut pos = 0usize;
    let mut sys_target: Option<u16> = None;
    for _ in 0..16 {
        if pos + 2 > payload.len() {
            return None;
        }
        let next = u16::from_le_bytes([payload[pos], payload[pos + 1]]);
        if next == 0 {
            let stub_len = pos + 2;
            let target = sys_target?;
            let target_off = usize::from(target.checked_sub(origin)?);
            return (target_off >= stub_len && target_off < payload.len())
                .then_some((stub_len, target));
        }
        if pos + 5 > payload.len() {
            return None;
        }
        let next_off = usize::from(next.checked_sub(origin)?);
        if next_off <= pos + 4 || next_off > payload.len() || payload[next_off - 1] != 0 {
            return None;
        }
        let line = &payload[pos + 4..next_off - 1];
        if sys_target.is_none() {
            if let Some(idx) = line.iter().position(|&b| b == 0x9e) {
                let mut rest = &line[idx + 1..];
                while let Some((&b, tail)) = rest.split_first() {
                    if b == b' ' || b == b'(' {
                        rest = tail;
                    } else {
                        break;
                    }
                }
                let digits_len = rest.iter().take_while(|b| b.is_ascii_digit()).count();
                if digits_len > 0 {
                    let digits = std::str::from_utf8(&rest[..digits_len]).ok()?;
                    if let Ok(addr) = digits.parse::<u16>() {
                        sys_target = Some(addr);
                    }
                }
            }
        }
        pos = next_off;
        // Packed C64 stubs sometimes point the BASIC link directly to machine code
        // without a trailing 00 00 BASIC program terminator.
        if let Some(target) = sys_target {
            if usize::from(target.wrapping_sub(origin)) == pos
                && target >= origin
                && pos < payload.len()
            {
                return Some((pos, target));
            }
        }
    }
    None
}
