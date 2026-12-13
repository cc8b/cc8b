//! End-to-end CLI contract: parsing, diagnostics, I/O, and preservation on error.
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const BINARY: &str = env!("CARGO_BIN_EXE_cc8b");
const VALID: &str = "unsigned char answer(void) { return 42; }\n";
static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "eightbit cli tests {} {}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn run(&self, args: &[&str], input: Option<&str>) -> Output {
        let mut child = Command::new(BINARY)
            .current_dir(&self.0)
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(input) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        child.wait_with_output().unwrap()
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}
fn expect_success(output: &Output) {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        text(&output.stdout),
        text(&output.stderr)
    );
}
fn unchanged(path: &Path, expected: &str) {
    assert_eq!(fs::read_to_string(path).unwrap(), expected);
}

#[test]
fn help_version_and_missing_arguments_have_clear_exit_statuses() {
    let dir = Workspace::new();
    let help = dir.run(&["--help"], None);
    expect_success(&help);
    assert!(text(&help.stdout).contains("Usage:"));
    assert!(help.stderr.is_empty());
    let version = dir.run(&["--version"], None);
    expect_success(&version);
    assert!(text(&version.stdout).starts_with("cc8b "));
    for args in [
        vec![],
        vec!["one.c"],
        vec!["--target"],
        vec!["-o"],
        vec!["--unknown"],
    ] {
        let result = dir.run(&args, None);
        assert_eq!(result.status.code(), Some(2), "{args:?}");
        assert!(!result.stderr.is_empty());
        assert!(result.stdout.is_empty());
    }
}

#[test]
fn zero_parameter_function_compiles_with_spaces_in_paths() {
    let dir = Workspace::new();
    fs::write(dir.file("source file.c"), VALID).unwrap();
    let result = dir.run(
        &["--target", "6502", "source file.c", "output file.asm"],
        None,
    );
    expect_success(&result);
    assert!(result.stdout.is_empty());
    assert!(result.stderr.is_empty());
    let assembly = fs::read_to_string(dir.file("output file.asm")).unwrap();
    assert!(assembly.contains(".export _answer"));
    assert!(assembly.contains("lda #$2a"));
    assert!(assembly.contains("rts"));
    unchanged(&dir.file("source file.c"), VALID);
}

#[test]
fn stdin_stdout_and_stats_keep_machine_output_separate() {
    let dir = Workspace::new();
    let result = dir.run(&["--target=6502", "--stats", "-", "-o", "-"], Some(VALID));
    expect_success(&result);
    let assembly = text(&result.stdout);
    assert!(assembly.contains(".setcpu \"6502\""));
    assert!(assembly.contains(".proc _answer"));
    assert!(!assembly.contains("instruction bytes"));
    assert!(text(&result.stderr).contains("_answer: 3 instruction bytes; cycles 8"));
    assert!(text(&result.stderr).contains("2 static instructions"));
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
}

#[test]
fn malformed_and_unsupported_source_reports_original_location_and_preserves_output() {
    let dir = Workspace::new();
    let bad_sources = [
        "// leading comment\nunsigned char broken(void) {\n    return ;\n}\n",
        "unsigned char broken(unsigned char a) {\n    switch (a) { }\n    return 0;\n}\n",
        "unsigned char broken(void) {\n    return missing;\n}\n",
        "unsigned short broken(void) {\n    return 1u << 16;\n}\n",
    ];
    for source in bad_sources {
        fs::write(dir.file("broken.c"), source).unwrap();
        fs::write(dir.file("existing.asm"), "keep this assembly\n").unwrap();
        let result = dir.run(&["broken.c", "existing.asm"], None);
        assert_eq!(result.status.code(), Some(1));
        let diagnostic = text(&result.stderr);
        assert!(diagnostic.contains("broken.c:"), "{diagnostic}");
        // Each offending token is on an original line after the first.
        assert!(
            diagnostic.contains("broken.c:2:") || diagnostic.contains("broken.c:3:"),
            "{diagnostic}"
        );
        assert!(result.stdout.is_empty());
        unchanged(&dir.file("broken.c"), source);
        unchanged(&dir.file("existing.asm"), "keep this assembly\n");
    }
}

#[test]
fn invalid_targets_are_explicit_and_cannot_truncate_outputs() {
    let dir = Workspace::new();
    fs::write(dir.file("source.c"), VALID).unwrap();
    fs::write(dir.file("out.asm"), "untouched").unwrap();
    for target in ["6809", "8080", ""] {
        let result = dir.run(&["--target", target, "source.c", "out.asm"], None);
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
        assert!(text(&result.stderr).contains("unknown target"));
        unchanged(&dir.file("out.asm"), "untouched");
        unchanged(&dir.file("source.c"), VALID);
    }
}

