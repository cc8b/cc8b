//! Word-spill prototype: full-value and hardware-pair interference checks.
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
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "z80-word-promotion-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn assemble(&self, name: &str, body: &str, slots: &Slots) -> (Cpu, usize) {
        let mut source = String::from("INPUT EQU 0x9000\nOUTPUT EQU 0x9010\n");
        for (symbol, (address, _)) in slots {
            source.push_str(&format!("{symbol} EQU {address}\n"));
        }
        source.push_str("ORG 0x4000\n");
        source.push_str(body);
        let path = self.0.join(format!("{name}.asm"));
        let binary = path.with_extension("bin");
        fs::write(&path, source).unwrap();
        let assembler = std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into());
        let result = Command::new(assembler)
            .arg("--bin")
            .arg(&path)
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}: {}",
            path.display(),
            String::from_utf8_lossy(&result.stderr)
        );
        let image = fs::read(binary).unwrap();
        let size = image.len();
        let mut cpu = Cpu::new(&image, 0x4000);
        cpu.allow_memory(0x1000, 0x1000);
        cpu.allow_memory(0x9000, 64);
        cpu.trace(0x9000, 64);
        (cpu, size)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
fn slots(items: &[(&str, usize, usize)]) -> Slots {
    items
        .iter()
        .map(|&(name, at, size)| (name.to_owned(), (at, size)))
        .collect()
}
fn run(cpu: &mut Cpu, input: &[u8]) {
    cpu.memory[0x1000..0x2000].fill(0xa5);
    cpu.memory[0x9000..0x9040].fill(0xcc);
    cpu.memory[0x9000..0x9000 + input.len()].copy_from_slice(input);
    cpu.call(0x4000).unwrap();
}
fn equal(left: &Cpu, right: &Cpu) {
    assert_eq!(&left.memory[0x9010..0x9020], &right.memory[0x9010..0x9020]);
    assert_eq!(
        left.accesses, right.accesses,
        "user memory access sequence changed"
    );
}

fn options(enabled: bool) -> machine::MachineOptions {
    machine::MachineOptions {
        cfg_registers: true,
        instruction_combine: true,
        address_retention: true,
        spill_promotion: true,
        word_promotion: enabled,
        spill_webs: true,
        isolated_frame: true,
        calls: BTreeMap::from([("clobber".into(), machine::CallAbi::default())]),
        ..Default::default()
    }
}

fn compare(
    fixture: &Fixture,
    name: &str,
    source: &str,
    slots: &Slots,
    pinned: &BTreeSet<String>,
    strict_saving: bool,
    inputs: impl IntoIterator<Item = Vec<u8>>,
) -> String {
    let baseline = machine::clean_with_options(source, slots, pinned, &options(false));
    let candidate = machine::clean_with_options(source, slots, pinned, &options(true));
    let (mut raw, _) = fixture.assemble(&format!("{name}-raw"), source, slots);
    let (mut control, old) = fixture.assemble(&format!("{name}-control"), &baseline, slots);
    let (mut optimized, new) = fixture.assemble(&format!("{name}-candidate"), &candidate, slots);
    assert!(new <= old, "{name}: {old}->{new}\n{candidate}");
    if strict_saving {
        assert!(new < old, "{name}: {old}->{new}\n{candidate}");
    }
    for input in inputs {
        for cpu in [&mut raw, &mut control, &mut optimized] {
            run(cpu, &input);
        }
        equal(&raw, &control);
        equal(&raw, &optimized);
    }
    eprintln!("Z80 promotion {name}: {old}->{new} bytes");
    candidate
}

#[test]
fn full_word_domain_matches_handwritten_pair_storage_and_all_flags() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 2)]);
    let source = "entry:\nld hl,(INPUT)\nld (temp),hl\nld hl,(INPUT+2)\nld de,4660\nadd hl,de\nld (OUTPUT),hl\nld hl,(temp)\ninc hl\nld (OUTPUT+2),hl\npush af\npop de\nld (OUTPUT+4),de\nret\n";
    let code = compare(
        &fixture,
        "full-word",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=65535u16).map(|v| vec![v as u8, (v >> 8) as u8, (!v) as u8, (!v >> 8) as u8]),
    );
    let hand = "entry:\nld bc,(INPUT)\nld hl,(INPUT+2)\nld de,4660\nadd hl,de\nld (OUTPUT),hl\ninc bc\nld (OUTPUT+2),bc\npush af\npop de\nld (OUTPUT+4),de\nret\n";
    let (mut hand, hand_size) = fixture.assemble("full-word-hand", hand, &slots);
    let (mut candidate, size) = fixture.assemble("full-word-final", &code, &slots);
    for v in 0..=65535u16 {
        let input = [v as u8, (v >> 8) as u8, (!v) as u8, (!v >> 8) as u8];
        run(&mut hand, &input);
        run(&mut candidate, &input);
        equal(&hand, &candidate);
    }
    eprintln!("word prototype handwritten {hand_size}, generated {size}");
}

