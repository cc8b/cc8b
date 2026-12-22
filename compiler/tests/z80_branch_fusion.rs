//! Native differential execution of branch fusion, independent of C
//! lowering. Raw, previous-pass, and combined code share the same bus contract.
#[path = "../src/targets/z80/backend/machine.rs"]
mod machine;
#[path = "z80_support/mod.rs"]
mod z80_support;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use z80_support::Cpu;

type Slots = BTreeMap<String, (usize, usize)>;
static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "z80-branch-fusion-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn assemble(&self, name: &str, body: &str, slots: &Slots) -> (Cpu, usize) {
        let mut text = String::from("INPUT EQU 0x9000\nOUTPUT EQU 0x9010\n");
        for (name, (address, _)) in slots {
            text.push_str(&format!("{name} EQU {address}\n"));
        }
        text.push_str("ORG 0x4000\n");
        text.push_str(body);
        let source = self.0.join(format!("{name}.asm"));
        let binary = source.with_extension("bin");
        fs::write(&source, text).unwrap();
        let assembler = std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into());
        let result = Command::new(assembler)
            .arg("--bin")
            .arg(&source)
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}: {}",
            source.display(),
            String::from_utf8_lossy(&result.stderr)
        );
        let bytes = fs::read(binary).unwrap();
        let mut cpu = Cpu::new(&bytes, 0x4000);
        cpu.allow_memory(0x1000, 0x1000);
        cpu.allow_memory(0x8ff0, 80);
        cpu.trace(0x9000, 64);
        (cpu, bytes.len())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn optimized(source: &str, enabled: bool) -> String {
    machine::clean_with_options(
        source,
        &Slots::new(),
        &BTreeSet::new(),
        &machine::MachineOptions {
            cfg_registers: true,
            branch_fusion: enabled,
            ..Default::default()
        },
    )
}
fn run(cpu: &mut Cpu, flags: u8, count: u8) {
    cpu.memory[0x9000..0x9040].fill(0);
    cpu.memory[0x9000] = flags;
    cpu.memory[0x9001] = 0xa5;
    cpu.memory[0x9002] = count;
    cpu.call(0x4000).unwrap();
}
fn equal(a: &Cpu, b: &Cpu) {
    assert_eq!(&a.memory[0x9010..0x9020], &b.memory[0x9010..0x9020]);
    assert_eq!(a.accesses, b.accesses, "observable bus order");
}
const CONDITIONS: [(&str, &str, u8, bool); 8] = [
    ("z", "nz", 0x40, true),
    ("nz", "z", 0x40, false),
    ("c", "nc", 1, true),
    ("nc", "c", 1, false),
    ("pe", "po", 4, true),
    ("po", "pe", 4, false),
    ("m", "p", 0x80, true),
    ("p", "m", 0x80, false),
];
const PREFIX: &str = "ld hl,(INPUT)\npush hl\npop af\n";
const CAPTURE: &str = "ld (OUTPUT),a\npush af\npop hl\nld (OUTPUT+1),hl\nret\n";
#[test]
fn every_condition_and_flag_matches_raw_disabled_and_handwritten_inversion() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let mut old_total = 0;
    let mut new_total = 0;
    for (cond, inverse, mask, set) in CONDITIONS {
        for conditional in ["jp", "jr"] {
            if conditional == "jr" && !matches!(cond, "z" | "nz" | "c" | "nc") {
                continue;
            }
            for unconditional in ["jp", "jr"] {
                for aliases in [false, true] {
                    let target = if aliases { "yes_alias" } else { "yes" };
                    let fallthrough = if aliases { "__eb_label_next:\n" } else { "" };
                    let aliases = if aliases {
                        "yes_alias:\n; adjacent aliases preserve the entry point\n"
                    } else {
                        ""
                    };
                    let body=format!("entry:\n{PREFIX}{conditional} {cond},{target}\n{fallthrough}; comment between the two branches\n{unconditional} no\n; fallthrough comment\nyes:\n{aliases}ld a,69\n{CAPTURE}no:\nld a,150\n{CAPTURE}");
                    let hand=format!("entry:\n{PREFIX}jp {inverse},no\nyes:\n{aliases}ld a,69\n{CAPTURE}no:\nld a,150\n{CAPTURE}");
                    let before = optimized(&body, false);
                    let after = optimized(&body, true);
                    let (mut raw, _) = fixture.assemble("raw", &body, &slots);
                    let (mut old, old_bytes) = fixture.assemble("disabled", &before, &slots);
                    let (mut new, new_bytes) = fixture.assemble("enabled", &after, &slots);
                    let (mut hand, _) = fixture.assemble("hand", &hand, &slots);
                    assert!(
                        new_bytes < old_bytes,
                        "{conditional} {cond}, {unconditional}\n{after}"
                    );
                    if matches!(cond, "po" | "pe" | "p" | "m") {
                        assert!(after.contains(&format!("jp {inverse},no")), "{after}");
                    }
                    old_total += old_bytes;
                    new_total += new_bytes;
                    for flags in 0..=255u8 {
                        for cpu in [&mut raw, &mut old, &mut new, &mut hand] {
                            run(cpu, flags, 0);
                        }
                        equal(&raw, &old);
                        equal(&raw, &new);
                        equal(&raw, &hand);
                        assert_eq!(
                            new.memory[0x9010],
                            if (flags & mask != 0) == set { 69 } else { 150 }
                        );
                        assert_eq!(new.memory[0x9011], flags, "all AF bits remain live");
                    }
                }
            }
        }
    }
    eprintln!("condition/alias opcode corpus CODE {old_total}→{new_total}");
}
#[test]
fn private_fallthrough_labels_keep_addressed_and_dispatch_entries() {
    for entry in [
        "ld hl,__eb_label_arm+1\nld (OUTPUT),hl",
        "ld a,LOW (__eb_label_arm+1)\nld (OUTPUT),a",
        "jp (hl) ; cc8b targets: __eb_label_arm,yes",
        "djnz __eb_label_arm",
    ] {
        let source = format!(
            "{entry}\njp c,yes\n__eb_label_arm:\njp no\nyes:\nld a,1\n{CAPTURE}no:\nld a,2\n{CAPTURE}"
        );
        let after = optimized(&source, true);
        assert!(after.contains("__eb_label_arm:"), "{entry}\n{after}");
        assert!(!after.contains("nc,no"), "{entry}\n{after}");
    }
}

