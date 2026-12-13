//! Assemble compiler-generated Z80 source with Pasmo and validate its flat layout.
//!
//! RAM labels are EQU values, so reservations never become ROM payload. The
//! assembler emits CODE, RODATA, then a copy of initialized RAM; the last part
//! becomes a separate initializer, not an extra resident ROM requirement.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const STACK_ORIGIN: usize = 0xff00;
const STACK_BYTES: usize = 0x100;
static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

struct Temporary(PathBuf);
impl Temporary {
    fn new() -> Result<Self, String> {
        for _ in 0..1024 {
            let path = std::env::temp_dir().join(format!(
                "cc8b-z80-link-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("{}: {error}", path.display())),
            }
        }
        Err("could not create a unique Z80 assembler work directory".into())
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn symbols(text: &str) -> Result<BTreeMap<String, usize>, String> {
    let mut result = BTreeMap::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let words: Vec<_> = line.split_whitespace().collect();
        if words.len() != 3 || !words[1].eq_ignore_ascii_case("equ") {
            return Err(format!("invalid Pasmo symbol record: {line}"));
        }
        let value = words[2]
            .strip_suffix('H')
            .or_else(|| words[2].strip_suffix('h'))
            .ok_or_else(|| format!("invalid Pasmo symbol value: {}", words[2]))?;
        let value = usize::from_str_radix(value, 16)
            .map_err(|_| format!("invalid Pasmo symbol value: {}", words[2]))?;
        if value > 0xffff {
            return Err(format!("Pasmo symbol '{}' exceeds 16-bit memory", words[0]));
        }
        if result.insert(words[0].into(), value).is_some() {
            return Err(format!("duplicate Pasmo symbol '{}'", words[0]));
        }
    }
    Ok(result)
}

#[derive(Debug)]
struct Layout {
    ram_origin: usize,
    ram_end: usize,
    data_origin: usize,
    data_end: usize,
    bss_origin: usize,
    bss_end: usize,
    code_start: usize,
    code_end: usize,
    rodata_start: usize,
    rodata_end: usize,
    data_image_start: usize,
    data_image_end: usize,
}
impl Layout {
    fn read(labels: &BTreeMap<String, usize>, image_bytes: usize) -> Result<Self, String> {
        let symbol = |suffix: &str| {
            let name = format!("__cc8b_{suffix}");
            labels
                .get(&name)
                .copied()
                .ok_or_else(|| format!("missing Z80 layout symbol '{name}'"))
        };
        let layout = Self {
            ram_origin: symbol("ram_origin")?,
            ram_end: symbol("ram_end")?,
            data_origin: symbol("data_origin")?,
            data_end: symbol("data_end")?,
            bss_origin: symbol("bss_origin")?,
            bss_end: symbol("bss_end")?,
            code_start: symbol("code_start")?,
            code_end: symbol("code_end")?,
            rodata_start: symbol("rodata_start")?,
            rodata_end: symbol("rodata_end")?,
            data_image_start: symbol("data_image_start")?,
            data_image_end: symbol("data_image_end")?,
        };
        // Pasmo arithmetic is 16-bit. Never subtract or slice until ordering
        // proves that no section-end expression wrapped through address zero.
        if layout.ram_origin != 0x0200
            || layout.data_origin != layout.ram_origin
            || layout.data_origin > layout.data_end
            || layout.data_end > layout.bss_origin
            || layout.bss_origin > layout.bss_end
            || layout.bss_end != layout.ram_end
            || layout.ram_end > layout.code_start
            || layout.code_start >= layout.code_end
            || layout.code_end != layout.rodata_start
            || layout.rodata_start > layout.rodata_end
            || layout.rodata_end != layout.data_image_start
            || layout.data_image_start > layout.data_image_end
            || layout.rodata_end > STACK_ORIGIN
        {
            return Err(format!("invalid or overflowing Z80 memory layout: {layout:?}; RAM/ROM must fit below $ff00"));
        }
        if layout.data_image_end - layout.data_image_start != layout.data_end - layout.data_origin {
            return Err("Z80 initialized RAM image length does not match DATA extent".into());
        }
        if layout.data_image_end - layout.code_start != image_bytes {
            return Err(format!("Z80 assembler image has {image_bytes} bytes, inconsistent with layout (possible wrap or extra ORG)"));
        }
        Ok(layout)
    }
    fn rom_bytes(&self) -> usize {
        self.rodata_end - self.code_start
    }
    fn code_bytes(&self) -> usize {
        self.code_end - self.code_start
    }
    fn rodata_bytes(&self) -> usize {
        self.rodata_end - self.rodata_start
    }
    fn data_bytes(&self) -> usize {
        self.data_end - self.data_origin
    }
    fn bss_bytes(&self) -> usize {
        self.bss_end - self.bss_origin
    }
}

fn json_string(value: &str) -> String {
    let mut result = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            ch if ch < ' ' => result.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => result.push(ch),
        }
    }
    result.push('"');
    result
}