#[test]
fn z80_target_uses_native_assembly_shared_preprocessing_and_link_layout() {
    let dir = Workspace::new();
    let source = "#include <cc8b.h>\nuint8_t data = VALUE; uint16_t answer(uint8_t n) { return (uint16_t)n + data; }";
    for target in ["z80", "Z80"] {
        let output = dir.run(&["--target", target, "-DVALUE=42", "-", "-"], Some(source));
        expect_success(&output);
        assert!(text(&output.stdout).contains("__eb_fn_answer"));
        assert!(!text(&output.stdout).contains(".setcpu"));
    }
    for opt in ["-O0", "-O1"] {
        let output = dir.run(
            &[
                "--target",
                "z80",
                "--whole-program",
                opt,
                "--link",
                "--entry",
                "answer",
                "-DVALUE=42",
                "-",
                "z80/core.bin",
            ],
            Some(source),
        );
        expect_success(&output);
        for extension in ["bin", "asm", "lbl", "data.bin", "json"] {
            assert!(dir.file(&format!("z80/core.{extension}")).exists());
        }
        let manifest = fs::read_to_string(dir.file("z80/core.json")).unwrap();
        assert!(manifest.contains("\"target\": \"z80\""));
        assert!(manifest.contains("\"answer\""));
        assert!(!fs::read(dir.file("z80/core.bin")).unwrap().is_empty());
        assert!(fs::read(dir.file("z80/core.data.bin"))
            .unwrap()
            .contains(&42));
    }
}

#[test]
fn z80_rejects_target_specific_options_and_preserves_source_sidecars() {
    let dir = Workspace::new();
    let source = "#include <cc8b.h>\nuint8_t answer(void) { return 42u; }";
    fs::write(dir.file("source.c"), source).unwrap();
    fs::write(dir.file("output.asm"), "preserved").unwrap();
    let output = dir.run(
        &[
            "--target",
            "z80",
            "--no-aggregate-copy",
            "source.c",
            "output.asm",
        ],
        None,
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).contains("--no-aggregate-copy requires the 6502/65816 backend"));
    unchanged(&dir.file("output.asm"), "preserved");
    for extension in ["asm", "lbl", "json", "data.bin"] {
        let input = format!("core.{extension}");
        fs::write(dir.file(&input), source).unwrap();
        let output = dir.run(&["--target", "z80", "--link", &input, "core.bin"], None);
        assert_eq!(output.status.code(), Some(2));
        unchanged(&dir.file(&input), source);
        assert!(!dir.file("core.bin").exists());
    }
}

#[test]
fn z80_register_options_link_each_profile_and_keep_public_memory_exports() {
    let dir = Workspace::new();
    let source = r#"
#include <cc8b.h>
uint8_t helper(uint8_t x, uint8_t n) {
    while (n != 0u) { x = (uint8_t)(x + n); --n; }
    return x;
}
uint8_t entry(uint8_t x) {
    uint8_t a = helper(x, 3u);
    return (uint8_t)(a + helper(x, 5u));
}
"#;
    let mut assemblies = Vec::new();
    for (index, flags) in [
        vec![],
        vec!["--no-register-abi"],
        vec!["--no-register-allocation"],
        vec!["--no-register-abi", "--no-register-allocation"],
        vec!["-O0"],
    ]
    .into_iter()
    .enumerate()
    {
        let output = format!("mode{index}.bin");
        let mut args = vec!["--target", "z80", "--link", "--entry", "entry"];
        args.extend(flags);
        args.extend(["-", &output]);
        expect_success(&dir.run(&args, Some(source)));
        let manifest = fs::read_to_string(dir.file(&format!("mode{index}.json"))).unwrap();
        assert!(manifest.contains("\"entry__arg0\""));
        assert!(manifest.contains("\"entry__result\""));
        assemblies.push(fs::read_to_string(dir.file(&format!("mode{index}.asm"))).unwrap());
    }
    assert_ne!(
        assemblies[0], assemblies[1],
        "private ABI option must reach code generation"
    );
    fs::write(dir.file("keep.asm"), "untouched").unwrap();
    let result = dir.run(
        &[
            "--target",
            "6502",
            "--whole-program",
            "--no-register-abi",
            "-",
            "keep.asm",
        ],
        Some(source),
    );
    assert_eq!(result.status.code(), Some(2));
    assert!(text(&result.stderr).contains("Z80-only"));
    unchanged(&dir.file("keep.asm"), "untouched");
}

#[test]
fn same_input_output_is_rejected_even_with_relative_alias() {
    let dir = Workspace::new();
    fs::write(dir.file("source.c"), VALID).unwrap();
    for output in ["source.c", "./source.c"] {
        let result = dir.run(&["source.c", output], None);
        assert_eq!(result.status.code(), Some(2));
        assert!(text(&result.stderr).contains("different files"));
        unchanged(&dir.file("source.c"), VALID);
    }
}

#[cfg(unix)]
#[test]
fn symlink_to_input_is_rejected_without_changing_link_or_source() {
    let dir = Workspace::new();
    fs::write(dir.file("source.c"), VALID).unwrap();
    std::os::unix::fs::symlink("source.c", dir.file("linked.asm")).unwrap();
    let result = dir.run(&["source.c", "-o", "linked.asm"], None);
    assert_eq!(result.status.code(), Some(2));
    assert!(text(&result.stderr).contains("different files"));
    unchanged(&dir.file("source.c"), VALID);
    assert_eq!(
        fs::read_link(dir.file("linked.asm")).unwrap(),
        PathBuf::from("source.c")
    );
}