#[test]
fn word_joins_and_backedges_preserve_new_definitions_on_every_iteration() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 2)]);
    let source="entry:\nld hl,(INPUT)\nld (temp),hl\nld a,(INPUT+2)\nloop:\nld hl,(INPUT+3)\nld de,53\nadd hl,de\nld (OUTPUT),hl\nld hl,(temp)\ninc hl\nld (temp),hl\ndec a\njr nz,loop\nld hl,(temp)\nld (OUTPUT+2),hl\nret\n";
    compare(
        &fixture,
        "loop",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=255u8).flat_map(|v| {
            [0, 1, 2, 17]
                .into_iter()
                .map(move |count| vec![v, !v, count, v.wrapping_add(17), !v])
        }),
    );
}

#[test]
fn partial_and_shifted_aliases_calls_and_uninitialized_paths_remain_memory() {
    let fixture = Fixture::new();
    let cases=[
        ("partial","ld a,(INPUT+2)\nld (temp+1),a\n"),
        ("shifted","ld de,(INPUT+2)\nld (alias),de\n"),
        ("call","call clobber\n"),
        ("pair-pressure","ld bc,(INPUT+2)\nld de,(INPUT+4)\nld hl,(INPUT+6)\nld (OUTPUT+8),bc\nld (OUTPUT+10),de\nld (OUTPUT+12),hl\n"),
    ];
    let slots = slots(&[("temp", 0x1000, 2), ("alias", 0x1001, 2)]);
    for (name, middle) in cases {
        let source=format!("entry:\nld hl,(INPUT)\nld (temp),hl\n{middle}ld hl,(temp)\nld (OUTPUT),hl\nret\nclobber:\nld bc,4660\nld de,22136\nld hl,39612\nret\n");
        compare(
            &fixture,
            name,
            &source,
            &slots,
            &BTreeSet::new(),
            false,
            (0..=255u8).map(|v| {
                vec![
                    v,
                    !v,
                    v.wrapping_mul(3),
                    v.wrapping_add(7),
                    v ^ 91,
                    !v,
                    v,
                    91,
                ]
            }),
        );
    }
    let source="entry:\nld a,(INPUT)\nor a\njr z,read\nld hl,(INPUT+1)\nld (temp),hl\nread:\nld hl,(temp)\nld (OUTPUT),hl\nret\n";
    let code = compare(
        &fixture,
        "unknown-entry",
        source,
        &slots,
        &BTreeSet::new(),
        false,
        (0..=255u8).flat_map(|v| {
            [0, 1]
                .into_iter()
                .map(move |condition| vec![condition, v, !v])
        }),
    );
    assert!(code.contains("(temp)"), "{code}");
}

#[test]
fn ix_word_alias_and_pinned_pointer_keep_complete_memory_representation() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 2)]);
    let source="entry:\nld hl,(INPUT)\nld (temp),hl\nld ix,(temp)\nld hl,(INPUT+2)\nld de,7\nadd hl,de\nld (OUTPUT),hl\nld hl,(temp)\nld (OUTPUT+2),hl\nld a,(ix+0)\nld (OUTPUT+4),a\nret\n";
    compare(
        &fixture,
        "ix-word",
        source,
        &slots,
        &BTreeSet::new(),
        false,
        (0..=255u8).map(|v| vec![0x30 + (v & 15), 0x90, v, !v]),
    );
    compare(
        &fixture,
        "pinned",
        source,
        &slots,
        &BTreeSet::from(["temp".into()]),
        false,
        (0..=255u8).map(|v| vec![0x30 + (v & 15), 0x90, v, !v]),
    );
}