#[test]
fn unreachable_returns_stop_at_conditional_edges_and_independent_entries() {
    for transfer in ["ret", "jp external", "jr loop_body"] {
        let source = format!("loop_body:\nld (OUTPUT),a\n{transfer}\nret\n");
        let after = optimized(&source, true);
        assert_eq!(
            after.lines().filter(|s| s.trim() == "ret").count(),
            usize::from(transfer == "ret"),
            "{after}"
        );
    }
    for edge in ["jp c,external", "ret nc", "jp external\nalternate:"] {
        let source = format!("entry:\n{edge}\nret\n");
        let after = optimized(&source, true);
        assert!(after.lines().any(|s| s.trim() == "ret"), "{after}");
    }
}

#[test]
fn same_target_folding_keeps_flags_and_all_memory_effects() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (cond, _, _, _) in CONDITIONS {
        let source=format!("entry:\n{PREFIX}jp {cond},destination\njp destination\nunused:\nld (OUTPUT+8),a\ndestination:\nld a,37\n{CAPTURE}");
        let after = optimized(&source, true);
        let before = optimized(&source, false);
        let (mut raw, _) = fixture.assemble("raw-same", &source, &slots);
        let (mut old, old_bytes) = fixture.assemble("old-same", &before, &slots);
        let (mut new, new_bytes) = fixture.assemble("new-same", &after, &slots);
        assert!(new_bytes < old_bytes, "{after}");
        for flags in 0..=255u8 {
            run(&mut raw, flags, 0);
            run(&mut old, flags, 0);
            run(&mut new, flags, 0);
            equal(&raw, &old);
            equal(&raw, &new);
            assert_eq!(new.memory[0x9011], flags);
        }
    }
}
#[test]
fn inversion_rechecks_positive_and_negative_jr_limits() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for padding in [122usize, 123, 124, 125, 240] {
        let nops = "nop\n".repeat(padding);
        let source=format!("entry:\n{PREFIX}jp z,yes\njp no\nyes:\n{nops}ld a,1\njr done\nno:\nld a,2\ndone:\n{CAPTURE}");
        let after = optimized(&source, true);
        let (mut raw, _) = fixture.assemble("raw-forward", &source, &slots);
        let (mut new, _) = fixture.assemble("new-forward", &after, &slots);
        assert!(
            after.contains(if padding <= 123 {
                "jr nz,no"
            } else {
                "jp nz,no"
            }),
            "padding {padding}: {after}"
        );
        for flags in 0..=255 {
            run(&mut raw, flags, 0);
            run(&mut new, flags, 0);
            equal(&raw, &new);
        }
    }
    for padding in [114usize, 115, 116, 117, 240] {
        let nops = "nop\n".repeat(padding);
        let source=format!("entry:\n{PREFIX}jp start\ntarget:\nld a,1\n{CAPTURE}{nops}start:\njp z,next\njp target\nnext:\nld a,2\n{CAPTURE}");
        let after = optimized(&source, true);
        let (mut raw, _) = fixture.assemble("raw-backward", &source, &slots);
        let (mut new, _) = fixture.assemble("new-backward", &after, &slots);
        assert!(
            after.contains(if padding <= 115 {
                "jr nz,target"
            } else {
                "jp nz,target"
            }),
            "padding {padding}: {after}"
        );
        for flags in 0..=255 {
            run(&mut raw, flags, 0);
            run(&mut new, flags, 0);
            equal(&raw, &new);
        }
    }
}
#[test]
fn crossed_loops_preserve_dynamic_flags_and_djnz_counter() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (cond, _, _, _) in CONDITIONS {
        let source=format!("entry:\nld a,(INPUT+2)\nld b,a\n{PREFIX}ld c,0\nloop:\njp {cond},then\njp otherwise\nthen:\ninc c\njp joined\notherwise:\ninc c\ninc c\njoined:\ndjnz loop\nld a,c\n{CAPTURE}");
        let after = optimized(&source, true);
        assert!(after.contains("djnz loop"), "{after}");
        let (mut raw, _) = fixture.assemble("raw-loop", &source, &slots);
        let (mut new, _) = fixture.assemble("new-loop", &after, &slots);
        for flags in 0..=255 {
            for count in [0, 1, 2, 7, 128, 255] {
                run(&mut raw, flags, count);
                run(&mut new, flags, count);
                equal(&raw, &new);
            }
        }
    }
    let source = format!(
        "entry:\nld a,(INPUT+2)\nld b,a\n{PREFIX}djnz same\njp same\nsame:\nld a,b\n{CAPTURE}"
    );
    let after = optimized(&source, true);
    assert!(after.contains("djnz same"));
    let (mut raw, _) = fixture.assemble("raw-djnz", &source, &slots);
    let (mut new, _) = fixture.assemble("new-djnz", &after, &slots);
    for flags in 0..=255 {
        for count in 0..=255 {
            run(&mut raw, flags, count);
            run(&mut new, flags, count);
            equal(&raw, &new);
            assert_eq!(new.memory[0x9010], count.wrapping_sub(1));
            assert_eq!(new.memory[0x9011], flags);
        }
    }
}
#[test]
fn unknown_targets_and_intervening_entry_labels_are_not_inverted() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for target in ["external", "24576", "(hl)"] {
        let setup = if target == "(hl)" {
            "ld hl,24576\n"
        } else {
            ""
        };
        let body = format!("entry:\n{PREFIX}{setup}jp c,yes\njp {target}\nyes:\nld a,1\n{CAPTURE}");
        let after = optimized(&body, true);
        assert!(after.contains(&format!("jp {target}")), "{after}");
        let source = format!("external equ 24576\n{body}");
        let optimized = format!("external equ 24576\n{after}");
        let (mut raw, _) = fixture.assemble("raw-external", &source, &slots);
        let (mut new, _) = fixture.assemble("new-external", &optimized, &slots);
        // Independently encoded external continuation writes A=2 and captured AF.
        let external = [
            0x3e, 2, 0x32, 0x10, 0x90, 0xf5, 0xe1, 0x22, 0x11, 0x90, 0xc9,
        ];
        raw.add_code(&external, 0x6000);
        new.add_code(&external, 0x6000);
        for flags in 0..=255 {
            run(&mut raw, flags, 0);
            run(&mut new, flags, 0);
            equal(&raw, &new);
        }
    }
    let source=format!("entry:\n{PREFIX}ld a,(INPUT+2)\nor a\njr nz,alternate\n{PREFIX}jp c,yes\nsecond_entry:\njp no\nyes:\nld a,1\n{CAPTURE}no:\nld a,2\n{CAPTURE}alternate:\njp second_entry\n");
    let after = optimized(&source, true);
    let (mut raw, _) = fixture.assemble("raw-entry", &source, &slots);
    let (mut new, _) = fixture.assemble("new-entry", &after, &slots);
    for flags in 0..=255 {
        for count in [0, 1] {
            run(&mut raw, flags, count);
            run(&mut new, flags, count);
            equal(&raw, &new);
            if count == 1 {
                assert_eq!(new.memory[0x9010], 2);
            }
        }
    }
}