/// Assemble a callable flat core, retaining `.asm`, normalized `.lbl`, `.json`
/// and `.data.bin` sidecars. Pasmo is an assembler, never a C compiler. Override
/// its executable with CC8B_PASMO when it is not named `pasmo` on PATH.
///
/// The caller must initialize DATA, zero BSS and provide a hardware stack in
/// $ff00..$ffff. A platform loader/video/audio adapter is deliberately separate.
pub fn build(assembly: &str, output: &Path, roots: &[String]) -> Result<String, String> {
    if output
        .extension()
        .is_none_or(|extension| extension != "bin")
    {
        return Err("native Z80 link output must be a .bin path".into());
    }
    if let Some(parent) = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let asm = output.with_extension("asm");
    let labels_path = output.with_extension("lbl");
    let data_path = output.with_extension("data.bin");
    let manifest = output.with_extension("json");
    // Never leave a success manifest attached to a failed new build. Final ROM
    // and DATA are replaced only after assembly, layout and exports validate.
    match fs::remove_file(&manifest) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", manifest.display())),
    }
    fs::write(&asm, assembly).map_err(|error| format!("{}: {error}", asm.display()))?;
    let temporary = Temporary::new()?;
    let full_image = temporary.0.join("image.bin");
    let raw_symbols = temporary.0.join("image.sym");
    let assembler = std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into());
    let assembled = Command::new(&assembler)
        .arg("--bin")
        .arg(&asm)
        .arg(&full_image)
        .arg(&raw_symbols)
        .output()
        .map_err(|error| {
            format!(
                "Pasmo assembler '{}': {error}; install Pasmo or set CC8B_PASMO",
                Path::new(&assembler).display()
            )
        })?;
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&assembled.stderr),
        String::from_utf8_lossy(&assembled.stdout)
    );
    if !assembled.status.success() || diagnostics.to_ascii_lowercase().contains("64kb limit") {
        return Err(format!(
            "Pasmo failed ({}): {diagnostics}",
            assembled.status
        ));
    }
    let image = fs::read(&full_image).map_err(|error| format!("Pasmo image: {error}"))?;
    let mut labels = symbols(
        &fs::read_to_string(&raw_symbols).map_err(|error| format!("Pasmo symbols: {error}"))?,
    )?;
    let layout = Layout::read(&labels, image.len())?;
    let stack = match (
        labels.get("__cc8b_stack_required"),
        labels.get("__cc8b_stack_caller_allowance"),
    ) {
        (None, None) => None,
        (Some(&required), Some(&allowance)) if required <= STACK_BYTES && allowance <= required => {
            Some((required, allowance))
        }
        _ => {
            return Err(
                "invalid Z80 stack requirement/allowance; reserved stack is 256 bytes".into(),
            )
        }
    };
    // Assembly uses disjoint namespaces for C objects, entries and ABI slots.
    // Keep their convenient public spellings in the debugger map only. Check
    // every alias against both actual symbols and earlier aliases so nested
    // reserved-looking names cannot silently replace another symbol.
    let mut aliases = Vec::new();
    for (name, &address) in &labels {
        if let Some(object) = name.strip_prefix("__eb_obj_") {
            aliases.push((object.to_owned(), address));
        } else if let Some(function) = name.strip_prefix("__eb_result_") {
            if function.is_empty() {
                return Err(format!("invalid Z80 result symbol '{name}'"));
            }
            aliases.push((format!("{function}__result"), address));
        } else if let Some(argument) = name.strip_prefix("__eb_arg_") {
            let Some((function, index)) = argument.rsplit_once('_') else {
                return Err(format!("invalid Z80 argument symbol '{name}'"));
            };
            if function.is_empty()
                || index.is_empty()
                || !index.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(format!("invalid Z80 argument symbol '{name}'"));
            }
            aliases.push((format!("{function}__arg{index}"), address));
        }
    }
    for (name, address) in aliases {
        if name.is_empty() || labels.get(&name).is_some_and(|&value| value != address) {
            return Err(format!("conflicting linked Z80 symbol alias '{name}'"));
        }
        labels.insert(name, address);
    }
    let mut exports = Vec::new();
    for root in roots {
        // C identifiers such as `a`, `add` and `c` are reserved by Pasmo. The
        // emitter always uses a prefixed entry; bare names appear only in this
        // normalized symbol file and the manifest, never assembler input.
        let entry = labels
            .get(&format!("__eb_fn_{root}"))
            .or_else(|| labels.get(root))
            .copied()
            .ok_or_else(|| format!("missing linked Z80 root '{root}'"))?;
        if !(layout.code_start..layout.code_end).contains(&entry) {
            return Err(format!("linked Z80 root '{root}' is outside CODE"));
        }
        if labels.get(root).is_some_and(|&value| value != entry) {
            return Err(format!("conflicting linked Z80 root alias '{root}'"));
        }
        labels.insert(root.clone(), entry);
        let mut fields = vec![format!("\"entry\": {entry}")];
        let argument_prefix = format!("{root}__arg");
        for (name, address) in &labels {
            let argument = name.strip_prefix(&argument_prefix).is_some_and(|suffix| {
                !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
            });
            if argument || name == &format!("{root}__result") {
                if !(layout.ram_origin..layout.ram_end).contains(address) {
                    return Err(format!("linked Z80 ABI slot '{name}' is outside RAM"));
                }
                fields.push(format!("{}: {address}", json_string(name)));
            }
        }
        exports.push(format!(
            "    {}: {{{}}}",
            json_string(root),
            fields.join(", ")
        ));
    }
    let image_name = output
        .file_name()
        .ok_or("native Z80 output needs a filename")?
        .to_string_lossy();
    let data_name = data_path
        .file_name()
        .ok_or("native Z80 initializer needs a filename")?
        .to_string_lossy();
    let mut fields = vec![
        "  \"target\": \"z80\"".into(),
        format!("  \"rom_image\": {}", json_string(&image_name)),
        format!("  \"rom_origin\": {}", layout.code_start),
        format!("  \"rom_bytes\": {}", layout.rom_bytes()),
        format!("  \"ram_origin\": {}", layout.ram_origin),
        format!("  \"ram_bytes\": {}", layout.code_start - layout.ram_origin),
        format!("  \"initialized_ram_bytes\": {}", layout.data_bytes()),
        format!("  \"data_origin\": {}", layout.data_origin),
        format!("  \"data_bytes\": {}", layout.data_bytes()),
        format!("  \"code_bytes\": {}", layout.code_bytes()),
        format!("  \"rodata_origin\": {}", layout.rodata_start),
        format!("  \"rodata_bytes\": {}", layout.rodata_bytes()),
        format!("  \"bss_origin\": {}", layout.bss_origin),
        format!("  \"bss_bytes\": {}", layout.bss_bytes()),
        "  \"zero_page_bss_origin\": 0".into(),
        "  \"zero_page_bss_bytes\": 0".into(),
        "  \"zero_page_origin\": 0".into(),
        "  \"zero_page_bytes\": 0".into(),
        format!("  \"stack_origin\": {STACK_ORIGIN}"),
        format!("  \"stack_bytes\": {STACK_BYTES}"),
        format!("  \"ram_initializer\": {}", json_string(&data_name)),
        "  \"abi\": \"static, nonrecursive, nonreentrant; exported __argN and __result storage; caller-owned stack at $ff00..$ffff\"".into(),
        format!("  \"exports\": {{\n{}\n  }}", exports.join(",\n")),
    ];
    if let Some((required, allowance)) = stack {
        fields.push(format!("  \"stack_required\": {required}"));
        fields.push(format!("  \"stack_caller_allowance\": {allowance}"));
    }
    let mut normalized = String::new();
    for (name, address) in &labels {
        normalized.push_str(&format!("al {address:06X} .{name}\n"));
    }
    fs::write(output, &image[..layout.rom_bytes()])
        .map_err(|error| format!("{}: {error}", output.display()))?;
    fs::write(&data_path, &image[layout.rom_bytes()..])
        .map_err(|error| format!("{}: {error}", data_path.display()))?;
    fs::write(&labels_path, normalized)
        .map_err(|error| format!("{}: {error}", labels_path.display()))?;
    // This is the final success marker; none of the earlier writes can leave a
    // manifest describing partially committed or failed output.
    fs::write(&manifest, format!("{{\n{}\n}}\n", fields.join(",\n")))
        .map_err(|error| format!("{}: {error}", manifest.display()))?;
    Ok(format!("linked {}: Z80 CODE {}, RODATA {}, BSS {}, DATA {}; ROM ${:04x}..${:04x} (end exclusive); layout {}",
        output.display(), layout.code_bytes(), layout.rodata_bytes(), layout.bss_bytes(), layout.data_bytes(), layout.code_start, layout.rodata_end, manifest.display()))
}

#[cfg(test)]
mod tests {
    use super::symbols;

    #[test]
    fn pasmo_symbol_parser_accepts_address_extremes_and_rejects_corrupt_records() {
        let labels = symbols("zero EQU 00000H\nlast equ 0ffffh\n\n").unwrap();
        assert_eq!(labels["zero"], 0);
        assert_eq!(labels["last"], 0xffff);
        for bad in [
            "entry EQU 10000H",
            "entry EQU 00100H\nentry EQU 00200H",
            "entry EQU 00100",
            "entry EQU gibberishH",
            "entry LABEL 00100H",
            "entry EQU 00100H trailing",
            "entry",
        ] {
            assert!(symbols(bad).is_err(), "accepted malformed symbols: {bad}");
        }
    }
}
