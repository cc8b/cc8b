//! The Z80 image boundary is checked independently of instruction lowering.
mod z80_support;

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

fn assemble_board(program: &str) -> z80_support::Cpu {
    use std::process::Command;

    let fixture = Fixture::new();
    let source = fixture.0.join("board.asm");
    let binary = fixture.output();
    fs::write(&source, program).unwrap();
    let result = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
        .arg("--bin")
        .arg(source)
        .arg(&binary)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let image = fs::read(binary).unwrap();
    z80_support::Cpu::new(&image, 0)
}

fn execute_restarts(plan: &eightbit_c::z80::backend::RestartLayout) -> z80_support::Cpu {
    use std::fmt::Write;

    let mut program = String::from("    org 0\n");
    for (address, body) in &plan.vectors {
        write!(program, "    defs {address}-$,0\n{body}").unwrap();
    }
    write!(program, "    defs $40-$,0\n{}", plan.module).unwrap();
    let mut cpu = assemble_board(&program);
    cpu.call(0x40).unwrap();
    cpu
}

#[test]
fn board_restarts_use_only_profitable_unreserved_vectors_and_preserve_returns() {
    use eightbit_c::profile::Profile;
    use eightbit_c::z80::backend::{place_restart_calls, NativeOutput};

    let calls = |name: &str, count| format!("    call __eb_fn_{name}\n").repeat(count);
    let output = NativeOutput {
        assembly: format!(
            "__cc8b_code_start:\n__eb_fn_main:\n    ld a,1\n{}    ret\n\
             __eb_fn_warm:\n{}    call z,__eb_fn_step\n    ret\n\
             __eb_fn_hot:\n{}    ret\n\
             __eb_fn_step:\n    inc a\n    ret\n__eb_fn_other:\n    dec a\n    ret\n\
             __cc8b_code_end:\n",
            calls("step", 6),
            calls("other", 4),
            calls("other", 8),
        ),
        frames: BTreeMap::new(),
        ram_bytes: 0,
    };
    let profile = Profile::train([("hot", 100)]);
    for invalid in [&[0u8][..], &[16, 16], &[9], &[64]] {
        assert!(place_restart_calls(&output, invalid, &profile).is_err());
    }
    let unchanged = place_restart_calls(&output, &[], &profile).unwrap();
    assert_eq!(unchanged.module, output.assembly);
    let plan = place_restart_calls(&output, &[0x28, 0x10], &profile).unwrap();
    assert_eq!(plan.vectors.len(), 1);
    assert_eq!(plan.vectors[&0x10], "    jp __eb_fn_step\n");
    assert_eq!(plan.module.matches("rst $10").count(), 6);
    assert!(plan.module.contains("call z,__eb_fn_step"));
    assert_eq!(plan.module.matches("call __eb_fn_other").count(), 12);

    let cpu = execute_restarts(&plan);
    assert_eq!(cpu.a, 7);
    assert_eq!(cpu.sp, 0xfffe);
    assert_eq!(cpu.cycles, 7 + 6 * (11 + 10 + 4 + 10) + 10);
}

#[test]
fn restart_selection_keeps_a_loaded_predicate_and_its_branch_inline() {
    use eightbit_c::z80::backend::{place_restart_calls, NativeOutput};
    let plan = |test: &str, consumer: &str| {
        let block = format!("    ld a,31\n    {test}\n    {consumer}\n");
        let image = NativeOutput {
            assembly: format!(
                "__cc8b_stack_required equ 32\n__cc8b_code_start:\n__eb_fn_main:\n{}    ret\n__cc8b_code_end:\n",
                block.repeat(10)
            ),
            frames: BTreeMap::new(),
            ram_bytes: 0,
        };
        place_restart_calls(&image, &[8, 16], &Default::default()).unwrap()
    };
    let adjacent = plan("cp 30", "ret z");
    assert!(adjacent.vectors.is_empty());
    assert!(adjacent.module.contains("stack_required equ 32"));
    assert_eq!(execute_restarts(&adjacent).cycles, 10 * (7 + 7 + 5) + 10);
    assert!(plan("bit 2,a", "ret z").vectors.is_empty());
    for test in ["or a", "dec a", "inc a"] {
        assert!(plan(test, "ret nz").vectors.is_empty());
    }
    assert_eq!(plan("bit 2,b", "ret z").vectors.len(), 1);
    let unused = plan("cp 30", "or a");
    // Without a branch the whole block fits in one restart.
    assert_eq!(unused.vectors.len(), 1);
    assert_eq!(unused.module.matches("rst $08").count(), 10);
    assert_eq!(
        unused.vectors[&8],
        "    ld a,31\n    cp 30\n    or a\n    ret\n"
    );
    assert_eq!(execute_restarts(&unused).a, 31);
}