#[test]
fn return_shortcuts_preserve_all_conditions_live_results_and_fallthrough() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for cfg in [false, true] {
        for (cond, _, mask, set) in CONDITIONS {
            for width in [1, 2, 4] {
                let body = format!(
                    "entry:\n{PREFIX}ld hl,0x1234\nld de,0x8765\njp {cond},done_alias\nld a,(INPUT+2)\nld hl,0x4567\nld de,0xabcd\nld (OUTPUT),a\ndone:\n; multiple names for the return\ndone_alias:\nret\n"
                );
                let hand = body.replace(&format!("jp {cond},done_alias"), &format!("ret {cond}"));
                let compile = |enabled| {
                    machine::clean_with_options(
                        &body,
                        &slots,
                        &BTreeSet::new(),
                        &machine::MachineOptions {
                            cfg_registers: cfg,
                            branch_fusion: enabled,
                            return_registers: match width {
                                1 => BTreeSet::from(["a".into()]),
                                2 => BTreeSet::from(["hl".into()]),
                                _ => BTreeSet::from(["de".into(), "hl".into()]),
                            },
                            ..Default::default()
                        },
                    )
                };
                let before = compile(false);
                let after = compile(true);
                assert!(after.contains(&format!("ret {cond}\n")), "{after}");
                let (mut raw, _) = fixture.assemble("raw-ret", &body, &slots);
                let (mut old, old_size) = fixture.assemble("old-ret", &before, &slots);
                let (mut new, new_size) = fixture.assemble("new-ret", &after, &slots);
                let (mut hand, _) = fixture.assemble("hand-ret", &hand, &slots);
                assert!(new_size < old_size);
                // The caller records exactly the promised return registers,
                // plus F independently of the caller-clobbered A value.
                let mut caller = vec![0xcd, 0x00, 0x40];
                match width {
                    1 => caller.extend([0x32, 0x18, 0x90]),
                    2 => caller.extend([0x22, 0x18, 0x90]),
                    _ => caller.extend([0x22, 0x18, 0x90, 0xed, 0x53, 0x1a, 0x90]),
                }
                caller.extend([0xf5, 0xc1, 0x79, 0x32, 0x1e, 0x90, 0xc9]);
                for cpu in [&mut raw, &mut old, &mut new, &mut hand] {
                    cpu.add_code(&caller, 0xe000);
                }
                for flags in 0..=255u8 {
                    let early = (flags & mask != 0) == set;
                    for cpu in [&mut raw, &mut old, &mut new, &mut hand] {
                        cpu.memory[0x9000..0x9040].fill(0);
                        cpu.memory[0x9000] = flags;
                        cpu.memory[0x9001] = 0xa5;
                        cpu.memory[0x9002] = 0x5a;
                        cpu.call(0xe000).unwrap();
                    }
                    equal(&raw, &old);
                    equal(&raw, &new);
                    equal(&raw, &hand);
                    assert_eq!(new.memory[0x901e], flags);
                    assert_eq!(new.memory[0x9010], if early { 0 } else { 0x5a });
                    let expected: u32 = match (width, early) {
                        (1, true) => 0xa5,
                        (1, false) => 0x5a,
                        (2, true) => 0x1234,
                        (2, false) => 0x4567,
                        (_, true) => 0x87651234,
                        (_, false) => 0xabcd4567,
                    };
                    assert_eq!(
                        &new.memory[0x9018..0x9018 + width],
                        &expected.to_le_bytes()[..width]
                    );
                }
            }
        }
    }
}