#[test]
fn pair_return_and_external_tail_arguments_remain_live() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 2)]);
    for (name, output, tail) in [
        ("return-word", "hl", "ret\n"),
        ("return-dword", "de:hl", "ret\n"),
        ("tail-dword", "de:hl", "jp outside\n"),
    ] {
        let source = format!("entry:\nld bc,(INPUT)\nld de,(INPUT+2)\nld hl,(INPUT+4)\nld (temp),hl\nld hl,(INPUT+6)\ninc hl\nld (OUTPUT),hl\nld hl,(temp)\nld (OUTPUT+2),bc\n{tail}");
        let mut options = options(true);
        options.return_registers.insert(output.into());
        options.calls.insert(
            "outside".into(),
            machine::CallAbi {
                argument_registers: BTreeSet::from([output.into()]),
            },
        );
        let candidate = machine::clean_with_options(&source, &slots, &BTreeSet::new(), &options);
        let suffix = if name.starts_with("tail") {
            "outside:\nret\n"
        } else {
            ""
        };
        let (mut raw, _) = fixture.assemble(name, &format!("{source}{suffix}"), &slots);
        let (mut optimized, _) = fixture.assemble(
            &format!("{name}-candidate"),
            &format!("{candidate}{suffix}"),
            &slots,
        );
        for value in 0..=65535u16 {
            let input = [
                value as u8,
                (value >> 8) as u8,
                (!value) as u8,
                (!value >> 8) as u8,
                value.wrapping_add(37) as u8,
                (value.wrapping_add(37) >> 8) as u8,
                91,
                0x28,
            ];
            run(&mut raw, &input);
            run(&mut optimized, &input);
            equal(&raw, &optimized);
            assert_eq!(raw.hl(), optimized.hl(), "{name} {value}");
            if output == "de:hl" {
                assert_eq!(raw.de(), optimized.de(), "{name} {value}");
            }
        }
    }
}

#[test]
fn word_web_after_call_does_not_inherit_earlier_lifetime_interference() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 2)]);
    let source="entry:\nld hl,(INPUT)\nld (temp),hl\ncall clobber\nld hl,(temp)\nld (OUTPUT),hl\nld hl,(INPUT+2)\nld (temp),hl\nld hl,(INPUT+4)\nld de,4660\nadd hl,de\nld (OUTPUT+2),hl\nld hl,(temp)\nld (OUTPUT+4),hl\nret\nclobber:\nld bc,4660\nld de,22136\nld hl,39612\nret\n";
    let code = compare(
        &fixture,
        "word-web-after-call",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=65535u16).map(|value| {
            vec![
                value as u8,
                (value >> 8) as u8,
                (!value) as u8,
                (!value >> 8) as u8,
                value.wrapping_add(19) as u8,
                (value.wrapping_add(19) >> 8) as u8,
            ]
        }),
    );
    assert_eq!(code.matches("(temp)").count(), 2, "{code}");
}

#[test]
fn exhaustive_word_results_match_fixed_width_gcc_and_clang_programs() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 2)]);
    let c = fixture.0.join("words.c");
    fs::write(&c,"#include <cc8b.h>\n#include <stdio.h>\nint main(void) { uint16_t v=0; do { uint16_t other=(uint16_t)~v; uint16_t sum=(uint16_t)(other+4660u); uint16_t next=(uint16_t)(v+1u); putchar((uint8_t)sum);putchar((uint8_t)(sum>>8));putchar((uint8_t)next);putchar((uint8_t)(next>>8));v=(uint16_t)(v+1u); } while(v!=0u); return 0; }\n").unwrap();
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|cc| {
            Command::new(cc).arg("--version").output().is_ok_and(|r| {
                r.status.success() && !String::from_utf8_lossy(&r.stdout).contains("clang")
            })
        })
        .expect("GCC required for independent host comparison");
    let source="entry:\nld hl,(INPUT)\nld (temp),hl\nld hl,(INPUT+2)\nld de,4660\nadd hl,de\nld (OUTPUT),hl\nld hl,(temp)\ninc hl\nld (OUTPUT+2),hl\nret\n";
    let optimized = machine::clean_with_options(source, &slots, &BTreeSet::new(), &options(true));
    let (mut cpu, _) = fixture.assemble("host-word-native", &optimized, &slots);
    for (i, cc) in ["clang", gcc].into_iter().enumerate() {
        let exe = fixture.0.join(format!("host-{i}"));
        let compile = Command::new(cc)
            .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror", "-I"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
            .arg(&c)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "{cc}: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let host = Command::new(exe).output().unwrap();
        assert!(host.status.success());
        assert_eq!(host.stdout.len(), 65536 * 4);
        for v in 0..=65535u16 {
            run(
                &mut cpu,
                &[v as u8, (v >> 8) as u8, (!v) as u8, (!v >> 8) as u8],
            );
            assert_eq!(
                &cpu.memory[0x9010..0x9014],
                &host.stdout[usize::from(v) * 4..usize::from(v) * 4 + 4],
                "{cc} input {v}"
            );
        }
    }
}

