//! Exercise profile selection through the whole-program driver and both linkers.
use std::{fs, path::Path, process::Command};

fn fixture() -> String {
    let mut c = String::from("#include <stdint.h>\nvolatile uint8_t port[4];\n");
    // All five functions are roots. Distinct results keep them separate while
    // leaving a profitable common prefix even when just two sites are cold.
    for i in 0..5 {
        c.push_str(&format!(
            "uint8_t output{i}(void) {{
                uint8_t v = port[0];
                port[1] = v; port[2] = v; port[1] = v; port[3] = v;
                return {i};
            }}\n"
        ));
    }
    c
}

fn comment(target: &str, rows: &str) -> String {
    format!("/* cc8b-profile\n\"{target}\":\n{rows}*/\n")
}

fn compiler(dir: &Path, target: &str, profile: &str, flags: &[&str]) -> Command {
    fs::write(dir.join("io.c"), fixture() + profile).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cc8b"));
    cmd.current_dir(dir)
        .args(["--whole-program", "--target", target, "--stats", "--link"])
        .args(flags)
        .arg("io.c");
    cmd
}

fn link(dir: &Path, target: &str, profile: &str, flags: &[&str]) -> (Vec<u8>, String) {
    let mut cmd = compiler(dir, target, profile, flags);
    let result = cmd.args(["-o", "io.bin"]).output().unwrap();
    let stats = String::from_utf8(result.stderr).unwrap();
    assert!(result.status.success(), "{cmd:?}: {stats}");
    let bin = dir.join("io.bin");
    let bytes = fs::read(&bin).unwrap();
    fs::remove_file(bin).unwrap();
    (bytes, stats)
}

#[test]
fn hot_functions_stay_inline_and_cold_functions_still_share_code() {
    let dir = std::env::temp_dir().join(format!("cc8b-profile-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for target in ["6502", "z80"] {
        let exact = comment(target, "  - output0\n");
        let tied = comment(target, "  - output2\n  - output3\n  - output0\n");
        let mut sizes = Vec::new();
        for (name, flags, profile, inline) in [
            ("shared", &["--outline"][..], "", [false; 5]),
            (
                "exact",
                &[][..],
                exact.as_str(),
                [true, false, false, false, false],
            ),
            (
                "tied",
                &["--outline"][..],
                tied.as_str(),
                [true, false, true, true, false],
            ),
            ("plain", &[][..], "", [true; 5]),
        ] {
            let (image, _) = link(&dir, target, profile, flags);
            sizes.push(image.len());
            let asm = fs::read_to_string(dir.join("io.asm")).unwrap();
            for (i, hot) in inline.into_iter().enumerate() {
                // Scope checks to the entry, excluding appended shared leaves.
                let label = format!("__eb_fn_output{i}:\n");
                let body = asm
                    .split_once(&label)
                    .unwrap()
                    .1
                    .lines()
                    .take_while(|line| !line.ends_with(':'))
                    .collect::<Vec<_>>()
                    .join("\n");
                assert_eq!(
                    body.contains("__eb_obj_port+3"),
                    hot,
                    "{target} {name} output{i}\n{body}"
                );
                assert_eq!(
                    body.contains("_outline_"),
                    !hot,
                    "{target} {name} output{i}\n{body}"
                );
            }
        }
        assert!(sizes.windows(2).all(|p| p[0] < p[1]), "{target}: {sizes:?}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn automatic_selection_and_opt_out_reproduce_the_requested_images() {
    let dir = std::env::temp_dir().join(format!("cc8b-profile-auto-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for (target, other) in [("6502", "z80"), ("z80", "6502")] {
        let profile = comment(target, "  - output0\n");
        let foreign = comment(other, "  - output1\n");
        let both = format!("{foreign}{profile}");
        let explicit = link(&dir, target, &profile, &["--profile-use"]).0;
        for flags in [&[][..], &["--outline"][..]] {
            let (automatic, stats) = link(&dir, target, &both, flags);
            assert_eq!(automatic, explicit, "{target} {flags:?}");
            assert!(stats.contains("1 hot function"), "{stats}");

            let baseline = link(&dir, target, "", flags).0;
            assert_ne!(baseline, explicit, "{target} {flags:?}");
            assert_eq!(link(&dir, target, &foreign, flags).0, baseline);
            let mut disabled = flags.to_vec();
            disabled.push("--no-profile");
            assert_eq!(link(&dir, target, &both, &disabled).0, baseline);
        }
        assert_eq!(
            link(&dir, target, &both, &["-O0"]).0,
            link(&dir, target, "", &["-O0"]).0
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_comment_does_not_change_the_calling_convention() {
    let dir = std::env::temp_dir().join(format!("cc8b-profile-abi-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let body = "#include <stdint.h>\nuint8_t bump(uint8_t x) { return x + 1u; }\n";
    let source = format!(
        "{body}{}{}",
        comment("6502", "  - bump\n"),
        comment("z80", "  - bump\n")
    );
    let compile = |source: &str, flags: &[&str]| {
        fs::write(dir.join("simple.c"), source).unwrap();
        Command::new(env!("CARGO_BIN_EXE_cc8b"))
            .current_dir(&dir)
            .args(flags)
            .args(["--stats", "simple.c", "-"])
            .output()
            .unwrap()
    };
    let kernel = compile(&source, &[]);
    assert!(kernel.status.success());
    assert_eq!(kernel.stdout, compile(body, &[]).stdout);
    assert!(!String::from_utf8_lossy(&kernel.stderr).contains("profile:"));
    assert!(!compile(&source, &["--profile-use"]).status.success());
    // The Z80 always uses the whole-program ABI.
    let z80 = compile(&source, &["--target", "z80"]);
    assert!(z80.status.success());
    assert!(String::from_utf8_lossy(&z80.stderr).contains("z80 profile:"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn malformed_profiles_can_be_bypassed_and_strict_mode_requires_a_match() {
    let dir = std::env::temp_dir().join(format!("cc8b-profile-errors-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for target in ["6502", "z80"] {
        let reject = |profile: &str, flags: &[&str], diagnostic: &str| {
            let mut cmd = compiler(&dir, target, profile, flags);
            let result = cmd.args(["-o", "invalid.bin"]).output().unwrap();
            assert!(!result.status.success(), "{cmd:?} accepted {profile:?}");
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(
                error.contains(diagnostic),
                "{cmd:?} expected {diagnostic:?}, got {error}"
            );
            assert!(!dir.join("invalid.bin").exists());
        };
        let baseline = link(&dir, target, "", &[]).0;
        for (rows, diagnostic) in [
            ("  - output0\n  - output0\n", "duplicate cc8b-profile"),
            ("  - output0\n  - 2invalid\n", "invalid cc8b-profile entry"),
        ] {
            let profile = comment(target, rows);
            reject(&profile, &[], diagnostic);
            assert_eq!(link(&dir, target, &profile, &["--no-profile"]).0, baseline);
        }
        reject("", &["--profile-use"], "missing embedded cc8b-profile");
        reject(
            &comment(target, "  - absent\n"),
            &["--profile-use"],
            "no matching functions",
        );
        for flags in [
            ["--no-profile", "--profile-use"],
            ["--profile-use", "--no-profile"],
        ] {
            reject(&comment(target, "  - output0\n"), &flags, "--no-profile");
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
