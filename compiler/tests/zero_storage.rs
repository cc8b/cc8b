//! Assemble the same program with both native linkers, then boot from dirty
//! memory. Only nonzero DATA is allowed in the writable initializer file.
mod support;
mod z80_support;

use eightbit_c::{c99, z80};
use std::{collections::HashMap, fs, path::Path};

fn field(json: &str, key: &str) -> usize {
    json.lines()
        .find_map(|s| s.trim().strip_prefix(&format!("\"{key}\": ")))
        .unwrap()
        .trim_end_matches(',')
        .parse()
        .unwrap()
}

fn linked_symbols(image: &Path) -> HashMap<String, u16> {
    fs::read_to_string(image.with_extension("lbl"))
        .unwrap()
        .lines()
        .filter_map(|s| {
            let mut it = s.split_whitespace();
            if it.next() != Some("al") {
                return None;
            }
            let addr = u16::from_str_radix(it.next()?, 16).ok()?;
            Some((it.next()?.trim_start_matches('.').to_string(), addr))
        })
        .collect()
}

const SOURCE: &str = r#"
#include <cc8b.h>
static CC8B_ZP uint8_t ticks;
static CC8B_ZP uint8_t pairs[3] = {0};
static CC8B_BSS uint8_t screen[1024];
static uint8_t seed = 7;
void advance(void) {
    ++ticks;
    pairs[2] += ticks;
    screen[1023] += seed;
    ++seed;
}
"#;
#[test]
fn reserve_clear_once_then_preserve_user_state_on_both_chips() {
    let program = c99::compile(SOURCE, &[], &["advance".into()], true).unwrap();
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/zero-init-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    for mos in [true, false] {
        let path = directory.join(if mos { "mos.bin" } else { "z80.bin" });
        if mos {
            c99::link::build(
                &c99::backend::emit_flat_with_profile(
                    &program,
                    Default::default(),
                    &Default::default(),
                )
                .unwrap(),
                &path,
                &program.roots,
            )
            .unwrap();
        } else {
            z80::link::build(
                &z80::backend::emit(&program).unwrap(),
                &path,
                &program.roots,
            )
            .unwrap();
        }
        let json = fs::read_to_string(path.with_extension("json")).unwrap();
        let f = |k| field(&json, k);
        let labels = linked_symbols(&path);
        let at = |name: &str| usize::from(labels[name]);
        let image = fs::read(&path).unwrap();
        let init = fs::read(path.with_extension("data.bin")).unwrap();
        assert_eq!(init, [7]);
        assert_eq!(image.len(), f("code_bytes") + f("rodata_bytes"));
        assert_eq!(f("zero_page_bss_bytes"), if mos { 4 } else { 0 });
        assert_eq!(at("ticks") < 256, mos);
        assert!(at("screen") >= 512);
        let start = f("rom_origin");
        let load = |m: &mut [u8]| {
            assert_eq!(m[at("screen") + 1023], 0xa5);
            m[f("bss_origin")..f("bss_origin") + f("bss_bytes")].fill(0);
            m[at("seed")..at("seed") + init.len()].copy_from_slice(&init);
        };
        let check = |m: &[u8]| {
            assert_eq!(m[at("ticks")], 2);
            assert_eq!(m[at("pairs") + 2], 3);
            assert_eq!(m[at("screen") + 1023], 15);
            assert_eq!(m[at("seed")], 9);
        };
        if mos {
            let mut cpu = support::Cpu::new(&image, start as u16);
            cpu.allow_user_memory(512, start - 512).unwrap();
            load(&mut cpu.memory);
            let zp = f("zero_page_bss_origin");
            assert_eq!(cpu.memory[zp], 0xa5);
            cpu.clear_zero_page_bss(&labels);
            assert_eq!(&cpu.memory[zp..zp + 4], &[0; 4]);
            assert_eq!(cpu.memory[zp - 1], 0xa5);
            assert_eq!(cpu.memory[zp + 4], 0xa5);
            for _ in 0..2 {
                cpu.call(labels["advance"], &[]).unwrap();
            }
            check(&cpu.memory);
        } else {
            let mut cpu = z80_support::Cpu::new(&image, start as u16);
            cpu.allow_memory(512, start - 512);
            load(&mut cpu.memory);
            for _ in 0..2 {
                cpu.call(labels["advance"]).unwrap();
            }
            check(&cpu.memory);
        }
    }
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn flat_link_reports_only_actual_frame_overflow_without_stats() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/zero-warning-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("main.c");
    for (len, spills) in [(155, true), (1, false)] {
        fs::write(
            &input,
            format!(
                "#include <cc8b.h>\nCC8B_HOT uint8_t buffer[{len}];\n\
                 void tick(uint8_t n) {{ buffer[0] += n; }}"
            ),
        )
        .unwrap();
        for target in ["6502", "65816"] {
            for automatic in [true, false] {
                let image = dir.join(format!("{target}-{len}-{automatic}.bin"));
                let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_cc8b"));
                cmd.args([
                    "--target",
                    target,
                    "--whole-program",
                    "--entry",
                    "tick",
                    "--link",
                ]);
                if !automatic {
                    cmd.arg("--no-zp-frames");
                }
                let result = cmd.arg(&input).arg(&image).output().unwrap();
                let stderr = String::from_utf8(result.stderr).unwrap();
                assert!(result.status.success() && image.is_file(), "{stderr}");
                let labels = linked_symbols(&image);
                assert_eq!(labels["buffer"], 0x55);
                assert_eq!(labels["tick__arg0"] < 256, automatic && !spills);
                assert_eq!(
                    stderr.matches("ZERO PAGE OVERFLOW").count(),
                    usize::from(automatic && spills),
                    "{stderr}"
                );
                if automatic && spills {
                    assert!(stderr.contains(&format!("{target} ZERO PAGE OVERFLOW")));
                    assert!(stderr.contains("Only 0 bytes remain"));
                    assert!(stderr.contains("All call frames moved to ordinary RAM"));
                }
            }
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn explicit_bss_frames_leave_hot_globals_in_zero_page_without_overflow_warning() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/zero-placement-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("example.c");
    fs::write(
        &input,
        "#include <cc8b.h>\nCC8B_HOT uint8_t ticks;\nuint8_t advance(uint8_t n) { ticks += n; return ticks; }",
    )
    .unwrap();
    for use_zp in [true, false] {
        let image = dir.join(if use_zp { "auto.bin" } else { "bss.bin" });
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_cc8b"));
        cmd.args(["--whole-program", "--link", "--entry", "advance"]);
        if !use_zp {
            cmd.arg("--no-zp-frames");
        }
        let result = cmd.arg(&input).arg(&image).output().unwrap();
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(result.status.success(), "{stderr}");
        assert!(!stderr.contains("ZERO PAGE OVERFLOW"));
        let json = fs::read_to_string(image.with_extension("json")).unwrap();
        assert_eq!(field(&json, "zero_page_bss_bytes"), 1);
        assert_eq!(field(&json, "zero_page_bytes") > 22, use_zp);
        let labels = linked_symbols(&image);
        assert_eq!(labels["ticks"], 0x55);
        for name in ["advance__arg0", "advance__result"] {
            assert_eq!(labels[name] < 256, use_zp);
        }
        let origin = field(&json, "rom_origin");
        let mut cpu = support::Cpu::new(&fs::read(image).unwrap(), origin as u16);
        if origin > 512 {
            cpu.allow_user_memory(512, origin - 512).unwrap();
        }
        cpu.clear_zero_page_bss(&labels);
        let mut expected = 0u8;
        for delta in 0..=255u8 {
            cpu.memory[usize::from(labels["advance__arg0"])] = delta;
            cpu.call(labels["advance"], &[]).unwrap();
            expected = expected.wrapping_add(delta);
            assert_eq!(cpu.memory[usize::from(labels["advance__result"])], expected);
            assert_eq!(cpu.memory[usize::from(labels["ticks"])], expected);
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn exact_page_limit_spills_frames_and_oversize_requests_to_bss() {
    for (n, expected) in [(155, 155), (156, 0), (1000, 0)] {
        let source = format!(
            "#include <cc8b.h>\nCC8B_ZP uint8_t cells[{n}];\nvoid tick(void) {{ ++cells[0]; }}"
        );
        let program = c99::compile(&source, &[], &["tick".into()], true).unwrap();
        let asm =
            c99::backend::emit_flat_with_profile(&program, Default::default(), &Default::default())
                .unwrap();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("target/zero-limit-{}-{n}", std::process::id()));
        let path = dir.join("test.bin");
        c99::link::build(&asm, &path, &program.roots).unwrap();
        let json = fs::read_to_string(path.with_extension("json")).unwrap();
        assert_eq!(field(&json, "zero_page_bss_bytes"), expected);
        assert!(field(&json, "zero_page_bytes") <= 176);
        if expected == 155 {
            assert!(!asm.contains(".ifdef CC8B_ZP_FRAMES"));
        } else {
            assert!(field(&json, "bss_bytes") >= n);
        }
        assert!(fs::read(path.with_extension("data.bin"))
            .unwrap()
            .is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn page_window_ends_at_ff_and_falls_back_as_one_object() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/page-window-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("sample.c");
    fs::write(
        &input,
        "#include <cc8b.h>\nCC8B_HOT uint8_t bins[27];\nuint8_t bump(uint8_t i) { return ++bins[i]; }",
    )
    .unwrap();
    for target in ["6502", "65816"] {
        for (window, fits) in [("0xd0..0x100", true), ("209..256", false)] {
            let image = dir.join(format!("{target}-{fits}.bin"));
            let result = std::process::Command::new(env!("CARGO_BIN_EXE_cc8b"))
                .args([
                    "--whole-program",
                    "--link",
                    "--target",
                    target,
                    "--entry",
                    "bump",
                    "--zp-range",
                    window,
                ])
                .arg(&input)
                .arg(&image)
                .output()
                .unwrap();
            let log = String::from_utf8(result.stderr).unwrap();
            assert!(result.status.success(), "{log}");
            assert_eq!(log.contains("ZERO PAGE OVERFLOW"), fits, "{log}");
            let json = fs::read_to_string(image.with_extension("json")).unwrap();
            let at = |key| field(&json, key);
            let symbols = linked_symbols(&image);
            let bins = usize::from(symbols["bins"]);
            assert_eq!(at("zero_page_bss_bytes"), if fits { 27 } else { 0 });
            assert!(at("zero_page_origin") >= if fits { 208 } else { 209 });
            assert!(at("zero_page_origin") + at("zero_page_bytes") <= 256);
            if fits {
                assert_eq!(bins + 26, 255);
                assert!(symbols["bump__arg0"] >= 512);
            } else {
                assert!(bins >= 512);
                assert!(symbols["bump__arg0"] < 256);
            }
            if target == "6502" {
                let origin = at("rom_origin");
                let mut cpu = support::Cpu::new(&fs::read(&image).unwrap(), origin as u16);
                // The kernel harness reserves $40..$ef. Allow the top 16
                // bytes as user RAM for this flat ABI, leaving $100 guarded.
                cpu.allow_user_memory(0xf0, 16).unwrap();
                if origin > 512 {
                    cpu.allow_user_memory(512, origin - 512).unwrap();
                }
                cpu.memory[bins..bins + 27].fill(0);
                for index in (0..27).rev() {
                    cpu.memory[usize::from(symbols["bump__arg0"])] = index;
                    cpu.call(symbols["bump"], &[]).unwrap();
                    assert_eq!(cpu.memory[usize::from(symbols["bump__result"])], 1);
                }
                assert_eq!(&cpu.memory[bins..bins + 27], &[1; 27]);
            }
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn leading_segment_padding_counts_against_the_page_budget() {
    use c99::{backend, link};
    let src = "#include <cc8b.h>\nCC8B_HOT uint8_t bins[4];\nvoid bump(void) { ++bins[0]; }";
    let mut p = c99::compile(src, &[], &["bump".into()], true).unwrap();
    p.objects
        .iter_mut()
        .find(|obj| obj.name == "bins")
        .unwrap()
        .alignment = 8;
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/page-alignment-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    // The segment starts at $48 and the aligned array at $60.
    for (end, fits) in [(0x64, true), (0x63, false)] {
        let page = link::ZeroPage::new(0x41, end).unwrap();
        let out = backend::emit_placed(
            &p,
            Default::default(),
            &Default::default(),
            backend::Placement {
                page,
                zp_frames: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(out.frame_spill.is_none());
        let image = dir.join(format!("aligned-{end}.bin"));
        link::build_in(&out.assembly, &image, &p.roots, page).unwrap();
        let addr = linked_symbols(&image)["bins"];
        if fits {
            assert_eq!(addr, 0x60);
            // The final object check must also catch incompatible caller
            // settings. A failed relink cannot leave a success manifest.
            let smaller = link::ZeroPage::new(0x41, end - 1).unwrap();
            let err = link::build_in(&out.assembly, &image, &p.roots, smaller).unwrap_err();
            assert!(err.contains("zero-page scratch exceeds"), "{err}");
            assert!(!image.with_extension("json").exists());
        } else {
            assert!(addr >= 512);
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn automatic_placement_respects_explicit_requests_and_reserved_frames() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/page-auto-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("sample.c");
    fs::write(
        &input,
        r#"#include <cc8b.h>
uint8_t often;
CC8B_HOT uint8_t pinned;
CC8B_BSS uint8_t bulk;
uint8_t seed = 5u;
uint8_t tick(uint8_t delta) {
    often ^= delta;
    pinned += often;
    bulk += pinned;
    return (uint8_t)(bulk + seed);
}"#,
    )
    .unwrap();
    for target in ["6502", "65816"] {
        for frames in [true, false] {
            let mut previous = 0;
            for automatic in [false, true] {
                let image = dir.join(format!("{target}-{frames}-{automatic}.bin"));
                let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_cc8b"));
                cmd.args([
                    "--whole-program",
                    "--link",
                    "--target",
                    target,
                    "--entry",
                    "tick",
                ]);
                if !frames {
                    cmd.arg("--no-zp-frames");
                }
                if automatic {
                    cmd.arg("--auto-zp");
                }
                let result = cmd.arg(&input).arg(&image).output().unwrap();
                let log = String::from_utf8(result.stderr).unwrap();
                assert!(result.status.success(), "{log}");
                assert!(!log.contains("ZERO PAGE OVERFLOW"), "{log}");
                let labels = linked_symbols(&image);
                assert_eq!(labels["pinned"], 0x55);
                assert_eq!(labels["often"] < 256, automatic);
                assert_eq!(labels["tick__arg0"] < 256, frames);
                assert!(labels["seed"] >= 512);
                assert!(labels["bulk"] >= 512);
                let meta = fs::read_to_string(image.with_extension("json")).unwrap();
                assert_eq!(
                    field(&meta, "zero_page_bss_bytes"),
                    if automatic { 2 } else { 1 }
                );
                let bytes = field(&meta, "rom_bytes");
                if automatic {
                    assert!(bytes < previous, "{target}: {bytes} >= {previous}");
                }
                previous = bytes;
                if target == "6502" {
                    let at = |name: &str| usize::from(labels[name]);
                    let origin = field(&meta, "rom_origin");
                    let mut cpu = support::Cpu::new(&fs::read(&image).unwrap(), origin as u16);
                    cpu.allow_user_memory(512, origin - 512).unwrap();
                    cpu.clear_zero_page_bss(&labels);
                    let bss = field(&meta, "bss_origin");
                    cpu.memory[bss..bss + field(&meta, "bss_bytes")].fill(0);
                    let data = fs::read(image.with_extension("data.bin")).unwrap();
                    cpu.memory[512..512 + data.len()].copy_from_slice(&data);
                    let (mut often, mut pinned, mut bulk) = (0u8, 0u8, 0u8);
                    for delta in 0..=255u8 {
                        cpu.memory[at("tick__arg0")] = delta;
                        cpu.call(labels["tick"], &[]).unwrap();
                        often ^= delta;
                        pinned = pinned.wrapping_add(often);
                        bulk = bulk.wrapping_add(pinned);
                        assert_eq!(cpu.memory[at("tick__result")], bulk.wrapping_add(5));
                        assert_eq!(cpu.memory[at("often")], often);
                        assert_eq!(cpu.memory[at("pinned")], pinned);
                        assert_eq!(cpu.memory[at("bulk")], bulk);
                    }
                }
            }
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn automatic_arrays_only_take_space_left_after_frames() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/page-frames-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("sample.c");
    fs::write(
        &input,
        "#include <stdint.h>\nuint8_t bins[27];\nuint8_t bump(uint8_t i) { bins[26] += i; return bins[26]; }",
    )
    .unwrap();
    for target in ["6502", "65816"] {
        // The initial link measures the aligned frame end, including any
        // scratch padding the array can use. Then try one byte less and
        // the exact occupied extent.
        let mut limit = 0;
        for case in ["full", "short", "exact", "outline"] {
            let image = dir.join(format!("{target}-{case}.bin"));
            let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_cc8b"));
            cmd.args([
                "--whole-program",
                "--link",
                "--target",
                target,
                "--entry",
                "bump",
            ]);
            cmd.arg("--auto-zp");
            // Outlining prefers uniform slots. Their padding is reclaimable
            // even when the original frames already fit without packing.
            if case == "outline" {
                cmd.arg("--outline");
            }
            if case != "full" {
                let end = limit - usize::from(case == "short");
                cmd.args(["--zp-range", &format!("64..{end}")]);
            }
            let result = cmd.arg(&input).arg(&image).output().unwrap();
            let log = String::from_utf8(result.stderr).unwrap();
            assert!(result.status.success(), "{log}");
            assert!(!log.contains("ZERO PAGE OVERFLOW"), "{log}");
            let labels = linked_symbols(&image);
            let meta = fs::read_to_string(image.with_extension("json")).unwrap();
            let end = field(&meta, "zero_page_origin") + field(&meta, "zero_page_bytes");
            if case == "full" {
                limit = end;
            }
            let promote = case != "short";
            assert_eq!(labels["bins"] < 256, promote, "{target}, {case}");
            assert_eq!(
                field(&meta, "zero_page_bss_bytes"),
                if promote { 27 } else { 0 }
            );
            if promote {
                assert!(labels["bins"] + 27 <= labels["bump__arg0"]);
                assert_eq!(end, limit);
            } else {
                assert!(end < limit);
            }
            assert!(labels["bump__arg0"] < 256);
            assert!(labels["bump__result"] < 256);
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[path = "support/compact_scratch.rs"]
mod compact_scratch;

#[test]
fn automatic_placement_can_recover_an_overflowing_frame_from_unused_scratch() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/compact-scratch-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let source = dir.join("tick.c");
    fs::write(&source, compact_scratch::SOURCE).unwrap();
    for target in ["6502", "65816"] {
        let mut original_size = 0;
        // 40 bytes needs recovery, 24 cannot fit even after recovery,
        // and 64 should leave the standard scratch and hot objects intact.
        for (end, auto, spills) in [
            (104, false, true),
            (104, true, false),
            (88, true, true),
            (128, true, false),
        ] {
            let image = dir.join(format!("{target}-{end}-{auto}.bin"));
            let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_cc8b"));
            cmd.args([
                "--target",
                target,
                "--whole-program",
                "-O1",
                "--link",
                "--entry",
                "tick",
                "--zp-range",
            ])
            .arg(format!("64..{end}"));
            if auto {
                cmd.arg("--auto-zp");
            }
            let out = cmd.arg(&source).arg("-o").arg(&image).output().unwrap();
            let stderr = String::from_utf8(out.stderr).unwrap();
            assert!(out.status.success(), "{cmd:?}\n{stderr}");
            assert_eq!(stderr.contains("ZERO PAGE OVERFLOW"), spills, "{stderr}");
            let meta = fs::read_to_string(image.with_extension("json")).unwrap();
            let labels = linked_symbols(&image);
            let at = |key: &str| usize::from(labels[key]);
            assert_eq!(at("tick__arg0") >= 512, spills);
            assert!(field(&meta, "zero_page_origin") + field(&meta, "zero_page_bytes") <= end);
            if !auto {
                original_size = field(&meta, "code_bytes");
            }
            if end == 88 {
                assert!(at("timers") >= 512);
                assert_eq!(field(&meta, "zero_page_bss_bytes"), 0);
                continue;
            }
            if !auto || end == 128 {
                assert_eq!(at("timers"), 64 + 21);
                continue;
            }
            assert!(field(&meta, "code_bytes") < original_size);
            assert_eq!(field(&meta, "zero_page_bss_origin"), at("timers"));
            assert_eq!(field(&meta, "zero_page_bss_bytes"), 16);
            assert!(at("sample") >= 512);
            if target == "6502" {
                let origin = field(&meta, "rom_origin");
                let mut cpu = support::Cpu::new(&fs::read(&image).unwrap(), origin as u16);
                cpu.allow_user_memory(512, origin - 512).unwrap();
                cpu.clear_zero_page_bss(&labels);
                let timers = at("timers")..at("timers") + 16;
                compact_scratch::exercise(|n, initial| {
                    cpu.memory[timers.clone()].copy_from_slice(initial);
                    cpu.memory[at("tick__arg0")] = n;
                    cpu.call(labels["tick"], &[]).unwrap();
                    (
                        cpu.memory[at("tick__result")],
                        cpu.memory[at("sample")],
                        cpu.memory[timers.clone()].try_into().unwrap(),
                    )
                });
                assert!(cpu.memory[end..256].iter().all(|&byte| byte == 0xa5));
            }
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
