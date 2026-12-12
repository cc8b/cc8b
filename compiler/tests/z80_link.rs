//! The Z80 image boundary is checked independently of instruction lowering.
use eightbit_c::z80::link;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "z80 link {} {}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn output(&self) -> PathBuf {
        self.0.join("test core.bin")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
fn labels(output: &Path) -> BTreeMap<String, u16> {
    fs::read_to_string(output.with_extension("lbl"))
        .unwrap()
        .lines()
        .map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            assert_eq!(fields.len(), 3);
            assert_eq!(fields[0], "al");
            (
                fields[2].trim_start_matches('.').to_owned(),
                u16::from_str_radix(fields[1], 16).unwrap(),
            )
        })
        .collect()
}
fn field(manifest: &str, name: &str) -> usize {
    manifest
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|value| value.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
const SOURCE: &str = r#"
__cc8b_ram_origin equ 0x200
__cc8b_ram_end equ 0x214
__cc8b_data_origin equ 0x200
__cc8b_data_end equ 0x202
__cc8b_bss_origin equ 0x202
__cc8b_bss_end equ 0x214
initial equ 0x200
entry__arg0 equ 0x202
entry__result equ 0x204
org 0x300
__cc8b_code_start:
__eb_fn_entry: ld hl,table
ld a,(hl)
ret
__cc8b_code_end:
__cc8b_rodata_start:
table: db 0xab,0xcd
__cc8b_rodata_end:
__cc8b_data_image_start:
dw table
__cc8b_data_image_end:
"#;

#[test]
fn linked_layout_splits_initializers_and_resolves_forward_relocations() {
    let fixture = Fixture::new();
    let output = fixture.output();
    let report = link::build(SOURCE, &output, &["entry".into()]).unwrap();
    assert!(report.contains("Z80 CODE 5, RODATA 2, BSS 18, DATA 2"));
    assert_eq!(
        fs::read(&output).unwrap(),
        [0x21, 0x05, 0x03, 0x7e, 0xc9, 0xab, 0xcd]
    );
    assert_eq!(
        fs::read(output.with_extension("data.bin")).unwrap(),
        [0x05, 0x03]
    );
    let symbols = labels(&output);
    assert_eq!(symbols["entry"], 0x300);
    assert_eq!(symbols["__eb_fn_entry"], 0x300);
    assert_eq!(symbols["entry__arg0"], 0x202);
    assert_eq!(symbols["entry__result"], 0x204);
    assert_eq!(symbols["table"], 0x305);
    let manifest = fs::read_to_string(output.with_extension("json")).unwrap();
    assert!(manifest.contains("\"target\": \"z80\""));
    for (name, value) in [
        ("ram_origin", 512),
        ("ram_bytes", 256),
        ("rom_origin", 768),
        ("rom_bytes", 7),
        ("code_bytes", 5),
        ("rodata_bytes", 2),
        ("data_bytes", 2),
        ("initialized_ram_bytes", 2),
        ("bss_bytes", 18),
        ("zero_page_bytes", 0),
        ("stack_origin", 65280),
        ("stack_bytes", 256),
    ] {
        assert_eq!(field(&manifest, name), value, "{name}");
    }
    assert!(manifest.contains("\"ram_initializer\": \"test core.data.bin\""));
    assert_eq!(
        fs::read_to_string(output.with_extension("asm")).unwrap(),
        SOURCE
    );
    assert_eq!(
        fs::read_dir(&fixture.0).unwrap().count(),
        5,
        "no assembler temporaries leak"
    );
}

#[test]
fn zero_initialized_ram_does_not_add_binary_payload() {
    let fixture = Fixture::new();
    let output = fixture.output();
    let source = SOURCE
        .replace("__cc8b_data_end equ 0x202", "__cc8b_data_end equ 0x200")
        .replace("__cc8b_bss_origin equ 0x202", "__cc8b_bss_origin equ 0x200")
        .replace("dw table\n", "");
    link::build(&source, &output, &["entry".into()]).unwrap();
    assert_eq!(fs::read(&output).unwrap().len(), 7);
    assert!(fs::read(output.with_extension("data.bin"))
        .unwrap()
        .is_empty());
    let manifest = fs::read_to_string(output.with_extension("json")).unwrap();
    assert_eq!(field(&manifest, "bss_bytes"), 20);
    assert_eq!(field(&manifest, "initialized_ram_bytes"), 0);
}

#[test]
fn c_names_reserved_by_pasmo_remain_valid_export_names() {
    let fixture = Fixture::new();
    let output = fixture.output();
    for name in ["a", "add", "c", "hl", "call", "entry"] {
        let source = SOURCE.replace("entry", name);
        link::build(&source, &output, &[name.into()]).unwrap();
        assert_eq!(labels(&output)[name], 0x300);
        let manifest = fs::read_to_string(output.with_extension("json")).unwrap();
        assert!(manifest.contains(&format!("\"{name}\": {{\"entry\": 768")));
    }
}

#[test]
fn logical_global_aliases_preserve_data_and_readonly_addresses() {
    let fixture = Fixture::new();
    let output = fixture.output();
    let source = SOURCE
        .replace("initial equ", "__eb_obj_a equ")
        .replace("table", "__eb_obj_table");
    link::build(&source, &output, &["entry".into()]).unwrap();
    let symbols = labels(&output);
    assert_eq!(symbols["a"], 0x200);
    assert_eq!(symbols["__eb_obj_a"], 0x200);
    assert_eq!(symbols["table"], 0x305);
    assert_eq!(symbols["__eb_obj_table"], 0x305);
    for collision in [
        "__eb_obj_entry equ 0x200\n",
        "__eb_obj_initial equ 0x201\n",
        "__eb_obj___eb_obj_initial equ 0x201\n__eb_obj_initial equ 0x200\n",
        "__eb_obj___eb_obj___eb_obj_initial equ 0x201\n__eb_obj___eb_obj_initial equ 0x200\n",
    ] {
        assert!(link::build(
            &format!("{SOURCE}\n{collision}"),
            &output,
            &["entry".into()]
        )
        .unwrap_err()
        .contains("conflicting"));
        assert!(!output.with_extension("json").exists());
    }
}

#[test]
fn namespaced_abi_symbols_export_compatible_names_without_assembly_aliases() {
    let fixture = Fixture::new();
    let output = fixture.output();
    let source = SOURCE
        .replace("entry__arg0", "__eb_arg_entry_1_0")
        .replace("entry__result", "__eb_result_entry_1")
        .replace("__eb_fn_entry", "__eb_fn_entry_1");
    let source = format!("{source}\n__eb_arg_helper_2 equ 0x206\n__eb_result_helper equ 0x208\n");
    link::build(&source, &output, &["entry_1".into()]).unwrap();
    let symbols = labels(&output);
    assert_eq!(symbols["entry_1__arg0"], 0x202);
    assert_eq!(symbols["entry_1__result"], 0x204);
    assert_eq!(symbols["helper__arg2"], 0x206);
    assert_eq!(symbols["helper__result"], 0x208);
    let manifest = fs::read_to_string(output.with_extension("json")).unwrap();
    assert!(manifest.contains("\"entry_1__arg0\": 514"));
    assert!(manifest.contains("\"entry_1__result\": 516"));
    assert!(!manifest.contains("helper__"));
    for invalid in [
        "__eb_obj_entry_1__result equ 0x200\n",
        "__eb_obj_entry_1__arg0 equ 0x200\n",
        "__eb_obj___eb_result_entry_1 equ 0x200\n",
        "__eb_arg_entry_1_x equ 0x200\n",
        "__eb_result_ equ 0x200\n",
    ] {
        assert!(link::build(
            &format!("{source}\n{invalid}"),
            &output,
            &["entry_1".into()]
        )
        .is_err());
        assert!(!output.with_extension("json").exists());
    }
}

#[test]
fn assembler_and_layout_failures_remove_stale_manifest_and_preserve_old_images() {
    let fixture = Fixture::new();
    let output = fixture.output();
    let cases = [
        SOURCE.replace("ld hl,table", "not_an_instruction"),
        SOURCE.replace("__cc8b_ram_end equ 0x214\n", ""),
        SOURCE.replace("__cc8b_ram_end equ 0x214", "__cc8b_ram_end equ 0x500"),
        SOURCE.replace("__cc8b_data_end equ 0x202", "__cc8b_data_end equ 0x203"),
        SOURCE.replace("__cc8b_bss_end equ 0x214", "__cc8b_bss_end equ 0x100"),
        SOURCE.replace("__cc8b_ram_origin equ 0x200", "__cc8b_ram_origin equ 0x100"),
        SOURCE.replace("entry__arg0 equ 0x202", "entry__arg0 equ 0x600"),
        SOURCE.replace("dw table", "db 1"),
        SOURCE
            .replace("org 0x300", "org 0xfef0")
            .replace("ret\n", "ret\ndefs 32\n"),
        SOURCE.replace("ret\n", "ret\ndefs 65530\n"),
        SOURCE
            .replace("ret\n", "ret\norg 0x600\n")
            .replace("__cc8b_code_end:", "__cc8b_code_end equ 0x305"),
    ];
    for source in cases {
        link::build(SOURCE, &output, &["entry".into()]).unwrap();
        let old_rom = fs::read(&output).unwrap();
        let old_data = fs::read(output.with_extension("data.bin")).unwrap();
        let error = link::build(&source, &output, &["entry".into()]).unwrap_err();
        assert!(!error.is_empty());
        assert!(!output.with_extension("json").exists(), "{error}");
        assert_eq!(fs::read(&output).unwrap(), old_rom);
        assert_eq!(
            fs::read(output.with_extension("data.bin")).unwrap(),
            old_data
        );
    }
}

#[test]
fn missing_or_noncode_roots_cannot_publish_success() {
    let fixture = Fixture::new();
    let output = fixture.output();
    for root in ["missing", "table", "initial"] {
        link::build(SOURCE, &output, &["entry".into()]).unwrap();
        assert!(link::build(SOURCE, &output, &[root.into()]).is_err());
        assert!(!output.with_extension("json").exists());
    }
}

#[test]
fn wrong_output_extension_is_rejected_without_touching_source() {
    let fixture = Fixture::new();
    let output = fixture.0.join("source.asm");
    fs::write(&output, "keep this source").unwrap();
    assert!(link::build(SOURCE, &output, &["entry".into()])
        .unwrap_err()
        .contains(".bin"));
    assert_eq!(fs::read_to_string(output).unwrap(), "keep this source");
}

#[test]
fn rom_can_end_at_stack_boundary_but_cannot_consume_stack() {
    let fixture = Fixture::new();
    let output = fixture.output();
    // Seven ROM bytes end exactly at $ff00; the two DATA bytes appended by
    // the assembler are an initializer file, not resident stack contents.
    let source = SOURCE.replace("org 0x300", "org 0xfef9");
    link::build(&source, &output, &["entry".into()]).unwrap();
    assert_eq!(fs::read(&output).unwrap().len(), 7);
    assert_eq!(
        fs::read(output.with_extension("data.bin")).unwrap(),
        [0xfe, 0xfe]
    );
    assert_eq!(
        field(
            &fs::read_to_string(output.with_extension("json")).unwrap(),
            "rom_origin"
        ),
        0xfef9
    );
    let error = link::build(
        &source.replace("org 0xfef9", "org 0xfefa"),
        &output,
        &["entry".into()],
    )
    .unwrap_err();
    assert!(error.contains("$ff00"));
    assert!(!output.with_extension("json").exists());
}

#[test]
fn stack_requirements_are_exposed_and_must_fit_reserved_space() {
    let fixture = Fixture::new();
    let output = fixture.output();
    for required in [40, 256] {
        let source = format!(
            "{SOURCE}\n__cc8b_stack_required equ {required}\n__cc8b_stack_caller_allowance equ 16\n"
        );
        link::build(&source, &output, &["entry".into()]).unwrap();
        let manifest = fs::read_to_string(output.with_extension("json")).unwrap();
        assert_eq!(field(&manifest, "stack_required"), required);
        assert_eq!(field(&manifest, "stack_caller_allowance"), 16);
    }
    for invalid in [
        "__cc8b_stack_required equ 257\n__cc8b_stack_caller_allowance equ 16\n",
        "__cc8b_stack_required equ 40\n__cc8b_stack_caller_allowance equ 41\n",
        "__cc8b_stack_required equ 40\n",
        "__cc8b_stack_caller_allowance equ 16\n",
    ] {
        link::build(SOURCE, &output, &["entry".into()]).unwrap();
        let error =
            link::build(&format!("{SOURCE}\n{invalid}"), &output, &["entry".into()]).unwrap_err();
        assert!(error.contains("stack"));
        assert!(!output.with_extension("json").exists());
    }
}

#[test]
#[cfg(unix)]
fn filenames_are_json_escaped_and_assembler_arguments_are_literal() {
    let fixture = Fixture::new();
    let output = fixture.0.join("quoted\"line\n.bin");
    link::build(SOURCE, &output, &["entry".into()]).unwrap();
    let manifest = fs::read_to_string(output.with_extension("json")).unwrap();
    assert!(manifest.contains("\"rom_image\": \"quoted\\\"line\\n.bin\""));
    assert!(manifest.contains("\"ram_initializer\": \"quoted\\\"line\\n.data.bin\""));
    assert_eq!(fs::read(output).unwrap().len(), 7);
}
