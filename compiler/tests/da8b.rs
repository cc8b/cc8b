//! Reassemble both views through the native CLI and independent external
//! assemblers. This checks instruction encodings and printed operand syntax.
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{env, fs};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new(image: &[u8]) -> Self {
        let dir = env::temp_dir().join(format!(
            "da8b tests {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("original.bin"), image).unwrap();
        Self(dir)
    }

    fn cli(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_da8b"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }

    fn check_tool(&self, cmd: &mut Command) {
        let output = cmd
            .current_dir(&self.0)
            .output()
            .unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
        assert!(
            output.status.success(),
            "{cmd:?}\n{}\n{}",
            text(&output.stdout),
            text(&output.stderr)
        );
    }

    fn reassemble(&self, target: &str, origin: u32, source: &str, expected: &[u8]) {
        fs::write(self.0.join("replay.asm"), source).unwrap();
        // No target switch and no output argument. The first-line CPU header
        // must be enough to reproduce the image with the native assembler.
        self.check_tool(Command::new(env!("CARGO_BIN_EXE_as8b")).arg("replay.asm"));
        let binary = self.0.join("replay.bin");
        assert_eq!(
            fs::read(&binary).unwrap(),
            expected,
            "as8b {target}\n{source}"
        );
        fs::remove_file(&binary).unwrap();
        if matches!(target, "68000" | "mc6809") {
            return;
        }
        if target == "z80" {
            let pasmo = env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into());
            self.check_tool(Command::new(pasmo).args(["--bin", "replay.asm", "replay.bin"]));
        } else {
            let size = 65536 - (origin as usize);
            let config = format!(
                "MEMORY {{ ROM: start = ${origin:04x}, size = ${size:x}; }}\n\
                 SEGMENTS {{ CODE: load = ROM, type = ro; }}\n"
            );
            fs::write(self.0.join("link.cfg"), config).unwrap();
            self.check_tool(Command::new("ca65").args(["replay.asm", "-o", "replay.o"]));
            self.check_tool(Command::new("ld65").args([
                "-C",
                "link.cfg",
                "replay.o",
                "-o",
                "replay.bin",
            ]));
        }
        assert_eq!(fs::read(&binary).unwrap(), expected, "{target}\n{source}");
        fs::remove_file(binary).unwrap();
    }
}

#[test]
fn explicit_target_overrides_the_header_and_bad_sources_leave_the_output_intact() {
    let dir = Fixture::new(&[0]);
    let input = dir.0.join("edited.asm");
    fs::write(&input, "; CPU: z80\nlda #$ab ; $0000 00 00\nrts\n").unwrap();
    dir.check_tool(Command::new(env!("CARGO_BIN_EXE_as8b")).args([
        "--target",
        "6502",
        "edited.asm",
    ]));
    let output = dir.0.join("edited.bin");
    for source in [
        "nop\n",
        "; CPU: z80\njp missing\n",
        "; CPU: 6502\nlda #$100\n",
    ] {
        fs::write(&input, source).unwrap();
        let failure = Command::new(env!("CARGO_BIN_EXE_as8b"))
            .current_dir(&dir.0)
            .arg("edited.asm")
            .output()
            .unwrap();
        assert!(!failure.status.success());
        assert_eq!(fs::read(&output).unwrap(), [0xa9, 0xab, 0x60]);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[test]
fn processor_registry_is_shared_and_never_falls_back_to_a_similar_chip() {
    let dir = Fixture::new(&[0xc9]);
    let assembler = env!("CARGO_BIN_EXE_as8b");
    let list = dir.cli(&["--list-targets"]);
    let other = Command::new(assembler)
        .arg("--list-targets")
        .output()
        .unwrap();
    assert!(list.status.success() && other.status.success());
    assert_eq!(list.stdout, other.stdout);
    assert!(text(&list.stdout).contains("z80\tavailable"));
    assert!(text(&list.stdout).contains("mc6809\tavailable"));
    assert!(text(&list.stdout).contains("68000\tavailable"));
    for id in ["i8080", "8086"] {
        let unsupported = dir.cli(&["--cpu", id, "original.bin"]);
        assert!(!unsupported.status.success());
        assert!(text(&unsupported.stderr).contains("not implemented"));
        fs::write(dir.0.join("other.asm"), format!("; CPU: {id}\nret\n")).unwrap();
        let unsupported = Command::new(assembler)
            .current_dir(&dir.0)
            .arg("other.asm")
            .output()
            .unwrap();
        assert!(!unsupported.status.success());
        assert!(text(&unsupported.stderr).contains("not implemented"));
        assert!(!dir.0.join("other.bin").exists());
    }
}

struct Listings {
    annotated: String,
    raw: String,
    functions: String,
    summary: String,
}

fn round_trip(target: &str, origin: u32, image: &[u8], hints: &[&str]) -> Listings {
    let dir = Fixture::new(image);
    let address = format!("0x{origin:04x}");
    let mut args = vec!["--target", target, "--origin", &address, "original.bin"];
    args.extend_from_slice(hints);

    let mut annotated_args = args.clone();
    annotated_args.extend(["--functions", "routines.tsv", "-o", "with comments.asm"]);
    let output = dir.cli(&annotated_args);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(output.stdout.is_empty());
    let annotated = fs::read_to_string(dir.0.join("with comments.asm")).unwrap();
    let functions = fs::read_to_string(dir.0.join("routines.tsv")).unwrap();
    dir.reassemble(target, origin, &annotated, image);

    args.extend(["--raw", "--output", "-"]);
    let plain = dir.cli(&args);
    assert!(plain.status.success(), "{}", text(&plain.stderr));
    assert_eq!(
        text(&plain.stderr),
        text(&output.stderr),
        "raw changed reachability"
    );
    let raw = String::from_utf8(plain.stdout).unwrap();
    for listing in [&raw, &annotated] {
        assert_eq!(listing.lines().next().unwrap(), format!("; CPU: {target}"));
    }
    assert!(!raw.contains("; entry") && !raw.contains("sub_") && !raw.contains("loc_"));
    dir.reassemble(target, origin, &raw, image);
    assert_eq!(fs::read(dir.0.join("original.bin")).unwrap(), image);

    Listings {
        annotated,
        raw,
        functions,
        summary: String::from_utf8(output.stderr).unwrap(),
    }
}

#[test]
fn branch_into_an_operand_keeps_both_decodes_and_emits_each_byte_once() {
    for (target, bytes, branch, long, short) in [
        (
            "z80",
            [0x20, 1, 1, 0x3e, 0x42, 0xc9],
            "jr nz,",
            "ld bc,$423e",
            "ld a,$42",
        ),
        (
            "6502",
            [0xd0, 1, 0xad, 0xa9, 0x44, 0x60],
            "bne ",
            "lda $44a9",
            "lda #$44",
        ),
    ] {
        let listing = round_trip(target, 0x4000, &bytes, &[]);
        assert!(listing
            .summary
            .contains("4 instructions, 6/6 bytes reached, 2 shared bytes"));
        assert!(listing.annotated.contains(&format!("{branch}loc_4003")));
        assert!(listing.raw.contains(&format!("{branch}$4003")));
        for source in [listing.annotated, listing.raw] {
            assert!(
                source.contains(&format!("$4002 overlap: {long}")),
                "{source}"
            );
            assert!(
                source.contains(&format!("$4003 overlap: {short}")),
                "{source}"
            );
        }
    }
}

#[test]
fn pointers_calls_inline_operands_and_comments_reach_the_function_index() {
    let bytes = [
        0xcd, 0x10, 0x80, 0x3e, 0x42, // call and two inline operands
        0xcd, 0x11, 0x80, 0, 0xc9, // non-returning call, unreachable NOP and RET
        0x10, 0x80, 0x11, 0x80, 0x12, 0x80, // three pointers, last target only from table
        0xc9, 0xc9, 0xc9,
    ];
    let listing = round_trip(
        "z80",
        0x8000,
        &bytes,
        &[
            "--label",
            "$8000=1start",
            "--comment",
            "32768=Reset",
            "--comment",
            "0x8010=callee",
            "--table",
            "$800a:3",
            "--inline",
            "$8010:2",
            "--noreturn",
            "$8011",
            "--data",
            "$8009:1",
        ],
    );
    assert!(listing
        .summary
        .contains("5 instructions, 9/19 bytes reached"));
    assert!(listing.annotated.contains("sub_1start_8000:"));
    assert!(listing.annotated.contains("call sub_8010"));
    assert!(listing.annotated.contains("dispatch[2] -> $8012"));
    assert!(listing.raw.contains("call $8010"));
    assert!(listing.raw.contains("db $3e,$42"));
    for note in [
        "Reset",
        "callee",
        "inline bytes",
        "dispatch[",
        "table slots",
    ] {
        assert!(listing.annotated.contains(note));
        assert!(!listing.raw.contains(note));
    }
    assert_eq!(
        listing.functions.lines().collect::<Vec<_>>(),
        [
            "address\tname\tentry\tcall_sites\ttable_slots\tcomment",
            "$8000\t1start\ttrue\t\t\tReset",
            "$8010\tsub_8010\tfalse\t$8000\t$800a\tcallee",
            "$8011\tsub_8011\tfalse\t$8005\t$800c\t",
            "$8012\tsub_8012\tfalse\t\t$800e\t",
        ]
    );
}

#[test]
fn ca65_preserves_absolute_accesses_to_zero_page_and_interior_annotations() {
    let image = [
        0xa5, 0x44, 0xad, 0x44, 0x00, 0xbd, 0x44, 0x00, 0x20, 0x0c, 0x10, 0x60, 0xa9, 0x08, 0x60,
    ];
    let listing = round_trip("6502", 0x1000, &image, &["--comment", "$100d=bit mask"]);
    assert!(listing.annotated.contains("jsr sub_100c"));
    assert!(listing.annotated.contains("; bit mask"));
    assert!(!listing.raw.contains("bit mask"));
    for source in [listing.annotated, listing.raw] {
        assert!(source.contains("lda $44"));
        assert!(source.contains("lda a:$0044"));
        assert!(source.contains("lda a:$0044,x"));
        assert!(source.contains("lda #$08"));
    }
}

#[test]
fn relative_targets_wrap_at_either_end_of_the_address_space() {
    for (target, branch, mnemonic) in [("z80", 0x18, "jr"), ("6502", 0xd0, "bne")] {
        for (origin, displacement, to) in [(0, 0xfd, "$ffff"), (0xfffe, 0, "$0000")] {
            let listing = round_trip(target, origin, &[branch, displacement], &[]);
            assert!(listing.annotated.contains(&format!("org ${origin:04x}")));
            assert!(listing
                .raw
                .contains(&format!("address wrap: {mnemonic} {to}")));
        }
    }
}

#[test]
fn index_halves_require_opt_in_and_preserve_ordinary_h_in_memory_forms() {
    let bytes = [
        0xdd, 0x26, 0xa5, 0xfd, 0x2e, 0x3c, 0xdd, 0x65, 0xfd, 0x84, 0xdd, 0x66, 0x80, 0xfd, 0xcb,
        0x7f, 0x7e, 0xc9,
    ];
    let strict = round_trip("z80", 0, &bytes, &[]);
    assert!(strict.summary.contains("0/18 bytes reached"));
    assert!(strict.raw.contains("db $dd,$26,$a5"));
    assert!(!strict.raw.contains("ixh"));
    let opted = round_trip("z80", 0, &bytes, &["--z80-index-halves"]);
    assert!(opted.summary.contains("18/18 bytes reached"));
    for op in [
        "ld ixh,$a5",
        "ld iyl,$3c",
        "ld ixh,ixl",
        "add a,iyh",
        "ld h,(ix-$80)",
        "bit 7,(iy+$7f)",
    ] {
        assert!(opted.raw.contains(op), "missing {op}");
    }
}

#[test]
fn blocked_operands_and_truncated_prefixes_stay_data_without_losing_other_entries() {
    let listing = round_trip(
        "z80",
        0x200,
        &[0x01, 0x22, 0x33, 0xc9, 0xdd, 0xcb, 1],
        &[
            "--data", "$202:1", "--entry", "$200", "--entry", "$203", "--entry", "$204",
        ],
    );
    assert!(listing.summary.contains("1/7 bytes reached"));
    assert!(listing.summary.contains("2 stopped paths"));
    assert!(listing.raw.contains("db $01,$22,$33"));
    assert!(listing.raw.contains("db $dd,$cb,$01"));
    assert!(listing.functions.contains("$0203\t"));
    assert!(!listing.functions.contains("$0200\t"));
    assert!(!listing.functions.contains("$0204\t"));
}

#[test]
fn bad_arguments_and_ranges_leave_existing_files_untouched() {
    let dir = Fixture::new(&[0xc9, 0xc9]);
    for name in ["out.asm", "out.tsv"] {
        fs::write(dir.0.join(name), "keep").unwrap();
    }
    for (args, diagnostic) in [
        (&["--target", "8080"][..], "target"),
        (&["--origin", "65536"], "out of range"),
        (&["--origin", "$ffff"], "16-bit"),
        (&["--entry", "2"], "outside image"),
        (&["--comment", "$2=outside"], "outside image"),
        (&["--comment", "0=first\nsecond"], "annotation"),
        (&["--label", "0=bad-name"], "label"),
        (&["--table", "1:1"], "outside image"),
        (&["--data", "1:2"], "outside image"),
        (&["--inline", "0:0"], "count"),
        (&["--target", "6502", "--z80-index-halves"], "requires"),
        (&["-o", "original.bin"], "different files"),
        (&["-o", "./original.bin"], "different files"),
        (&["--functions", "original.bin"], "different files"),
        (&["--functions", "out.asm"], "different files"),
        (&["--unknown"], "unknown option"),
        (&["--origin"], "needs a value"),
    ] {
        let mut cmd = vec![
            "--target",
            "z80",
            "original.bin",
            "-o",
            "out.asm",
            "--functions",
            "out.tsv",
        ];
        cmd.extend_from_slice(args);
        let result = dir.cli(&cmd);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty());
        assert!(
            text(&result.stderr).contains(diagnostic),
            "{args:?}: {}",
            text(&result.stderr)
        );
        assert_eq!(fs::read(dir.0.join("original.bin")).unwrap(), [0xc9, 0xc9]);
        for name in ["out.asm", "out.tsv"] {
            assert_eq!(fs::read(dir.0.join(name)).unwrap(), b"keep");
        }
    }
}

#[test]
fn all_6502_opcode_bytes_reassemble_via_both_assemblers() {
    // Each entry is independent. RTI and BRK form a small absolute address or
    // end the fallthrough of a one- or two-byte opcode. This exercises all
    // documented forms, including absolute accesses below $0100.
    let mut image = Vec::new();
    let mut entries = Vec::new();
    for op in 0..=255u8 {
        entries.extend(["--entry".to_owned(), (0x8000 + image.len()).to_string()]);
        image.extend([op, 0x40, 0x00, 0x40]);
    }
    let hints = entries.iter().map(String::as_str).collect::<Vec<_>>();
    let listing = round_trip("6502", 0x8000, &image, &hints);
    assert_eq!(listing.functions.lines().count(), 152);
}

#[test]
fn c64_prg_round_trips_with_basic_stub_and_explicit_overrides() {
    // Load at $0801: "10 SYS 2061" followed by 6502 routine at $080d.
    let mut prg = vec![
        0x01, 0x08, // PRG load address $0801
        0x0b, 0x08, 0x0a, 0x00, 0x9e, b'2', b'0', b'6', b'1', 0x00, 0x00, 0x00, 0xa9,
        0x42, // $080d: lda #$42
        0x8d, 0x20, 0xd0, // $080f: sta $d020
        0x60, // $0812: rts
    ];
    let dir = Fixture::new(&prg);
    fs::write(dir.0.join("game.prg"), &prg).unwrap();

    // Auto-detect PRG from .prg extension, seed $080d from BASIC SYS stub,
    // and emit ; Format: prg so as8b defaults to producing an identical .prg.
    let res = dir.cli(&["--target", "6502", "game.prg", "-o", "game.asm"]);
    assert!(res.status.success(), "{}", text(&res.stderr));
    let listing = fs::read_to_string(dir.0.join("game.asm")).unwrap();
    assert!(listing.starts_with("; CPU: 6502\n; Format: prg\n"));
    assert!(listing.contains(".org $0801"));
    assert!(listing.contains("BASIC stub -> SYS $080d"));
    assert!(listing.contains("sub_080d:"));
    assert!(listing.contains("lda #$42"));

    // as8b reads ; CPU: and ; Format: prg and writes game.prg by default.
    fs::remove_file(dir.0.join("game.prg")).unwrap();
    dir.check_tool(Command::new(env!("CARGO_BIN_EXE_as8b")).arg("game.asm"));
    assert_eq!(fs::read(dir.0.join("game.prg")).unwrap(), prg);

    // --raw also preserves ; Format: prg and round-trips byte for byte.
    let raw = dir.cli(&["--target", "6502", "--raw", "game.prg", "-o", "raw.asm"]);
    assert!(raw.status.success(), "{}", text(&raw.stderr));
    let raw_text = fs::read_to_string(dir.0.join("raw.asm")).unwrap();
    assert!(raw_text.starts_with("; CPU: 6502\n; Format: prg\n"));
    dir.check_tool(Command::new(env!("CARGO_BIN_EXE_as8b")).arg("raw.asm"));
    assert_eq!(fs::read(dir.0.join("raw.prg")).unwrap(), prg);

    // Format override works on non-.prg filenames and can also strip header with --format raw.
    let explicit = dir.cli(&[
        "--target",
        "6502",
        "--format",
        "prg",
        "original.bin",
        "-o",
        "from_bin.asm",
    ]);
    assert!(explicit.status.success(), "{}", text(&explicit.stderr));
    dir.check_tool(Command::new(env!("CARGO_BIN_EXE_as8b")).args([
        "--format",
        "raw",
        "from_bin.asm",
        "-o",
        "payload.bin",
    ]));
    assert_eq!(fs::read(dir.0.join("payload.bin")).unwrap(), &prg[2..]);

    // Reject --origin with PRG input and reject truncated PRG images.
    let bad_origin = dir.cli(&["--target", "6502", "--origin", "$0801", "game.prg"]);
    assert!(!bad_origin.status.success());
    assert!(text(&bad_origin.stderr).contains("--origin"));

    prg.truncate(2);
    fs::write(dir.0.join("empty.prg"), &prg).unwrap();
    let bad_len = dir.cli(&["--target", "6502", "empty.prg"]);
    assert!(!bad_len.status.success());
    assert!(text(&bad_len.stderr).contains("2-byte load address"));

    // Pure machine-code PRG (no BASIC stub) defaults entry to its header origin.
    let pure = [0x00, 0xc0, 0xea, 0x60]; // $C000: nop; rts
    fs::write(dir.0.join("pure.prg"), pure).unwrap();
    let pure_res = dir.cli(&["--target", "6502", "pure.prg", "-o", "pure.asm"]);
    assert!(pure_res.status.success(), "{}", text(&pure_res.stderr));
    let pure_asm = fs::read_to_string(dir.0.join("pure.asm")).unwrap();
    assert!(pure_asm.contains(".org $c000"));
    assert!(pure_asm.contains("sub_c000:"));
    dir.check_tool(Command::new(env!("CARGO_BIN_EXE_as8b")).args([
        "pure.asm",
        "-o",
        "rebuilt.prg",
    ]));
    assert_eq!(fs::read(dir.0.join("rebuilt.prg")).unwrap(), pure);
}

#[test]
fn m68000_linear32_vectors_relative_tables_and_symbolic_calls_round_trip() {
    // Origin $03a000 (above 64 KiB):
    //   $03a000: dc.l $0003a008  (32-bit pointer table entry -> reset_03a008)
    //   $03a004: dc.w $001e,$0020 (relative word table @ $03a004 -> $03a022, $03a024)
    //   $03a008: movem.l d0-d7/a0-a6,-(a7)
    //   $03a00c: andi.b #$ffdf,$0728(a5)  (Capcom complement byte immediate)
    //   $03a012: jsr $03a022.l
    //   $03a018: jsr $03a024(pc)
    //   $03a01c: dbf d0,$03a008
    //   $03a020: bra.b $03a024
    //   $03a022: nop
    //   $03a024: rts
    let image: &[u8] = &[
        0x00, 0x03, 0xa0, 0x08, // $03a000: 32-bit pointer -> $03a008
        0x00, 0x1e, 0x00,
        0x20, // $03a004: 2 signed words relative to $03a004 -> $03a022, $03a024
        0x48, 0xe7, 0xff, 0xfe, // $03a008: movem.l d0-d7/a0-a6,-(a7)
        0x02, 0x2d, 0xff, 0xdf, 0x07, 0x28, // $03a00c: andi.b #$ffdf,$0728(a5)
        0x4e, 0xb9, 0x00, 0x03, 0xa0, 0x22, // $03a012: jsr $03a022.l
        0x4e, 0xba, 0x00, 0x0a, // $03a018: jsr $03a024(pc)
        0x51, 0xc8, 0xff, 0xea, // $03a01c: dbf d0,$03a008
        0x60, 0x02, // $03a020: bra.b $03a024
        0x4e, 0x71, // $03a022: nop
        0x4e, 0x75, // $03a024: rts
    ];
    let listing = round_trip(
        "68000",
        0x03a000,
        image,
        &[
            "--table",
            "$03a000:1",
            "--rel-table",
            "$03a004:2",
            "--label",
            "$03a008=reset",
        ],
    );
    assert!(
        listing.summary.contains(
            "3 routines, 8 instructions, 30/38 bytes reached, 0 shared bytes, 0 stopped paths"
        ),
        "{}",
        listing.summary
    );
    assert!(listing.annotated.contains("org $03a000"));
    assert!(listing.annotated.contains("reset_03a008:"));
    assert!(listing.annotated.contains("movem.l d0-d7/a0-a6,-(a7)"));
    assert!(listing.annotated.contains("andi.b #$ffdf,$0728(a5)"));
    assert!(listing.annotated.contains("jsr sub_03a022.l"));
    assert!(listing.annotated.contains("jsr sub_03a024(pc)"));
    assert!(listing.annotated.contains("dbf d0,reset_03a008"));
    assert!(listing.annotated.contains("bra.b sub_03a024"));
    assert!(listing.functions.contains("$03a008\treset\ttrue"));
    assert!(listing
        .functions
        .contains("$03a022\tsub_03a022\tfalse\t$03a012\t$03a004"));
    assert!(listing
        .functions
        .contains("$03a024\tsub_03a024\tfalse\t$03a018\t$03a006"));
}

#[test]
fn mc6809_big_endian_vectors_indexed_modes_and_puls_pc_returns_round_trip() {
    // Origin $e000:
    //   $e000: fdb $e004        (big-endian routine table -> reset_e004)
    //   $e002: fdb $001e        (relative word table -> $e020)
    //   $e004: pshs a,b,x,y     (34 36)
    //   $e006: lda #$48         (86 48)
    //   $e008: tfr a,dp         (1f 8b)
    //   $e00a: ldd <$10         (dc 10 — direct page)
    //   $e00c: std $0010        (fd 00 10 — extended below $0100!)
    //   $e00f: leax <$e020,pcr  (30 8c 0e)
    //   $e012: ldy >$5000,x     (10 ae 89 50 00)
    //   $e017: lbsr $e020       (17 00 06)
    //   $e01a: lbne $e004       (10 26 ff e6)
    //   $e01e: puls a,b,x,y,pc  (35 b6 — stops control flow before $ff padding)
    //   $e020: rts              (39)
    //   $e021: fcb $ff          (unreached data byte after puls ...,pc / rts)
    let image: &[u8] = &[
        0xe0, 0x04, // $e000: pointer -> $e004
        0x00, 0x1e, // $e002: rel word -> $e020
        0x34, 0x36, // $e004: pshs a,b,x,y
        0x86, 0x48, // $e006: lda #$48
        0x1f, 0x8b, // $e008: tfr a,dp
        0xdc, 0x10, // $e00a: ldd <$10
        0xfd, 0x00, 0x10, // $e00c: std $0010
        0x30, 0x8c, 0x0e, // $e00f: leax <$e020,pcr
        0x10, 0xae, 0x89, 0x50, 0x00, // $e012: ldy >$5000,x
        0x17, 0x00, 0x06, // $e017: lbsr $e020
        0x10, 0x26, 0xff, 0xe6, // $e01a: lbne $e004
        0x35, 0xb6, // $e01e: puls a,b,x,y,pc
        0x39, // $e020: rts
        0xff, // $e021: unreached padding byte
    ];
    let listing = round_trip(
        "mc6809",
        0xe000,
        image,
        &[
            "--table",
            "$e000:1",
            "--rel-table",
            "$e002:1",
            "--label",
            "$e004=reset",
        ],
    );
    assert!(
        listing.summary.contains(
            "2 routines, 11 instructions, 29/34 bytes reached, 0 shared bytes, 0 stopped paths"
        ),
        "{}",
        listing.summary
    );
    assert!(listing.annotated.contains("org $e000"));
    assert!(listing.annotated.contains("reset_e004:"));
    assert!(listing.annotated.contains("pshs a,b,x,y"));
    assert!(listing.annotated.contains("tfr a,dp"));
    assert!(listing.annotated.contains("ldd <$10"));
    assert!(listing.annotated.contains("std $0010"));
    assert!(listing.annotated.contains("leax <$e020,pcr"));
    assert!(listing.annotated.contains("ldy >$5000,x"));
    assert!(listing.annotated.contains("lbsr sub_e020"));
    assert!(listing.annotated.contains("lbne reset_e004"));
    assert!(listing.annotated.contains("puls a,b,x,y,pc"));
    assert!(listing.annotated.contains("fcb $ff"));
    assert!(listing.functions.contains("$e004\treset\ttrue"));
    assert!(listing
        .functions
        .contains("$e020\tsub_e020\tfalse\t$e017\t$e002"));
}