#[test]
fn missing_input_and_backend_errors_preserve_existing_output() {
    let dir = Workspace::new();
    fs::write(dir.file("out.asm"), "untouched").unwrap();
    let missing = dir.run(&["missing.c", "out.asm"], None);
    assert_eq!(missing.status.code(), Some(1));
    assert!(text(&missing.stderr).contains("missing.c"));
    unchanged(&dir.file("out.asm"), "untouched");

    let params = (0..17)
        .map(|n| format!("unsigned short p{n}"))
        .collect::<Vec<_>>()
        .join(",");
    let source = format!("unsigned short wide({params}) {{ return p0; }}");
    fs::write(dir.file("wide.c"), &source).unwrap();
    let overflow = dir.run(&["wide.c", "out.asm"], None);
    assert_eq!(overflow.status.code(), Some(1));
    assert!(text(&overflow.stderr).contains("parameters exceed"));
    unchanged(&dir.file("wide.c"), &source);
    unchanged(&dir.file("out.asm"), "untouched");
}

#[test]
fn output_io_error_is_reported_and_does_not_modify_input() {
    let dir = Workspace::new();
    fs::write(dir.file("source.c"), VALID).unwrap();
    fs::create_dir(dir.file("directory.asm")).unwrap();
    let result = dir.run(&["source.c", "directory.asm"], None);
    assert_eq!(result.status.code(), Some(1));
    assert!(text(&result.stderr).contains("directory.asm"));
    assert!(dir.file("directory.asm").is_dir());
    unchanged(&dir.file("source.c"), VALID);
}

#[test]
fn option_separator_allows_dash_prefixed_file_names() {
    let dir = Workspace::new();
    fs::write(dir.file("-source.c"), VALID).unwrap();
    expect_success(&dir.run(&["--", "-source.c", "-output.asm"], None));
    assert!(dir.file("-output.asm").is_file());
}

#[test]
fn optimization_flag_controls_both_passes_and_reports_assembly_stage() {
    let dir = Workspace::new();
    let source = "unsigned char phase(unsigned char x) { return (x + (2 * 3)) & 3; }";
    let unoptimized = dir.run(&["-O0", "--stats", "-", "-"], Some(source));
    expect_success(&unoptimized);
    assert!(text(&unoptimized.stderr).contains("assembly removed 0 instructions"));
    let optimized = dir.run(&["-O1", "--stats", "-", "-"], Some(source));
    expect_success(&optimized);
    assert!(text(&optimized.stderr).contains("selected "));
    assert!(text(&optimized.stderr).contains("assembly removed "));
    // Better selection can make the peephole pass a no-op. The observable
    // contract is smaller final machine code, not a particular pass counter.
    assert!(function_bytes(&optimized, "phase") < function_bytes(&unoptimized, "phase"));
}

const SEARCH_SOURCE: &str = "word combine(word a, word b) {\n\
    word p = a + 1u; word q = b + 2u;\n\
    word r = a ^ 3u; word s = b ^ 4u;\n\
    return (p + q) ^ (r + s);\n\
}\n";

fn search_report<'a>(output: &'a Output, function: &str) -> &'a str {
    let prefix = format!("_{function} search:");
    text(&output.stderr)
        .lines()
        .find(|line| line.starts_with(&prefix))
        .unwrap_or_else(|| panic!("missing search report: {}", text(&output.stderr)))
}

fn reported_count(report: &str, label: &str) -> usize {
    report
        .split_once(label)
        .unwrap_or_else(|| panic!("missing {label:?} in {report}"))
        .0
        .split_whitespace()
        .last()
        .unwrap()
        .parse()
        .unwrap()
}

