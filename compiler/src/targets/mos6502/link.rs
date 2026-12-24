//! Assemble/link a flat native image, with explicit RAM initialization and a
//! machine-readable layout. ca65/ld65 are assemblers/linkers only; all C parsing,
//! optimization and instruction generation happen in this Rust compiler.
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

/// One contiguous portion of the hardware page, with an exclusive upper
/// bound. The first bytes hold the compiler registers, before any globals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZeroPage {
    start: usize,
    end: usize,
}

impl ZeroPage {
    pub(super) const SCRATCH: usize = 21;

    pub fn new(start: usize, end: usize) -> Result<Self, String> {
        if start >= end || end > 0x100 {
            return Err("zero-page range must satisfy 0 <= START < END <= 256".into());
        }
        if end - start < Self::SCRATCH {
            return Err(format!(
                "zero-page range needs at least {} bytes for scratch",
                Self::SCRATCH
            ));
        }
        Ok(Self { start, end })
    }

    /// ca65 aligns the segment to the strictest object in it. Pay for
    /// any leading padding before deciding whether an object fits.
    pub(super) fn available(self, alignment: usize) -> usize {
        self.end.saturating_sub(aligned(self.start, alignment))
    }
}

impl Default for ZeroPage {
    fn default() -> Self {
        Self {
            start: 0x40,
            end: 0xf0,
        }
    }
}