#[test]
fn alternative_word_definitions_at_a_diamond_share_one_pair() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 2)]);
    let source="entry:\nld a,(INPUT+4)\nor a\njr z,left\nld hl,(INPUT)\nld (temp),hl\njr join\nleft:\nld hl,(INPUT+2)\nld (temp),hl\njoin:\nld hl,(INPUT+5)\nld de,4660\nadd hl,de\nld (OUTPUT),hl\nld hl,(temp)\nld (OUTPUT+2),hl\nret\n";
    compare(
        &fixture,
        "word-diamond",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=65535u16).flat_map(|v| {
            [0, 1].into_iter().map(move |condition| {
                vec![
                    v as u8,
                    (v >> 8) as u8,
                    (!v) as u8,
                    (!v >> 8) as u8,
                    condition,
                    91,
                    0x28,
                ]
            })
        }),
    );
}

#[test]
fn independent_byte_adds_in_packed_words_match_handwritten_z80() {
    let fixture = Fixture::new();
    // A private word store is consumed as two bytes, then a pair of byte
    // stores become one word load. "tmp" overlays the first spent snapshot.
    let slots = slots(&[
        ("first", 0x1000, 2),
        ("second", 0x1002, 2),
        ("tmp", 0x1000, 1),
        ("left", 0x1004, 2),
        ("result", 0x1006, 2),
    ]);
    let source = "entry:
    ld hl,(INPUT)
    ld (first),hl
    ld hl,(INPUT+2)
    ld (second),hl
    ld hl,(first)
    ld (left),hl
    ld hl,(second)
    ld a,(left)
    ld (tmp),a
    ld a,l
    ld c,a
    ld a,(tmp)
    add a,c
    ld (result),a
    ld a,(left+1)
    ld (tmp),a
    ld a,h
    ld c,a
    ld a,(tmp)
    add a,c
    ld (result+1),a
    ld hl,(result)
    ld (OUTPUT),hl
    ret
";
    let hand = "entry:
    ld bc,(INPUT)
    ld hl,(INPUT+2)
    ld a,c
    add a,l
    ld l,a
    ld a,b
    add a,h
    ld h,a
    ld (OUTPUT),hl
    ret
";
    let mut settings = options(true);
    settings.isolated_frame = false;
    let code = machine::clean_with_options(source, &slots, &BTreeSet::new(), &settings);
    let (mut original, original_size) = fixture.assemble("pair-add-raw", source, &slots);
    let (mut reference, hand_size) = fixture.assemble("pair-add-hand", hand, &slots);
    let (mut native, size) = fixture.assemble("pair-add", &code, &slots);
    assert_eq!((original_size, hand_size), (58, 17));
    assert!(size <= hand_size, "{size}: {code}");
    for a in 0..=255u8 {
        for b in 0..=255u8 {
            let input = [a, b, b, !a];
            for cpu in [&mut original, &mut reference, &mut native] {
                run(cpu, &input);
            }
            equal(&original, &native);
            equal(&reference, &native);
            assert_eq!(reference.f, native.f);
            assert_eq!((reference.cycles, reference.steps), (86, 10));
            assert!(native.cycles <= reference.cycles, "{code}");
        }
    }
}

#[test]
fn short_lived_snapshots_respect_aliases_and_intervening_writes() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 2), ("upper_byte", 0x1001, 1)]);
    let mut settings = options(true);
    settings.isolated_frame = false;
    for (name, middle, pinned) in [
        ("overlap", "ld a,(INPUT+2)\nld (upper_byte),a\n", false),
        ("pinned", "ld a,(INPUT+2)\nld (upper_byte),a\n", true),
        ("indirect", "ld hl,4097\nld (hl),42\n", false),
        ("absolute", "ld a,42\nld (4097),a\n", false),
        ("registers", "ld bc,(INPUT+2)\nld de,(INPUT+4)\n", false),
    ] {
        let source = format!(
            "entry:
    ld hl,(INPUT)
    ld (temp),hl
    {middle}
    ld hl,(INPUT+6)
    inc hl
    ld a,l
    ld hl,(temp)
    ld (OUTPUT),hl
    ld (OUTPUT+2),a
    ld (OUTPUT+3),bc
    ld (OUTPUT+5),de
    ret
"
        );
        let pinned = if pinned {
            BTreeSet::from(["temp".into()])
        } else {
            BTreeSet::new()
        };
        let code = machine::clean_with_options(&source, &slots, &pinned, &settings);
        let (mut raw, old) = fixture.assemble(&format!("local-{name}-raw"), &source, &slots);
        let (mut optimized, new) = fixture.assemble(&format!("local-{name}"), &code, &slots);
        assert!(new <= old, "{name}: {code}");
        for i in 0..=255u8 {
            let input = [i, !i, i ^ 0x55, i ^ 0xaa, 1, 2, 3, 4];
            run(&mut raw, &input);
            run(&mut optimized, &input);
            equal(&raw, &optimized);
        }
    }
}