fn function_bytes(output: &Output, function: &str) -> usize {
    let prefix = format!("_{function}: ");
    text(&output.stderr)
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn invalid_search_options_preserve_source_and_existing_output() {
    let dir = Workspace::new();
    fs::write(dir.file("source.c"), SEARCH_SOURCE).unwrap();
    fs::write(dir.file("out.asm"), "keep existing assembly\n").unwrap();
    let cases = [
        vec!["--search", "unknown"],
        vec!["--search", ""],
        vec!["--search", "size", "--search-budget", "0"],
        vec!["--search", "size", "--search-budget", "100001"],
        vec!["--search", "size", "--search-budget", "-1"],
        vec!["--search", "size", "--search-budget", "not-a-number"],
        vec![
            "--search",
            "size",
            "--search-budget",
            "18446744073709551616",
        ],
        vec!["--search", "size", "--seed", "-1"],
        vec!["--search", "size", "--seed", "18446744073709551616"],
        vec!["--search-budget", "16"],
        vec!["--seed", "1"],
        vec!["--search", "size", "-O0"],
        vec!["-O0", "--search", "speed"],
        vec!["--search", "speed", "--no-opt"],
    ];
    for mut args in cases {
        args.extend(["source.c", "out.asm"]);
        let output = dir.run(&args, None);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
        unchanged(&dir.file("source.c"), SEARCH_SOURCE);
        unchanged(&dir.file("out.asm"), "keep existing assembly\n");
    }
    for flag in ["--search", "--search-budget", "--seed"] {
        let output = dir.run(&["source.c", "out.asm", flag], None);
        assert_eq!(output.status.code(), Some(2), "{flag}");
        assert!(!output.stderr.is_empty());
        unchanged(&dir.file("out.asm"), "keep existing assembly\n");
    }
}

#[test]
fn search_budget_one_keeps_ordinary_compilation_for_either_objective() {
    let dir = Workspace::new();
    let baseline = dir.run(&["-O1", "--stats", "-", "-"], Some(SEARCH_SOURCE));
    expect_success(&baseline);
    for objective in ["size", "speed"] {
        let searched = dir.run(
            &[
                "--search",
                objective,
                "--search-budget",
                "1",
                "--seed",
                "18446744073709551615",
                "--stats",
                "-",
                "-",
            ],
            Some(SEARCH_SOURCE),
        );
        expect_success(&searched);
        assert_eq!(searched.stdout, baseline.stdout, "{objective}");
        let report = search_report(&searched, "combine");
        assert_eq!(reported_count(report, " backend evaluations"), 1);
        assert_eq!(reported_count(report, " proposals"), 0);
        assert_eq!(reported_count(report, " rejected"), 0);
        assert!(report.contains(&format!("objective {objective}")));
    }
}

#[test]
fn seeded_search_is_reproducible_bounded_and_no_worse_than_baseline() {
    let dir = Workspace::new();
    let args = [
        "--search",
        "size",
        "--search-budget",
        "64",
        "--seed",
        "123",
        "--stats",
        "-",
        "-",
    ];
    let first = dir.run(&args, Some(SEARCH_SOURCE));
    let second = dir.run(&args, Some(SEARCH_SOURCE));
    expect_success(&first);
    expect_success(&second);
    assert_eq!(first.stdout, second.stdout);
    assert_eq!(first.stderr, second.stderr);
    assert!(!text(&first.stdout).contains("backend evaluations"));
    let report = search_report(&first, "combine");
    let evaluations = reported_count(report, " backend evaluations");
    assert!((2..=64).contains(&evaluations), "{report}");
    assert!(reported_count(report, " proposals") <= 64 * 8, "{report}");
    assert!(
        reported_count(report, " rejected") < evaluations,
        "{report}"
    );
    let baseline = dir.run(&["--stats", "-", "-"], Some(SEARCH_SOURCE));
    expect_success(&baseline);
    assert!(function_bytes(&first, "combine") <= function_bytes(&baseline, "combine"));
}

#[test]
fn speed_search_reports_before_and_after_cycles_matching_final_emission() {
    let dir = Workspace::new();
    // This byte expression has multiple instruction-selection candidates, so
    // the check covers the search-to-emission policy handoff as well as text.
    let source = "byte combine(byte a, byte b) { return ((a * 7) ^ b) + (a & b); }";
    let output = dir.run(
        &[
            "--search",
            "speed",
            "--search-budget",
            "32",
            "--seed",
            "123",
            "--stats",
            "-",
            "-",
        ],
        Some(source),
    );
    expect_success(&output);
    let report = search_report(&output, "combine");
    assert!(report.contains("objective speed"));
    let cycle_change = report
        .split_once("; cycles ")
        .unwrap()
        .1
        .split(';')
        .next()
        .unwrap();
    let (before, after) = cycle_change.split_once(" -> ").unwrap();
    let before: u32 = before.parse().unwrap();
    let after: u32 = after.parse().unwrap();
    assert!(after <= before, "{report}");

    let emitted = text(&output.stderr)
        .lines()
        .find(|line| line.starts_with("_combine: "))
        .unwrap();
    let final_cycles: u32 = emitted
        .split_once("; cycles ")
        .unwrap()
        .1
        .split(';')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        after, final_cycles,
        "search and final emission must use the same selection policy"
    );
    assert!(emitted.contains("; lowering "));
    assert!(emitted.contains("(candidate "));
    assert!(reported_count(emitted, " considered)") > 1);
}

#[test]
fn entry_points_control_function_and_output_dependency_reachability() {
    let dir = Workspace::new();
    let source = r#"
        unsigned char helper(unsigned char p) { return (p+1)&3; }
        unsigned char tick(unsigned char p) { return helper(p); }
        int unused(void) { printf("unused=%u", 27u); return 1; }
        int main(void) { return 7; }
    "#;
    let default = dir.run(&["-", "-"], Some(source));
    expect_success(&default);
    assert!(text(&default.stdout).contains(".export _main"));
    assert!(!text(&default.stdout).contains(".export _tick"));
    assert!(!text(&default.stdout).contains("__eightbit_putchar"));
    let tick = dir.run(&["--entry", "tick", "-", "-"], Some(source));
    expect_success(&tick);
    assert!(text(&tick.stdout).contains(".export _tick"));
    assert!(!text(&tick.stdout).contains(".export _helper"));
    assert!(!text(&tick.stdout).contains(".export _main"));
    assert!(!text(&tick.stdout).contains("__eightbit_putchar"));
    let two = dir.run(
        &["--entry", "tick", "--entry", "main", "-", "-"],
        Some(source),
    );
    expect_success(&two);
    assert!(text(&two.stdout).contains(".export _tick"));
    assert!(text(&two.stdout).contains(".export _main"));
    let all = dir.run(&["--keep-all-functions", "-", "-"], Some(source));
    expect_success(&all);
    for name in ["helper", "tick", "unused", "main"] {
        assert!(text(&all.stdout).contains(&format!(".export _{name}")));
    }
    assert!(text(&all.stdout).contains(".import __eightbit_putchar"));
}