#[test]
fn restart_instruction_respects_the_stack_limit_hot_paths_and_live_flags() {
    use eightbit_c::profile::Profile;
    use eightbit_c::z80::backend::{place_restart_calls, NativeOutput};

    let plan = |stack: &str, count| {
        // Keep each load at a separate entry so this tests the threshold
        // for one instruction, even with multi-instruction extraction.
        let loads = |name: &str, n| {
            (0..n)
                .map(|i| format!("entry_{name}_{i}:\n    ld a,31\n"))
                .collect::<String>()
        };
        let output = NativeOutput {
            assembly: format!(
                "__cc8b_stack_required equ {stack}\n__cc8b_code_start:\n\
                 __eb_fn_main:\n    scf\n{}    adc a,0\n    ret\n\
                 __eb_fn_hot:\n{}    ret\n__cc8b_code_end:\n",
                loads("main", count),
                loads("hot", 20),
            ),
            frames: BTreeMap::new(),
            ram_bytes: 0,
        };
        place_restart_calls(&output, &[8], &Profile::train([("hot", 50)])).unwrap()
    };
    for bound in ["255", "0254", "254\r", "254\n__cc8b_stack_required equ 254"] {
        assert!(plan(bound, 9).vectors.is_empty());
    }
    assert!(plan("254", 8).vectors.is_empty());
    let selected = plan("254", 9);
    assert!(selected
        .module
        .starts_with("__cc8b_stack_required equ 256\n"));
    assert_eq!(selected.vectors[&8], "    ld a,31\n    ret\n");
    assert_eq!(selected.module.matches("rst $08").count(), 9);
    assert_eq!(selected.module.matches("ld a,31").count(), 20);

    let cpu = execute_restarts(&selected);
    assert_eq!(cpu.a, 32);
    assert_eq!(cpu.sp, 0xfffe);
    assert_eq!(cpu.cycles, 4 + 9 * (11 + 7 + 10) + 7 + 10);
}

#[test]
fn restart_runs_respect_internal_overlap_and_reprice_shared_prefixes() {
    use eightbit_c::z80::backend::{place_restart_calls, NativeOutput};
    let blocks = |name: &str, n, body: &str| {
        (0..n)
            .map(|i| format!("block_{name}_{i}:\n{body}"))
            .collect::<String>()
    };
    let prefix = "    ld e,a\n    ld d,0\n    add hl,de\n";
    let image = NativeOutput {
        assembly: format!(
            "__cc8b_stack_required equ 0\n__cc8b_code_start:\n__eb_fn_main:\n    ld hl,0\n    ld a,1\n{}{}{}    ret\n__cc8b_code_end:\n",
            blocks("full", 10, &format!("{prefix}    inc a\n")),
            blocks("short", 2, prefix),
            blocks("repeat", 1, &"    inc a\n".repeat(15)),
        ),
        frames: BTreeMap::new(),
        ram_bytes: 0,
    };
    let plan = place_restart_calls(&image, &[8, 16, 24], &Default::default()).unwrap();
    assert_eq!(plan.vectors.len(), 2);
    assert_eq!(plan.vectors[&8], format!("{prefix}    inc a\n    ret\n"));
    assert_eq!(
        plan.vectors[&16],
        format!("{}    ret\n", "    inc a\n".repeat(7))
    );
    assert_eq!(plan.module.matches(prefix).count(), 2);
    assert!(plan.module.contains("stack_required equ 2\n"));
    let cpu = execute_restarts(&plan);
    assert_eq!(cpu.a, 26);
    assert_eq!(cpu.hl(), 77);
    assert_eq!(cpu.sp, 0xfffe);
}