#[test]
fn return_shortcuts_require_an_actual_local_unconditional_return() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for first in ["nop\n", "ret z\n", "ld a,(INPUT+3)\nld (OUTPUT+1),a\n"] {
        let body = format!(
            "entry:\n{PREFIX}jp c,target\nld a,33\nld (OUTPUT),a\nret\ntarget:\n{first}ld a,72\nld (OUTPUT),a\nret\n"
        );
        let after = optimized(&body, true);
        assert!(!after.contains("ret c\n"), "{after}");
        let (mut raw, _) = fixture.assemble("raw-not-ret", &body, &slots);
        let (mut new, _) = fixture.assemble("new-not-ret", &after, &slots);
        for flags in 0..=255 {
            run(&mut raw, flags, 0);
            run(&mut new, flags, 0);
            equal(&raw, &new);
        }
    }
    // A RET at an external/numeric destination is deliberately not inferred.
    for target in ["external", "24576", "(hl)"] {
        let setup = if target == "(hl)" {
            "ld hl,24576\n"
        } else {
            ""
        };
        let body = format!("entry:\n{PREFIX}{setup}jp {target}\nret\n");
        let after = optimized(&body, true);
        assert!(after.contains(&format!("jp {target}")), "{after}");
        let (mut raw, _) = fixture.assemble(
            "raw-external-ret",
            &format!("external equ 24576\n{body}"),
            &slots,
        );
        let (mut new, _) = fixture.assemble(
            "new-external-ret",
            &format!("external equ 24576\n{after}"),
            &slots,
        );
        raw.add_code(&[0xc9], 0x6000);
        new.add_code(&[0xc9], 0x6000);
        for flags in 0..=255 {
            run(&mut raw, flags, 0);
            run(&mut new, flags, 0);
            equal(&raw, &new);
        }
    }
    // Unconditional local transfer can become RET, but a jump to the next
    // return labels should simply disappear without introducing extra returns.
    for immediate in [false, true] {
        let skipped = if immediate {
            ""
        } else {
            "ld a,(INPUT+2)\nld (OUTPUT),a\n"
        };
        let body =
            format!("entry:\n{PREFIX}jp done_alias\n{skipped}done:\n; comment\ndone_alias:\nret\n");
        let before = optimized(&body, false);
        let after = optimized(&body, true);
        let (mut raw, _) = fixture.assemble("raw-unconditional-ret", &body, &slots);
        let (mut old, old_size) = fixture.assemble("old-unconditional-ret", &before, &slots);
        let (mut new, new_size) = fixture.assemble("new-unconditional-ret", &after, &slots);
        assert!(new_size <= old_size);
        for flags in 0..=255 {
            run(&mut raw, flags, 0x5a);
            run(&mut old, flags, 0x5a);
            run(&mut new, flags, 0x5a);
            equal(&raw, &old);
            equal(&raw, &new);
        }
    }
}