#[test]
fn whole_program_cli_preprocesses_and_respects_explicit_all_roots() {
    let dir = Workspace::new();
    let source =
        "#include <stdint.h>\nuint32_t extra(void) { return ANSWER; } int main(void) { return 0; }";
    let default = dir.run(&["--whole-program", "-DANSWER=42", "-", "-"], Some(source));
    expect_success(&default);
    assert!(!text(&default.stdout).contains(".ident(\"extra\")"));
    let all = dir.run(
        &[
            "--whole-program",
            "--keep-all-functions",
            "-DANSWER=42",
            "-",
            "-",
        ],
        Some(source),
    );
    expect_success(&all);
    for name in ["main", "extra"] {
        assert!(text(&all.stdout).contains(&format!(".export .ident(\"{name}\")")));
    }
}

#[test]
fn aggregate_copy_option_is_whole_program_only_and_disabled_at_o0() {
    let dir = Workspace::new();
    let source = "#include <stdint.h>\ntypedef struct { uint8_t bytes[12]; } block_t;\nstatic const block_t input={{1,2,3}}; block_t output; void entry(void){output=input;}";
    let enabled = dir.run(&["--whole-program", "-", "-"], Some(source));
    let disabled = dir.run(
        &["--whole-program", "--no-aggregate-copy", "-", "-"],
        Some(source),
    );
    expect_success(&enabled);
    expect_success(&disabled);
    assert_ne!(enabled.stdout, disabled.stdout);
    let raw = dir.run(&["--whole-program", "-O0", "-", "-"], Some(source));
    let raw_disabled = dir.run(
        &["--whole-program", "-O0", "--no-aggregate-copy", "-", "-"],
        Some(source),
    );
    expect_success(&raw);
    expect_success(&raw_disabled);
    assert_eq!(raw.stdout, raw_disabled.stdout);
    let invalid = dir.run(&["--no-aggregate-copy", "-", "-"], Some(source));
    assert_eq!(invalid.status.code(), Some(2));
    assert!(text(&invalid.stderr).contains("requires --whole-program"));
    assert!(invalid.stdout.is_empty());
}

#[test]
fn whole_program_cli_links_a_relocatable_artifact_bundle() {
    let dir = Workspace::new();
    let result = dir.run(
        &[
            "--whole-program",
            "--link",
            "--entry",
            "answer",
            "-",
            "nested/core.bin",
        ],
        Some(VALID),
    );
    expect_success(&result);
    assert!(text(&result.stderr).contains("linked"));
    for extension in ["bin", "asm", "o", "cfg", "map", "lbl", "data.bin", "json"] {
        assert!(dir.file(&format!("nested/core.{extension}")).exists());
    }
    assert!(!fs::read(dir.file("nested/core.bin")).unwrap().is_empty());
    let manifest = fs::read_to_string(dir.file("nested/core.json")).unwrap();
    assert!(manifest.contains("\"target\": \"nmos6502\""));
    assert!(manifest.contains("\"answer\": {\"entry\":"));
    assert!(manifest.contains("\"ram_initializer\": \"core.data.bin\""));
}

#[test]
fn whole_program_link_sidecars_cannot_overwrite_the_input() {
    let dir = Workspace::new();
    fs::write(dir.file("core.asm"), VALID).unwrap();
    let result = dir.run(&["--whole-program", "--link", "core.asm", "core.bin"], None);
    assert_eq!(result.status.code(), Some(2));
    unchanged(&dir.file("core.asm"), VALID);
    assert!(!dir.file("core.bin").exists());
    #[cfg(unix)]
    {
        fs::write(dir.file("source.c"), VALID).unwrap();
        std::os::unix::fs::symlink(dir.file("source.c"), dir.file("aliased.asm")).unwrap();
        let result = dir.run(
            &["--whole-program", "--link", "source.c", "aliased.bin"],
            None,
        );
        assert_eq!(result.status.code(), Some(2));
        unchanged(&dir.file("source.c"), VALID);
        assert!(!dir.file("aliased.bin").exists());
    }
}