#[test]
fn restart_runs_charge_loop_and_caller_frequency() {
    use eightbit_c::z80::backend::{place_restart_calls, NativeOutput};
    let plan = |calls, body: &str| {
        let blocks = (0..10)
            .map(|i| format!("__eb_label_cycle_{i}:\n{body}    djnz __eb_label_cycle_{i}\n"))
            .collect::<String>();
        let image = NativeOutput {
            assembly: format!(
                "__cc8b_stack_required equ 2\n__cc8b_code_start:\n__eb_fn_main:\n{}    ret\n\
                 __eb_fn_scan:\n{blocks}    ret\n__cc8b_code_end:\n",
                "    call __eb_fn_scan\n".repeat(calls)
            ),
            frames: BTreeMap::new(),
            ram_bytes: 0,
        };
        place_restart_calls(&image, &[8], &Default::default()).unwrap()
    };
    let load = "    ld hl,1234\n";
    assert!(plan(1, load).vectors.is_empty());
    let address = "    ld e,a\n    ld d,0\n    add hl,de\n";
    assert_eq!(plan(1, address).vectors[&8], format!("{address}    ret\n"));
    assert!(plan(2, address).vectors.is_empty());
}

#[test]
fn equal_restart_savings_favor_a_direct_leaf_over_a_jump() {
    use eightbit_c::z80::backend::{place_restart_calls, NativeOutput};

    // The extra entry keeps the leaf in the module. Both candidates therefore
    // save two bytes per site, and the function sorts first by symbol name.
    let plan = |calls| {
        let output = NativeOutput {
            assembly: format!(
                "__cc8b_code_start:\n__eb_fn_main:\n    xor a\n{}{}    ret\n\
                 __eb_fn_step:\n    inc a\n    ret\n\
                 __eb_fn_alternate:\n    jp __eb_z80_outline_0\n\
                 __eb_z80_outline_0:\n    inc a\n    ret\n__cc8b_code_end:\n",
                "    call __eb_fn_step\n".repeat(calls),
                "    call __eb_z80_outline_0\n".repeat(6),
            ),
            frames: BTreeMap::new(),
            ram_bytes: 0,
        };
        place_restart_calls(&output, &[8], &Default::default()).unwrap()
    };
    let tied = plan(6);
    assert_eq!(tied.vectors[&8], "    inc a\n    ret\n");
    let cpu = execute_restarts(&tied);
    assert_eq!(cpu.a, 12);
    assert_eq!(cpu.cycles, 4 + 6 * (17 + 4 + 10) + 6 * (11 + 4 + 10) + 10);
    let larger = plan(7);
    assert_eq!(larger.vectors[&8], "    jp __eb_fn_step\n");
    assert_eq!(execute_restarts(&larger).a, 13);
}

#[test]
fn restart_leaf_expands_only_bounded_position_independent_callees() {
    use eightbit_c::z80::backend::{place_restart_calls, NativeOutput};

    let plan = |inner: &str| {
        let output = NativeOutput {
            assembly: format!(
                "__cc8b_code_start:\n__eb_fn_main:\n{}    ret\n\
                 __eb_z80_outline_0:\n    call __eb_z80_outline_1\n    ld a,(hl)\n    ret\n\
                 __eb_z80_outline_1:\n{inner}    ret\n__cc8b_code_end:\n",
                "    call __eb_z80_outline_0\n".repeat(6),
            ),
            frames: BTreeMap::new(),
            ram_bytes: 0,
        };
        place_restart_calls(&output, &[8], &Default::default()).unwrap()
    };
    let fits = plan("    ld hl,23\n    ld de,7\n");
    assert_eq!(
        fits.vectors[&8],
        "    ld hl,23\n    ld de,7\n    ld a,(hl)\n    ret\n"
    );
    assert!(!fits.module.contains("__eb_z80_outline_0"));
    for inner in [
        "    ld hl,23\n    ld de,7\n    add hl,de\n",
        "    call __eb_z80_outline_0\n",
        "    ld hl,0\n    add hl,sp\n",
        "    jr $+2\n",
    ] {
        let fallback = plan(inner);
        assert_eq!(fallback.vectors[&8], "    jp __eb_z80_outline_0\n");
        assert!(fallback.module.contains("__eb_z80_outline_0:"));
    }
}