#[test]
fn conditional_return_matches_handwritten_all_flags_and_costs() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (cond, inverse, mask, set) in CONDITIONS {
        for jump in ["jp", "jr"] {
            if jump == "jr" && !matches!(cond, "z" | "nz" | "c" | "nc") {
                continue;
            }
            let source = format!(
                "{PREFIX}{jump} {cond},next_block\n__eb_label_exit:\nret\nnext_block:\n{CAPTURE}"
            );
            let hand = format!("{PREFIX}ret {inverse}\n{CAPTURE}");
            let output = optimized(&source, true);
            assert!(output.contains(&format!("ret {inverse}")), "{output}");
            let (mut raw, original) = fixture.assemble("source", &source, &slots);
            let (mut new, bytes) = fixture.assemble("compiled", &output, &slots);
            let (mut reference, expected) = fixture.assemble("hand", &hand, &slots);
            assert_eq!(bytes, expected);
            assert!(bytes < original);
            for flags in 0..=255 {
                for cpu in [&mut raw, &mut new, &mut reference] {
                    run(cpu, flags, 0);
                }
                equal(&raw, &new);
                equal(&reference, &new);
                assert_eq!(new.cycles, reference.cycles);
                assert!(new.cycles < raw.cycles);
                assert_eq!(new.memory[0x9010] != 0, (flags & mask != 0) == set);
            }
        }
    }
}

#[test]
fn conditional_return_preserves_independent_return_entries() {
    for edge in [
        "djnz __eb_label_exit",
        "jp (hl) ; cc8b targets: __eb_label_exit,other",
    ] {
        let source =
            format!("jp c,more\n__eb_label_exit:\nret\nmore:\nld a,(INPUT)\n{edge}\nother:\nret\n");
        let after = optimized(&source, true);
        assert!(!after.contains("ret nc"), "{after}");
        assert!(after.contains("__eb_label_exit:\n    ret"), "{after}");
    }
}