#[test]
fn bad_roots_and_unsupported_runtime_types_preserve_existing_files() {
    let dir = Workspace::new();
    fs::write(dir.file("source.c"), VALID).unwrap();
    fs::write(dir.file("out.asm"), "preserved").unwrap();
    for (args, status) in [
        (vec!["--entry", "missing", "source.c", "out.asm"], 1),
        (vec!["--entry", "2bad", "source.c", "out.asm"], 2),
        (
            vec![
                "--entry",
                "answer",
                "--keep-all-functions",
                "source.c",
                "out.asm",
            ],
            2,
        ),
    ] {
        let result = dir.run(&args, None);
        assert_eq!(result.status.code(), Some(status));
        unchanged(&dir.file("source.c"), VALID);
        unchanged(&dir.file("out.asm"), "preserved");
    }
    for source in [
        "long wider(void){return 1;}",
        "float fraction(void){return 1;}",
        "double fraction(void){return 1;}",
        "uint32_t wider(void){return 1;}",
    ] {
        let result = dir.run(&["-", "out.asm"], Some(source));
        assert_eq!(result.status.code(), Some(1));
        unchanged(&dir.file("out.asm"), "preserved");
    }
}

#[test]
fn constant_inlining_folds_before_codegen_and_dead_printf_needs_no_hook() {
    let dir = Workspace::new();
    let source = r#"
        int select(int x) { if(x==3) return 42; return 9; }
        int main(void) { if(0) printf("dead"); return select(3); }
    "#;
    let output = dir.run(&["--stats", "-", "-"], Some(source));
    expect_success(&output);
    let assembly = text(&output.stdout);
    assert!(assembly.contains("lda #$2a"));
    assert!(!assembly.contains(".export _select"));
    assert!(!assembly.contains("__eightbit_putchar"));
    assert!(!assembly.contains("@block_"));
}

#[test]
fn search_budget_and_seed_apply_deterministically_to_each_function() {
    let dir = Workspace::new();
    let source = format!("word shift(word x, byte n) {{ return x >> n; }}\n{SEARCH_SOURCE}");
    let args = [
        "--search",
        "size",
        "--search-budget",
        "7",
        "--seed",
        "0",
        "--stats",
        "-",
        "-",
    ];
    let alone = dir.run(&args, Some(SEARCH_SOURCE));
    let together = dir.run(&args, Some(&source));
    expect_success(&alone);
    expect_success(&together);
    // Adding an unrelated function cannot perturb an existing function's search.
    assert_eq!(
        search_report(&alone, "combine"),
        search_report(&together, "combine")
    );
    for function in ["shift", "combine"] {
        let report = search_report(&together, function);
        assert!((1..=7).contains(&reported_count(report, " backend evaluations")));
        assert!(reported_count(report, " proposals") <= 7 * 8);
    }
    let procedure = |output: &Output| {
        let assembly = text(&output.stdout);
        let start = assembly.find(".proc _combine").unwrap();
        let end = assembly[start..].find(".endproc").unwrap();
        assembly[start..start + end].to_owned()
    };
    assert_eq!(procedure(&alone), procedure(&together));
}

#[test]
fn unknown_static_speed_reports_size_fallback_even_without_stats() {
    let dir = Workspace::new();
    let source = "word shift(word x, byte count) { return x >> count; }";
    let mut args = vec![
        "--search",
        "speed",
        "--search-budget",
        "8",
        "--seed",
        "3",
        "-",
        "-",
    ];
    let without_stats = dir.run(&args, Some(source));
    expect_success(&without_stats);
    let notice = "speed fell back to size because static cycles are unknown";
    assert!(text(&without_stats.stderr).contains(notice));
    assert!(!text(&without_stats.stdout).contains(notice));
    args.push("--stats");
    let with_stats = dir.run(&args, Some(source));
    expect_success(&with_stats);
    assert_eq!(without_stats.stdout, with_stats.stdout);
    assert!(text(&with_stats.stderr).contains(notice));
    assert!(search_report(&with_stats, "shift").contains("objective size"));
    assert!(text(&with_stats.stderr).contains("cycles data-dependent"));
}

