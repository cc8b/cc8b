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

fn compiler(dir: &Path, target: &str, outline: bool, profile: Option<&str>) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cc8b"));
    cmd.current_dir(dir)
        .args(["--whole-program", "--target", target, "-O1", "--link"]);
    if outline {
        cmd.arg("--outline");
    }
    let mut source = fixture();
    if let Some(rows) = profile {
        source += &format!("\n/* cc8b-profile\n\"{target}\":\n{rows}*/\n");
        cmd.arg("--profile-use");
    }
    fs::write(dir.join("io.c"), source).unwrap();
    cmd.arg("io.c");
    cmd
}

#[test]
fn hot_functions_stay_inline_and_cold_functions_still_share_code() {
    let dir = std::env::temp_dir().join(format!("cc8b-profile-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let exact = "  - output0\n";
    let tied = "  - output2\n  - output3\n  - output0\n";
    for target in ["6502", "z80"] {
        let mut sizes = Vec::new();
        for (name, outline, profile, inline) in [
            ("shared", true, None, [false; 5]),
            (
                "exact",
                true,
                Some(exact),
                [true, false, false, false, false],
            ),
            ("tied", true, Some(tied), [true, false, true, true, false]),
            ("plain", false, None, [true; 5]),
        ] {
            let bin = dir.join(format!("{target}-{name}.bin"));
            let mut cmd = compiler(&dir, target, outline, profile);
            let result = cmd.arg("-o").arg(&bin).output().unwrap();
            assert!(
                result.status.success(),
                "{cmd:?}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            sizes.push(fs::metadata(&bin).unwrap().len());
            let asm = fs::read_to_string(bin.with_extension("asm")).unwrap();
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
fn invalid_or_inapplicable_profiles_fail_instead_of_silently_outlining() {
    let dir = std::env::temp_dir().join(format!("cc8b-profile-errors-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for target in ["6502", "z80"] {
        for (outline, rows, diagnostic) in [
            (false, "  - output0\n", "--profile-use requires --outline"),
            (true, "  - absent\n", "no matching functions"),
            (true, "  - output0\n  - output0\n", "duplicate cc8b-profile"),
            (
                true,
                "  - output0\n  - 2invalid\n",
                "invalid cc8b-profile entry",
            ),
        ] {
            let mut cmd = compiler(&dir, target, outline, Some(rows));
            let result = cmd.args(["-o", "invalid.bin"]).output().unwrap();
            assert!(!result.status.success(), "{cmd:?} accepted {rows:?}");
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(
                error.contains(diagnostic),
                "{cmd:?} expected {diagnostic:?}, got {error}"
            );
            assert!(!dir.join("invalid.bin").exists());
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