#[test]
fn vector_leaf_moves_only_if_other_paths_cannot_reach_it() {
    use eightbit_c::z80::backend::{place_restart_calls, NativeOutput};

    let calls = "    call __eb_z80_outline_0\n".repeat(5);
    let leaf = "    ld hl,42\n    ld de,10\n    add hl,de\n    ret\n";
    let plan = |preceding: &str, body: &str| {
        let output = NativeOutput {
            assembly: format!(
                "__cc8b_code_start:\n__eb_fn_tick:\n{calls}{preceding}\
                 __eb_z80_outline_0:\n{body}__cc8b_code_end:\n"
            ),
            frames: BTreeMap::new(),
            ram_bytes: 0,
        };
        place_restart_calls(&output, &[8], &Default::default()).unwrap()
    };
    let moved = plan("    ret\n", leaf);
    assert_eq!(moved.vectors[&8], leaf);
    assert!(!moved.module.contains("__eb_z80_outline_0"));
    assert_eq!(moved.module.matches("rst $08").count(), 5);
    for edge in ["", "    jr z,__eb_z80_outline_0\n    ret\n"] {
        let shared = plan(edge, leaf);
        assert_eq!(shared.vectors[&8], leaf);
        assert!(shared.module.contains("__eb_z80_outline_0:"));
    }
    for prefix in ["    nop\n", "    jr target\n", "    push bc\n", "other:\n"] {
        let jumped = plan("    ret\n", &format!("{prefix}{leaf}"));
        assert_eq!(jumped.vectors[&8], "    jp __eb_z80_outline_0\n");
        assert!(jumped.module.contains("__eb_z80_outline_0:"));
    }
}

#[test]
fn fixed_window_read_cancels_only_the_matching_origin() {
    use eightbit_c::c99;
    use eightbit_c::z80::backend::{emit_rom_module, EmitOptions, RomLayout};

    let program = c99::compile(
        "#include <stdint.h>\nuint8_t window[1024];
         uint8_t read_window(uint16_t p) {
             if (p >= 0x8000u && p < 0x8400u)
                 return window[(uint16_t)(p - 0x8000u)];
             return 0;
         }",
        &[],
        &["read_window".into()],
        true,
    )
    .unwrap();
    let emit = |base: u16| {
        let map = RomLayout {
            ram: 0x9000..0x9100,
            fixed_bss: BTreeMap::from([("window".into(), base..base + 1024)]),
        };
        emit_rom_module(&program, EmitOptions::default(), &Default::default(), map)
            .unwrap()
            .assembly
    };
    let direct = emit(0x8000);
    assert!(direct.contains("ld a,(hl)"), "{direct}");
    assert!(
        !direct.contains("sbc hl,") && !direct.contains("add hl,"),
        "{direct}"
    );
    let relocated = emit(0x8400);
    assert!(relocated.contains("add hl,"), "{relocated}");
}