#[test]
fn guarded_assignments_match_handwritten_select_for_every_condition() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (condition, inverse, _, _) in CONDITIONS {
        for other in ["ld a,71", "ld a,(INPUT+2)", "xor a"] {
            let body = format!("{PREFIX}jp {condition},other\n__eb_label_first:\nld a,29\njp done\nother:\n{other}\ndone:\n{CAPTURE}");
            let output = optimized(&body, true);
            let branch = if matches!(condition, "z" | "nz" | "c" | "nc") {
                "jr"
            } else {
                "jp"
            };
            let hand =
                format!("{PREFIX}ld a,29\n{branch} {inverse},done\n{other}\ndone:\n{CAPTURE}");
            let (mut raw, _) = fixture.assemble("raw-select", &body, &slots);
            let (mut old, old_size) =
                fixture.assemble("old-select", &optimized(&body, false), &slots);
            let (mut new, new_size) = fixture.assemble("new-select", &output, &slots);
            let (mut hand, hand_size) = fixture.assemble("hand-select", &hand, &slots);
            assert_eq!(new_size, hand_size, "{output}");
            assert_eq!(old_size - new_size, 2);
            for flags in 0..=255 {
                for cpu in [&mut raw, &mut old, &mut new, &mut hand] {
                    run(cpu, flags, flags.wrapping_add(1));
                }
                equal(&raw, &old);
                equal(&raw, &new);
                equal(&raw, &hand);
                assert_eq!(new.cycles, hand.cycles);
            }
        }
    }
}

#[test]
fn select_does_not_speculate_reads_or_cross_a_second_entry() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (first, second, setup, entry) in [
        ("ld a,(INPUT+2)", "ld a,42", "", ""),
        ("ld a,7", "ld a,a", "", ""),
        ("ld h,7", "ld h,(hl)", "ld hl,INPUT\n", ""),
        ("ld a,7", "ld a,42", "", "entry2:\n"),
        ("ld a,7", "ld a,42", "jp z,__eb_label_first\n", ""),
    ] {
        let body = format!("{PREFIX}{setup}jp c,other\n{entry}__eb_label_first:\n{first}\njp done\nother:\n{second}\ndone:\nld (OUTPUT+4),hl\n{CAPTURE}");
        let output = optimized(&body, true);
        let (mut raw, _) = fixture.assemble("raw-no-select", &body, &slots);
        let (mut new, _) = fixture.assemble("new-no-select", &output, &slots);
        for flags in 0..=255 {
            run(&mut raw, flags, flags);
            run(&mut new, flags, flags);
            equal(&raw, &new);
        }
    }
}

#[test]
fn guarded_direct_calls_and_tail_jumps_match_hand_code() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (condition, inverse, _, _) in CONDITIONS {
        for op in ["call", "jp"] {
            let body = format!(
                "{PREFIX}jp {condition},done\n__eb_label_first:\n{op} callee\ndone:\n{CAPTURE}"
            );
            let callee = "callee:\nld (OUTPUT+4),a\ninc a\nret\n";
            let output = machine::clean_with_options(
                &body,
                &slots,
                &BTreeSet::new(),
                &machine::MachineOptions {
                    cfg_registers: true,
                    branch_fusion: true,
                    calls: BTreeMap::from([(
                        "callee".into(),
                        machine::CallAbi {
                            argument_registers: BTreeSet::from(["a".into()]),
                        },
                    )]),
                    ..Default::default()
                },
            );
            let hand = format!("{PREFIX}{op} {inverse},callee\n{CAPTURE}{callee}");
            let (mut raw, _) = fixture.assemble("raw-guard", &format!("{body}{callee}"), &slots);
            let (mut old, old_size) = fixture.assemble(
                "old-guard",
                &format!("{}{callee}", optimized(&body, false)),
                &slots,
            );
            let (mut new, new_size) =
                fixture.assemble("new-guard", &format!("{output}{callee}"), &slots);
            let (mut hand, hand_size) = fixture.assemble("hand-guard", &hand, &slots);
            assert_eq!(new_size, hand_size, "{output}");
            assert!(old_size > new_size);
            for flags in 0..=255 {
                for cpu in [&mut raw, &mut old, &mut new, &mut hand] {
                    run(cpu, flags, 0);
                }
                equal(&raw, &old);
                equal(&raw, &new);
                equal(&raw, &hand);
                assert_eq!(new.cycles, hand.cycles);
                assert!(new.cycles <= old.cycles);
            }
        }
    }
}