#[test]
fn search_never_hides_a_constant_undefined_operation_diagnostic() {
    let dir = Workspace::new();
    let source = "word invalid(word x) { return x + (1u << 16); }\n";
    fs::write(dir.file("source.c"), source).unwrap();
    fs::write(dir.file("out.asm"), "keep existing assembly\n").unwrap();
    let output = dir.run(
        &["--search", "size", "--stats", "source.c", "out.asm"],
        None,
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(text(&output.stderr).contains("source.c:1:"));
    assert!(!text(&output.stderr).contains("backend evaluations"));
    unchanged(&dir.file("source.c"), source);
    unchanged(&dir.file("out.asm"), "keep existing assembly\n");
}

#[test]
fn array_cli_keeps_linker_data_and_reports_it_separately_during_search() {
    let dir = Workspace::new();
    let source = "#include <stdint.h>\nconst uint16_t table[3]={1,257,65535u};uint8_t state[2];uint8_t unused[200];uint16_t sample(uint8_t i){state[1]=i;return table[state[1]];}";
    let output = dir.run(
        &[
            "--entry",
            "sample",
            "--search",
            "size",
            "--search-budget",
            "4",
            "--stats",
            "-",
            "-",
        ],
        Some(source),
    );
    expect_success(&output);
    let assembly = text(&output.stdout);
    assert!(assembly.contains(".segment \"RODATA\""));
    assert!(assembly.contains(".segment \"DATA\""));
    assert!(!assembly.contains("array unused"));
    assert!(text(&output.stderr).contains("8 initialized array bytes"));
    assert!(text(&output.stderr).contains("1 backend evaluations"));
    assert!(!assembly.contains(".import"));
}

#[test]
fn invalid_array_definitions_and_writes_preserve_existing_output() {
    let dir = Workspace::new();
    fs::write(dir.file("out.asm"), "preserved").unwrap();
    for source in [
        "#include <stdint.h>\nuint8_t a[0];uint8_t f(void){return 0;}",
        "#include <stdint.h>\nconst uint8_t a[1]={3};uint8_t f(void){a[0]=9;return a[0];}",
        "#include <stdint.h>\nuint8_t a[2];uint8_t f(void){return a[2];}",
    ] {
        let output = dir.run(&["--search", "size", "-", "out.asm"], Some(source));
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(text(&output.stderr).contains("array"));
        unchanged(&dir.file("out.asm"), "preserved");
    }
}

#[test]
fn contract_debug_flag_controls_native_guards_and_constant_calls_remove_them() {
    let dir = Workspace::new();
    let source = "#include <stdint.h>\nuint16_t f(uint16_t x){/*@ assume(x<128u); @*/return x+1u;}";
    let release = dir.run(&["-", "-"], Some(source));
    let debug = dir.run(&["--debug-contracts", "-", "-"], Some(source));
    expect_success(&release);
    expect_success(&debug);
    assert!(!text(&release.stdout).contains("__eightbit_assert_fail"));
    assert!(text(&debug.stdout).contains(".import __eightbit_assert_fail"));
    let source = format!("{source}\nint main(void){{return f(7u);}}\n");
    let constant = dir.run(&["--debug-contracts", "-", "-"], Some(&source));
    expect_success(&constant);
    assert!(!text(&constant.stdout).contains("__eightbit_assert_fail"));
}

#[test]
fn checked_c_mode_emits_typed_source_and_validates_prove_obligations() {
    let dir = Workspace::new();
    let source =
        "#include <stdint.h>\nuint16_t f(int16_t x){/*@ assume(x==65535u); @*/return (uint16_t)x;}";
    let checked = dir.run(&["--emit-checked-c", "-", "-"], Some(source));
    expect_success(&checked);
    assert!(text(&checked.stdout).contains("uint16_t f(int16_t x)"));
    assert!(text(&checked.stdout).contains("((uint16_t)(x))"));
    assert!(text(&checked.stdout).contains("abort()"));
    assert!(!text(&checked.stdout).contains(".segment"));
    fs::write(dir.file("out.c"), "preserved").unwrap();
    let unproved = "#include <stdint.h>\nuint16_t f(uint16_t x){/*@ prove(x<128u); @*/return x;}";
    let failed = dir.run(&["--emit-checked-c", "-", "out.c"], Some(unproved));
    assert_eq!(failed.status.code(), Some(1));
    assert!(text(&failed.stderr).contains("could not prove"));
    unchanged(&dir.file("out.c"), "preserved");
}

#[test]
fn false_constant_contracts_and_incompatible_output_modes_preserve_existing_files() {
    let dir = Workspace::new();
    fs::write(dir.file("out.asm"), "preserved").unwrap();
    let source="#include <stdint.h>\nuint16_t f(uint16_t x){/*@ assume(x<128u); @*/return x;}int main(void){return f(200u);}";
    let failed = dir.run(&["--debug-contracts", "-", "out.asm"], Some(source));
    assert_eq!(failed.status.code(), Some(1));
    assert!(text(&failed.stderr).contains("provably false"));
    unchanged(&dir.file("out.asm"), "preserved");
    let incompatible = dir.run(
        &["--emit-checked-c", "--search", "size", "-", "out.asm"],
        Some(VALID),
    );
    assert_eq!(incompatible.status.code(), Some(1));
    assert!(text(&incompatible.stderr).contains("cannot be combined"));
    unchanged(&dir.file("out.asm"), "preserved");
}

#[test]
fn whole_program_contracts_are_checked_and_never_silently_stripped() {
    let dir = Workspace::new();
    let source = "#include <stdint.h>\nuint16_t f(uint16_t x){/*@ assume(x < 128u); prove(x <= 127u); @*/return x / 8u;}";
    for optimization in ["-O0", "-O1"] {
        let release = dir.run(&["--whole-program", optimization, "-", "-"], Some(source));
        let debug = dir.run(
            &[
                "--whole-program",
                optimization,
                "--debug-contracts",
                "-",
                "-",
            ],
            Some(source),
        );
        expect_success(&release);
        expect_success(&debug);
        assert!(!text(&release.stdout).contains("__eb_contract_site"));
        assert!(text(&debug.stdout).contains("__eb_contract_site"));
        assert!(text(&debug.stdout).contains("brk"));
        fs::write(dir.file("out.asm"), "preserved").unwrap();
        for bad in [
            "/*@ prove(0); @*/",
            "/*@ prove(x < 128u); @*/",
            "/*@ assume(0); @*/",
        ] {
            let source = format!("#include <stdint.h>\nuint16_t f(uint16_t x){{{bad}return x;}}");
            let output = dir.run(
                &["--whole-program", optimization, "-", "out.asm"],
                Some(&source),
            );
            assert_eq!(output.status.code(), Some(1), "{}", text(&output.stderr));
            unchanged(&dir.file("out.asm"), "preserved");
        }
    }
}

#[test]
fn stats_and_outlining_are_available_on_all_link_targets() {
    let dir = Workspace::new();
    for cpu in ["z80", "6502", "65816"] {
        let source = "#include <cc8b.h>\nuint8_t answer(void) { return 42u; }";
        let output = dir.run(
            &[
                "--target",
                cpu,
                "--whole-program",
                "--outline",
                "--stats",
                "--link",
                "-",
                "core.bin",
            ],
            Some(source),
        );
        expect_success(&output);
        let stats = text(&output.stderr);
        assert!(stats.contains("static instructions"), "{stats}");
        let bytes = fs::metadata(dir.file("core.bin")).unwrap().len();
        assert!(stats.contains(&format!("CODE: {bytes} bytes;")), "{stats}");
        if cpu == "z80" {
            assert!(
                stats.contains("answer: 6 code bytes; 3 instructions; T-states 30"),
                "{stats}"
            );
        }
    }
}

#[test]
fn native_65816_uses_its_own_macro_and_profile_for_all_aliases() {
    let dir = Workspace::new();
    let source = r#"
#include <stdint.h>
#if __CC8B_65816__ != 1
#error Missing __CC8B_65816__
#endif
uint8_t tick(uint8_t value) { return value + 1u; }
/* cc8b-profile
"6502":
  - tick
"z80":
  - tick
*/
"#;
    let rejected = dir.run(
        &[
            "--target=w65c816",
            "--profile-use",
            "--link",
            "-",
            "tick.bin",
        ],
        Some(source),
    );
    assert!(!rejected.status.success());
    let error = text(&rejected.stderr);
    assert!(
        error.contains("missing embedded cc8b-profile for 65816"),
        "{error}"
    );
    assert!(!dir.file("tick.bin").exists());

    let source = source.replace("\"6502\"", "\"65816\"");
    let linked = dir.run(
        &[
            "--target",
            "65c816",
            "--profile-use",
            "--link",
            "-",
            "tick.bin",
        ],
        Some(&source),
    );
    expect_success(&linked);
    let assembly = fs::read_to_string(dir.file("tick.asm")).unwrap();
    assert!(assembly.contains(".setcpu \"65816\""));
    let manifest = fs::read_to_string(dir.file("tick.json")).unwrap();
    assert!(manifest.contains("\"target\": \"w65c816\""));
    assert!(manifest.contains("\"tick__arg0\"") && manifest.contains("\"tick__result\""));

    let automatic = dir.run(&["-t", "65816", "--stats", "-", "-"], Some(&source));
    expect_success(&automatic);
    assert!(text(&automatic.stderr).contains("65816 profile: 1 hot functions"));
    assert!(text(&automatic.stderr).contains("65816 CODE:"));
    let baseline = dir.run(
        &["-t", "w65c816", "--no-profile", "--stats", "-", "-"],
        Some(&source),
    );
    expect_success(&baseline);
    assert!(!text(&baseline.stderr).contains("65816 profile:"));
}

#[test]
fn far_access_is_explicit_and_never_silently_truncates_the_bank() {
    let dir = Workspace::new();
    let source = r#"
#include <cc8b.h>
void write_zero(uint8_t bank, uint16_t offset) {
    eb_poke_far(0x20u, 0xc000u, 0u);
    eb_poke_far(bank, offset, 0u);
}
void near_only(void) { *(volatile uint8_t *)0xc000u = 0u; }
"#;
    for cpu in ["6502", "z80"] {
        let output = dir.run(&["--whole-program", "-t", cpu, "-", "-"], Some(source));
        assert!(!output.status.success());
        assert!(
            text(&output.stderr).contains("CC8B_FAR_MAPPED"),
            "{}",
            text(&output.stderr)
        );
        // Unreachable routines must impose no requirement on the target.
        let near = dir.run(
            &[
                "--whole-program",
                "-t",
                cpu,
                "--entry",
                "near_only",
                "-",
                "-",
            ],
            Some(source),
        );
        expect_success(&near);
        assert!(!text(&near.stdout).contains("write_zero"));
    }
    let output = dir.run(
        &["-t", "65816", "--entry", "write_zero", "-", "-"],
        Some(source),
    );
    expect_success(&output);
    let code = text(&output.stdout);
    // STZ, STX and STY have no long forms.
    assert!(code.contains("sta f:$20c000"), "{code}");
    assert!(code.contains("sta [__eb_a]"), "{code}");
}