#[test]
fn page_offset_requires_a_proven_bound_at_the_final_ram_address() {
    use eightbit_c::c99;
    use eightbit_c::z80::backend::{emit_rom_module, emit_with_layout, EmitOptions, RomLayout};
    use z80_support::Access;

    let program = c99::compile(
        "#include <stdint.h>\nuint8_t table[64];
         uint8_t fetch(uint8_t i) { return table[(i & 31u) * 2u]; }",
        &[],
        &["fetch".into()],
        true,
    )
    .unwrap();
    let flat = emit_with_layout(&program, EmitOptions::default())
        .unwrap()
        .assembly;
    assert!(
        flat.contains("ld h,2") && !flat.contains("add hl,"),
        "{flat}"
    );

    // Offset 62 reaches exactly the last byte of one page at $80c1.
    // Moving the same object by one byte makes a low-byte add unsafe.
    for (base, pinned, fits) in [
        (0x80c1u16, true, true),
        (0x80c2, true, false),
        (0x8100, false, true),
    ] {
        let layout = if pinned {
            RomLayout {
                ram: 0x9000..0x9100,
                fixed_bss: BTreeMap::from([("table".into(), base..base + 64)]),
            }
        } else {
            RomLayout {
                ram: base..base + 256,
                fixed_bss: BTreeMap::new(),
            }
        };
        let assembly = emit_rom_module(
            &program,
            EmitOptions::default(),
            &Default::default(),
            layout,
        )
        .unwrap()
        .assembly;
        assert_eq!(!assembly.contains("add hl,"), fits, "{assembly}");
        let mut cpu = assemble_board(&format!(
            "    org 0\n    ld a,($9300)\n    ld (__eb_arg_fetch_0),a\n    call __eb_fn_fetch\n    ld a,(__eb_result_fetch)\n    ret\n{assembly}"
        ));
        cpu.allow_memory(0x8000, 0x1400);
        cpu.trace(base, 64);
        for i in 0..64 {
            cpu.memory[usize::from(base) + i] = (i as u8) ^ 0x5a;
        }
        for i in 0..=u8::MAX {
            cpu.memory[0x9300] = i;
            cpu.call(0).unwrap();
            let offset = (i & 31) * 2;
            let address = base + u16::from(offset);
            let value = offset ^ 0x5a;
            assert_eq!(cpu.accesses, [Access::Read { address, value }]);
            assert_eq!(cpu.a, value);
        }
    }
}

#[test]
fn board_module_allocates_frames_away_from_named_ram_windows() {
    use eightbit_c::c99;
    use eightbit_c::z80::backend::{emit_rom_module, emit_with_layout, EmitOptions, RomLayout};

    let p = c99::compile(
        "#include <stdint.h>\nuint8_t layer[8], shade[8], state[16], seed = 1;
         void tick(uint8_t i) { layer[i & 7] = shade[i & 7]; state[i & 15] = seed++; }",
        &[],
        &["tick".into()],
        true,
    )
    .unwrap();
    let board = RomLayout {
        ram: 0x9000..0x9100,
        fixed_bss: BTreeMap::from([
            ("layer".into(), 0x8000..0x8008),
            ("shade".into(), 0x8008..0x8010),
        ]),
    };
    let emit = |map| emit_rom_module(&p, EmitOptions::default(), &Default::default(), map);
    let module = emit(board.clone()).unwrap();
    assert!(!module.assembly.contains("    org "));
    for (name, addr) in [("layer", 0x8000), ("shade", 0x8008), ("seed", 0x9000)] {
        assert!(module
            .assembly
            .contains(&format!("__eb_obj_{name} equ {addr}\n")));
    }
    let flat = emit_with_layout(&p, EmitOptions::default()).unwrap();
    assert!(flat.assembly.contains("__cc8b_ram_origin equ 512\n"));
    assert_eq!(module.ram_bytes + 16, flat.ram_bytes);
    let mut exact = board.clone();
    exact.ram.end = exact.ram.start + module.ram_bytes as u16;
    assert!(emit(exact.clone()).is_ok());
    exact.ram.end -= 1;
    assert!(matches!(emit(exact), Err(e) if e.contains("only")));

    for (name, range, reason) in [
        ("missing", 0x8400..0x8401, "unknown"),
        ("seed", 0x8400..0x8401, "zero-initialized"),
        ("shade", 0x8007..0x800f, "overlapping"),
        ("shade", 0x8ff9..0x9001, "overlapping"),
        ("shade", 0x8100..0x8107, "size"),
        ("shade", 0x8100..0x8109, "size"),
    ] {
        let mut invalid = board.clone();
        invalid.fixed_bss.insert(name.into(), range);
        assert!(
            matches!(emit(invalid), Err(e) if e.contains(reason)),
            "{name}: {reason}"
        );
    }
}