fn command(tool: &str, args: &[&Path]) -> Result<String, String> {
    let output = Command::new(tool)
        .args(args)
        .output()
        .map_err(|e| format!("{tool}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "{tool} failed ({}): {}{}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
fn quoted(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

#[derive(Clone, Copy, Debug)]
struct Segment {
    size: usize,
    alignment: usize,
}

fn segments(text: &str) -> Result<BTreeMap<String, Segment>, String> {
    let mut result = BTreeMap::new();
    let mut name = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("Name:") {
            name = Some(value.trim().trim_matches('"').to_string());
        } else if let Some(value) = line.strip_prefix("Size:") {
            if let Some(name) = name.as_ref() {
                result.insert(
                    name.clone(),
                    Segment {
                        size: value
                            .trim()
                            .parse()
                            .map_err(|_| "invalid od65 segment size")?,
                        alignment: 1,
                    },
                );
            }
        } else if let Some(value) = line.strip_prefix("Alignment:") {
            if let Some(segment) = name.as_ref().and_then(|name| result.get_mut(name)) {
                let alignment: usize = value
                    .trim()
                    .parse()
                    .map_err(|_| "invalid od65 segment alignment")?;
                if !alignment.is_power_of_two() || alignment > 0x10000 {
                    return Err("invalid od65 segment alignment".into());
                }
                segment.alignment = alignment;
            }
        }
    }
    if !result.contains_key("CODE") {
        return Err("od65 did not report a CODE segment".into());
    }
    Ok(result)
}

fn aligned(value: usize, alignment: usize) -> usize {
    (value + alignment - 1) & !(alignment - 1)
}
fn labels(text: &str) -> BTreeMap<String, u16> {
    let mut result = BTreeMap::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        if words.next() != Some("al") {
            continue;
        }
        if let (Some(value), Some(name)) = (words.next(), words.next()) {
            if let Ok(value) = u16::from_str_radix(value, 16) {
                result.insert(name.trim_start_matches('.').to_string(), value);
            }
        }
    }
    result
}
fn json_string(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Write a raw ROM image at `output`, its RAM initializer, ca65 source/object,
/// linker map/labels/configuration, and JSON manifest. The image exports
/// callable functions. Platform code supplies startup and device I/O.
/// Image paths inside the manifest are relative to its containing directory.
pub fn build(assembly: &str, output: &Path, roots: &[String]) -> Result<String, String> {
    build_with_size(assembly, output, roots).map(|(report, _)| report)
}

/// Return the assembled CODE size, including any shorter zero-page operands.
pub fn build_with_size(
    assembly: &str,
    output: &Path,
    roots: &[String],
) -> Result<(String, usize), String> {
    build_in(assembly, output, roots, ZeroPage::default())
}

/// Link with the same zero-page range used for instruction selection.
/// The object file provides an independent check on the final extent.
pub fn build_in(
    assembly: &str,
    output: &Path,
    roots: &[String],
    page: ZeroPage,
) -> Result<(String, usize), String> {
    // The emitted ca65 CPU directive travels with the assembly, including
    // when a library caller links it outside the CLI. Both CPUs use the
    // same 16-bit flat layout. Skip comments and keep legacy input defaulting
    // to the NMOS 6502 when no CPU directive is present.
    let declared_cpu = assembly.lines().find_map(|line| {
        let code = line.split(';').next().unwrap_or_default().trim();
        let (op, cpu) = code.split_once(char::is_whitespace)?;
        op.eq_ignore_ascii_case(".setcpu").then(|| cpu.trim())
    });
    let (cpu, target, abi) = if declared_cpu == Some("\"65816\"") {
        (
            "65816",
            "w65c816",
            "static, nonrecursive, nonreentrant, bank zero near JSR/RTS, native mode E=0, M=X=1, D=DBR=PBR=0, decimal clear on entry and exit, exported __argN and __result storage",
        )
    } else {
        (
            "6502",
            "nmos6502",
            "static, nonrecursive, nonreentrant; binary-mode entry; exported __argN and __result storage",
        )
    };
    if output
        .extension()
        .is_none_or(|extension| extension != "bin")
    {
        return Err("native link output must be a .bin path".into());
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let asm = output.with_extension("asm");
    let object = output.with_extension("o");
    let config = output.with_extension("cfg");
    let map = output.with_extension("map");
    let label_file = output.with_extension("lbl");
    let data = output.with_extension("data.bin");
    let manifest = output.with_extension("json");
    // A failed rebuild must not attach a previous success manifest to partial
    // or new artifacts from this build attempt.
    match fs::remove_file(&manifest) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", manifest.display())),
    }
    // Keep the saved source independently reassemblable, including the
    // layout choice. Assembly for external linkers defaults to BSS frames.
    let mut text = String::new();
    if assembly.contains("__cc8b_zp_bss_end:") {
        text.push_str("CC8B_ZP_GLOBALS = 1\n");
    }
    if assembly.contains(".ifdef CC8B_ZP_FRAMES\n") {
        text.push_str("CC8B_ZP_FRAMES = 1\n");
    }
    text.push_str(assembly);
    fs::write(&asm, text).map_err(|e| e.to_string())?;
    command("ca65", &[&asm, Path::new("-o"), &object])?;
    let segments = segments(&command("od65", &[Path::new("--dump-segments"), &object])?)?;
    let size = |name: &str| segments.get(name).map_or(0, |segment| segment.size);
    let alignment = |name: &str| segments.get(name).map_or(1, |segment| segment.alignment);
    for (name, segment) in &segments {
        if segment.size > 0x10000 {
            return Err(format!("native segment '{name}' exceeds 64 KiB"));
        }
        if segment.size != 0
            && !matches!(
                name.as_str(),
                "CODE" | "RODATA" | "DATA" | "BSS" | "ZEROPAGE"
            )
        {
            return Err(format!("unsupported native segment '{name}'"));
        }
    }
    let data_size = size("DATA");
    let bss_size = size("BSS");
    let code_size = size("CODE");
    let rodata_size = size("RODATA");
    let ram_start = 0x0200usize;
    let data_origin = aligned(ram_start, alignment("DATA"));
    let bss_origin = aligned(data_origin + data_size, alignment("BSS"));
    let ram_end = bss_origin + bss_size;
    let origin = aligned(ram_end, 256.max(alignment("CODE")));
    let rodata_origin = aligned(origin + code_size, alignment("RODATA"));
    let rom_end = rodata_origin + rodata_size;
    let end = 0xfffeusize;
    if origin >= end || rom_end > end {
        return Err(format!("native image does not fit flat {cpu} memory: CODE={code_size}, RODATA={rodata_size}, DATA={data_size}, BSS={bss_size}; ROM starts ${origin:04x}, {} bytes available",end.saturating_sub(origin)));
    }
    let zp_start = page.start;
    let zp_size = page.end - zp_start;
    let zp_origin = aligned(zp_start, alignment("ZEROPAGE"));
    if zp_origin + size("ZEROPAGE") > page.end {
        return Err(format!(
            "native zero-page scratch exceeds ${zp_start:02x}..${:02x}",
            page.end - 1
        ));
    }
    // Explicit segment starts make object alignment part of the image layout,
    // including padding between CODE and RODATA and between DATA and BSS.
    let cfg=format!("MEMORY {{\n ZP: start=${zp_start:04X},size=${zp_size:04X},type=rw,file=\"\";\n RAM: start=$0200,size=${:04X},type=rw,file=\"{}\";\n ROM: start=${origin:04X},size=${:04X},type=ro,file=%O;\n}}\nSEGMENTS {{\n ZEROPAGE: load=ZP,type=zp,start=${zp_origin:04X};\n DATA: load=RAM,type=rw,start=${data_origin:04X};\n BSS: load=RAM,type=bss,start=${bss_origin:04X};\n CODE: load=ROM,type=ro,start=${origin:04X};\n RODATA: load=ROM,type=ro,start=${rodata_origin:04X};\n}}\n",origin-ram_start,quoted(&data),end-origin);
    fs::write(&config, cfg).map_err(|e| e.to_string())?;
    command(
        "ld65",
        &[
            Path::new("-C"),
            &config,
            Path::new("-o"),
            output,
            Path::new("-m"),
            &map,
            Path::new("-Ln"),
            &label_file,
            &object,
        ],
    )?;
    let rom_bytes = fs::metadata(output).map_err(|e| e.to_string())?.len();
    let initialized_ram_bytes = fs::metadata(&data).map_err(|e| e.to_string())?.len();
    let symbols = labels(&fs::read_to_string(&label_file).map_err(|e| e.to_string())?);
    let image_name = output
        .file_name()
        .ok_or("native output needs a filename")?
        .to_string_lossy();
    let data_name = data
        .file_name()
        .ok_or("native RAM initializer needs a filename")?
        .to_string_lossy();
    // Only the persistent user globals require initialization. In particular
    // the ABI argument area must not be reset on each call.
    let zp_bss = usize::from(*symbols.get("__cc8b_zp_bss_start").unwrap_or(&0));
    let zp_end = usize::from(*symbols.get("__cc8b_zp_bss_end").unwrap_or(&0));
    if zp_bss != zp_end
        && !(zp_origin <= zp_bss && zp_bss < zp_end && zp_end <= zp_origin + size("ZEROPAGE"))
    {
        return Err("invalid zero-page BSS bounds".into());
    }
    let mut fields = vec![
        format!("  \"target\": \"{target}\""),
        format!("  \"rom_image\": {}", json_string(&image_name)),
        format!("  \"rom_origin\": {origin}"),
        format!("  \"rom_bytes\": {rom_bytes}"),
        format!("  \"ram_origin\": {ram_start}"),
        format!("  \"ram_bytes\": {}", origin - ram_start),
        format!("  \"initialized_ram_bytes\": {initialized_ram_bytes}"),
        format!("  \"code_bytes\": {code_size}"),
        format!("  \"rodata_origin\": {rodata_origin}"),
        format!("  \"rodata_bytes\": {rodata_size}"),
        format!("  \"bss_origin\": {bss_origin}"),
        format!("  \"bss_bytes\": {bss_size}"),
        format!("  \"zero_page_bss_origin\": {zp_bss}"),
        format!("  \"zero_page_bss_bytes\": {}", zp_end - zp_bss),
        format!("  \"zero_page_origin\": {zp_origin}"),
        format!("  \"zero_page_bytes\": {}", size("ZEROPAGE")),
        format!("  \"ram_initializer\": {}", json_string(&data_name)),
        format!("  \"abi\": {}", json_string(abi)),
    ];
    let mut exported = Vec::new();
    for root in roots {
        let address = symbols
            .get(root)
            .ok_or_else(|| format!("missing linked root '{root}'"))?;
        let mut entries = vec![format!("\"entry\": {address}")];
        for (name, address) in &symbols {
            if name.starts_with(&format!("{root}__arg")) || name == &format!("{root}__result") {
                entries.push(format!("{}: {address}", json_string(name)));
            }
        }
        exported.push(format!(
            "    {}: {{{}}}",
            json_string(root),
            entries.join(", ")
        ));
    }
    fields.push(format!("  \"exports\": {{\n{}\n  }}", exported.join(",\n")));
    fs::write(&manifest, format!("{{\n{}\n}}\n", fields.join(",\n"))).map_err(|e| e.to_string())?;
    Ok((format!("linked {}: CODE {code_size}, RODATA {rodata_size}, BSS {bss_size}, DATA {data_size}, ZP {}; ROM ${origin:04x}..${:04x} (end exclusive); layout {}",output.display(),size("ZEROPAGE"),origin as u64+rom_bytes,manifest.display()),code_size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join(format!(
                    "native link {}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn output(&self) -> PathBuf {
            self.0.join("core.bin")
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn parses_assembler_sizes_and_linked_symbol_names() {
        let got = segments(
            "Name: \"CODE\"\nSize: 123\nAlignment: 1\nName: \"BSS\"\nSize: 45\nAlignment: 128\n",
        )
        .unwrap();
        assert_eq!(got["CODE"].size, 123);
        assert_eq!(got["BSS"].size, 45);
        assert_eq!(got["BSS"].alignment, 128);
        assert!(segments("Name: \"CODE\"\nSize: 1\nAlignment: 3\n").is_err());
        assert_eq!(
            labels("al 001234 .entry\nal 000234 .entry__arg0\n")["entry"],
            0x1234
        );
    }

    #[test]
    fn links_aligned_segments_and_reports_actual_image_padding() {
        let fixture = Fixture::new();
        let output = fixture.output();
        let assembly = r#"
.setcpu "6502"
.segment "ZEROPAGE"
.res 23
.segment "DATA"
.export initial
initial: .byte $12,$34,$56
.segment "BSS"
.align 128
.export state, entry__arg0, entry__result
state: .res 1
entry__arg0: .res 2
entry__result: .res 4
.segment "CODE"
.export entry
entry: rts
.segment "RODATA"
.align 128
.export table
table: .byte $ab
"#;
        build(assembly, &output, &["entry".into()]).unwrap();
        let symbols = labels(&fs::read_to_string(output.with_extension("lbl")).unwrap());
        assert_eq!(symbols["initial"], 0x200);
        assert_eq!(symbols["state"], 0x280);
        assert_eq!(symbols["entry"], 0x300);
        assert_eq!(symbols["table"], 0x380);
        let rom = fs::read(&output).unwrap();
        assert_eq!(rom.len(), 129);
        assert_eq!(rom[0], 0x60);
        assert_eq!(rom[128], 0xab);
        assert_eq!(
            fs::read(output.with_extension("data.bin")).unwrap(),
            [0x12, 0x34, 0x56]
        );
        let manifest = fs::read_to_string(output.with_extension("json")).unwrap();
        assert!(manifest.contains("\"target\": \"nmos6502\""));
        assert!(manifest.contains("\"rom_bytes\": 129"));
        assert!(manifest.contains("\"initialized_ram_bytes\": 3"));
        assert!(manifest.contains("\"rom_image\": \"core.bin\""));
        assert!(manifest.contains("\"ram_initializer\": \"core.data.bin\""));
        assert!(manifest.contains("\"zero_page_origin\": 64"));
        assert!(manifest.contains("\"entry__arg0\": 641"));
        assert!(manifest.contains("\"entry__result\": 643"));
    }

    #[test]
    fn links_65816_in_bank_zero_with_native_near_abi() {
        let fixture = Fixture::new();
        let output = fixture.output();
        let source = r#"
; Bank zero direct page and static argument slots.
.setcpu "65816" ; 8-bit accumulator and index registers at entry
.segment "ZEROPAGE"
.res 1
.segment "DATA"
.byte $aa
.segment "BSS"
.export entry__arg0, entry__result
entry__arg0: .res 2
entry__result: .res 2
.segment "CODE"
.export entry
entry:
    rep #$20
    .a16
    lda #$1234
    sep #$20
    .a8
    rts
"#;
        let (_, size) = build_with_size(source, &output, &["entry".into()]).unwrap();
        assert_eq!(size, 8);
        assert_eq!(
            fs::read(&output).unwrap(),
            [0xc2, 0x20, 0xa9, 0x34, 0x12, 0xe2, 0x20, 0x60]
        );
        assert_eq!(fs::read(output.with_extension("data.bin")).unwrap(), [0xaa]);
        let manifest = fs::read_to_string(output.with_extension("json")).unwrap();
        for expected in [
            "\"target\": \"w65c816\"",
            "\"entry\": 768",
            "\"entry__arg0\": 513",
            "\"entry__result\": 515",
            "\"zero_page_bytes\": 1",
            "JSR/RTS",
            "E=0",
            "M=X=1",
            "D=DBR=PBR=0",
            "decimal clear on entry and exit",
        ] {
            assert!(manifest.contains(expected), "{expected}: {manifest}");
        }
    }

    #[test]
    fn links_a_core_without_ram_or_read_only_data() {
        let fixture = Fixture::new();
        let output = fixture.output();
        build(
            "; .setcpu \"65816\"\n.export entry\n.segment \"CODE\"\nentry: rts\n",
            &output,
            &["entry".into()],
        )
        .unwrap();
        assert_eq!(fs::read(&output).unwrap(), [0x60]);
        assert!(fs::read(output.with_extension("data.bin"))
            .unwrap()
            .is_empty());
        let manifest = fs::read_to_string(output.with_extension("json")).unwrap();
        assert!(manifest.contains("\"target\": \"nmos6502\""));
        assert!(manifest.contains("\"rom_origin\": 512"));
        assert!(manifest.contains("\"ram_bytes\": 0"));
    }

    #[test]
    fn rejects_images_that_only_overflow_after_alignment() {
        let fixture = Fixture::new();
        let error = build(
            ".segment \"CODE\"\n.res $fd7f\n.segment \"RODATA\"\n.align 128\n.res 127\n",
            &fixture.output(),
            &[],
        )
        .unwrap_err();
        assert!(error.contains("does not fit flat 6502 memory"), "{error}");
        assert!(!fixture.output().exists());
        let error = build(
            ".setcpu \"65816\"\n.segment \"CODE\"\n.res $ff00\n",
            &fixture.output(),
            &[],
        )
        .unwrap_err();
        assert!(error.contains("does not fit flat 65816 memory"), "{error}");
        assert!(!fixture.output().exists());
    }

    #[test]
    fn rejects_unsupported_segments_zero_page_overflow_and_missing_exports() {
        let fixture = Fixture::new();
        for (source, expected) in [
            (
                ".segment \"OTHER\"\n.byte 1\n",
                "unsupported native segment 'OTHER'",
            ),
            (".segment \"ZEROPAGE\"\n.res $b1\n", "zero-page scratch"),
            (".segment \"CODE\"\nrts\n", "missing linked root 'entry'"),
        ] {
            let error = build(source, &fixture.output(), &["entry".into()]).unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert!(!fixture.output().with_extension("json").exists());
        }
        assert!(build("", &fixture.0.join("core.asm"), &[])
            .unwrap_err()
            .contains(".bin path"));
    }

    #[test]
    fn a_failed_rebuild_invalidates_the_previous_success_manifest() {
        let fixture = Fixture::new();
        let source = ".export entry\n.segment \"CODE\"\nentry: rts\n";
        build(source, &fixture.output(), &["entry".into()]).unwrap();
        assert!(fixture.output().with_extension("json").exists());
        let error = build(source, &fixture.output(), &["missing".into()]).unwrap_err();
        assert!(error.contains("missing linked root 'missing'"));
        assert!(!fixture.output().with_extension("json").exists());
        assert!(command("eightbit-no-such-assembler-tool", &[])
            .unwrap_err()
            .contains("eightbit-no-such-assembler-tool"));
    }
}
