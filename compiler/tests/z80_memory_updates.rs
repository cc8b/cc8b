//! Byte update selection against raw Z80, independent handwritten routines,
//! complete flag-byte observations, and ordinary host C compilers.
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
                "z80-memory-updates-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn assemble(&self, name: &str, body: &str, slots: &Slots) -> (Cpu, usize) {
        let mut source = String::from("INPUT EQU 0x9000\nOUTPUT EQU 0x9010\n");
        for (name, (address, _)) in slots {
            source.push_str(&format!("{name} EQU {address}\n"));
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
        let bytes = fs::read(binary).unwrap();
        let mut cpu = Cpu::new(&bytes, 0x4000);
        cpu.allow_memory(0x1000, 32);
        cpu.allow_memory(0x9000, 64);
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
fn options(enabled: bool) -> machine::MachineOptions {
    machine::MachineOptions {
        cfg_registers: true,
        memory_updates: enabled,
        ..Default::default()
    }
}
fn optimize(source: &str, slots: &Slots, pinned: &BTreeSet<String>, enabled: bool) -> String {
    machine::clean_with_options(source, slots, pinned, &options(enabled))
}
fn run(cpu: &mut Cpu, input: &[u8]) {
    cpu.memory[0x1000..0x1020].fill(input.first().copied().unwrap_or(0));
    cpu.memory[0x9000..0x9040].fill(0xcc);
    cpu.memory[0x9000..0x9000 + input.len()].copy_from_slice(input);
    cpu.call(0x4000).unwrap();
}
fn equal(left: &Cpu, right: &Cpu) {
    assert_eq!(&left.memory[0x9000..0x9040], &right.memory[0x9000..0x9040]);
    assert_eq!(
        left.accesses, right.accesses,
        "observable read/write order changed"
    );
}

#[test]
fn update_and_zero_test_match_handwritten_memory_opcode_and_host_c() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let mut stream = Vec::new();
    for (arithmetic, native) in [("add a,1", "inc"), ("sub 1", "dec")] {
        let source = format!("entry:\nld a,(INPUT)\n{arithmetic}\nld (INPUT),a\nor a\njr z,zero\nld a,1\njr done\nzero:\nld a,0\ndone:\nld (OUTPUT),a\nret\n");
        let hand = format!("entry:\nld hl,INPUT\n{native} (hl)\njr z,zero\nld a,1\njr done\nzero:\nld a,0\ndone:\nld (OUTPUT),a\nret\n");
        let previous = optimize(&source, &slots, &BTreeSet::new(), false);
        let code = optimize(&source, &slots, &BTreeSet::new(), true);
        assert!(code.contains(&format!("{native} (hl)")), "{code}");
        let (mut raw, _) = fixture.assemble("raw", &source, &slots);
        let (mut old, old_size) = fixture.assemble("previous", &previous, &slots);
        let (mut new, new_size) = fixture.assemble("new", &code, &slots);
        let (mut hand, hand_size) = fixture.assemble("hand", &hand, &slots);
        assert!(new_size < old_size);
        assert_eq!(new_size, hand_size);
        for input in 0..=255u8 {
            for cpu in [&mut raw, &mut old, &mut new, &mut hand] {
                run(cpu, &[input]);
            }
            equal(&raw, &old);
            equal(&raw, &new);
            equal(&raw, &hand);
            let updated = if native == "inc" {
                input.wrapping_add(1)
            } else {
                input.wrapping_sub(1)
            };
            assert_eq!(
                (new.memory[0x9000], new.memory[0x9010]),
                (updated, u8::from(updated != 0))
            );
            stream.extend([updated, new.memory[0x9010]]);
            assert!(new.cycles < old.cycles);
        }
        eprintln!("{native}/test: {old_size} -> {new_size} B; handwritten {hand_size} B");
    }
    let source = fixture.0.join("oracle.c");
    fs::write(&source, "#include <cc8b.h>\n#include <stdio.h>\nint main(void){for(uint8_t mode=0;mode<2;mode++)for(uint16_t n=0;n<256;n++){uint8_t value=(uint8_t)n;if(mode==0)++value;else --value;uint8_t out[2]={value,(uint8_t)(value!=0)};if(fwrite(out,1,2,stdout)!=2)return 1;}return 0;}\n").unwrap();
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|compiler| {
            Command::new(compiler)
                .arg("--version")
                .output()
                .is_ok_and(|output| {
                    output.status.success()
                        && !String::from_utf8_lossy(&output.stdout).contains("clang")
                })
        })
        .expect("GCC is required for the independent host oracle");
    for compiler in ["clang", gcc] {
        let binary = fixture.0.join(format!("oracle-{compiler}"));
        let output = Command::new(compiler)
            .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror", "-I"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = Command::new(binary).output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, stream);
    }
}

#[test]
fn direct_inc_dec_preserve_every_incoming_flag_and_captured_result_flag_byte() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for native in ["inc", "dec"] {
        let source = format!("entry:\nld hl,(INPUT+1)\npush hl\npop af\nld a,(INPUT)\n{native} a\nld (INPUT),a\nld a,77\npush af\npop bc\nld (OUTPUT),bc\nret\n");
        let code = optimize(&source, &slots, &BTreeSet::new(), true);
        assert!(code.contains(&format!("{native} (hl)")), "{code}");
        let (mut raw, _) = fixture.assemble("flags-raw", &source, &slots);
        let (mut new, _) = fixture.assemble("flags-new", &code, &slots);
        for input in 0..=255u8 {
            for flags in 0..=255u8 {
                run(&mut raw, &[input, flags, 0x35]);
                run(&mut new, &[input, flags, 0x35]);
                equal(&raw, &new);
                assert_eq!(new.memory[0x9010] & 1, flags & 1);
                assert_eq!(new.memory[0x9010] & 0x28, new.memory[0x9000] & 0x28);
            }
        }
    }
}

#[test]
fn live_carry_and_full_zero_test_flags_prevent_unsound_fusion() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for arithmetic in ["add a,1", "sub 1"] {
        for test in ["", "cp 0\n", "or a\n", "and a\n"] {
            let source = format!("entry:\nld hl,(INPUT+1)\npush hl\npop af\nld a,(INPUT)\n{arithmetic}\nld (INPUT),a\n{test}ld a,77\npush af\npop bc\nld (OUTPUT),bc\nret\n");
            let code = optimize(&source, &slots, &BTreeSet::new(), true);
            assert!(
                !code.contains("inc (hl)") && !code.contains("dec (hl)"),
                "{code}"
            );
            if test.is_empty() {
                assert!(code.contains(arithmetic), "live carry lost: {code}");
            }
            let (mut raw, _) = fixture.assemble("negative-flags-raw", &source, &slots);
            let (mut new, _) = fixture.assemble("negative-flags-new", &code, &slots);
            for input in 0..=255u8 {
                for flags in [0, 1, 0x28, 0xff] {
                    run(&mut raw, &[input, flags, 0x35]);
                    run(&mut new, &[input, flags, 0x35]);
                    equal(&raw, &new);
                }
            }
        }
    }
}

#[test]
fn live_old_and_new_values_aliases_and_control_barriers_keep_bus_order() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let cases = [
        "entry:\nld a,(INPUT)\nld b,a\nadd a,1\nld (INPUT),a\nld (OUTPUT),a\nld a,b\nld (OUTPUT+1),a\nret\n",
        "entry:\nld a,(INPUT)\nsub 1\nld (INPUT),a\nld (OUTPUT),a\nret\n",
        "entry:\nld a,(INPUT)\nsub 1\nld (INPUT+1),a\nld (OUTPUT),a\nret\n",
        "entry:\nld a,(INPUT)\nboundary:\nsub 1\nld (INPUT),a\nret\n",
        "entry:\nld a,(INPUT)\ncall change\nsub 1\nld (INPUT),a\nret\nchange:\nld hl,INPUT\ninc (hl)\nret\n",
    ];
    for (index, source) in cases.iter().enumerate() {
        let code = if let Some((entry, callee)) = source.split_once("change:\n") {
            optimize(entry, &slots, &BTreeSet::new(), true) + "change:\n" + callee
        } else {
            optimize(source, &slots, &BTreeSet::new(), true)
        };
        assert!(!code.contains("dec (hl)"), "case{index}: {code}");
        let (mut raw, _) = fixture.assemble("values-raw", source, &slots);
        let (mut new, _) = fixture.assemble("values-new", &code, &slots);
        for input in 0..=255u8 {
            run(&mut raw, &[input]);
            run(&mut new, &[input]);
            equal(&raw, &new);
        }
    }
}

#[test]
fn pointer_registers_and_physical_aliases_use_memory_updates_without_clobbering_live_pairs() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for pointer in ["hl", "bc", "de"] {
        let source = format!("entry:\nld {pointer},INPUT\nld a,({pointer})\nadd a,1\nld ({pointer}),a\nld (OUTPUT),{pointer}\nret\n");
        let code = optimize(&source, &slots, &BTreeSet::new(), true);
        assert!(code.contains("inc (hl)"), "{code}");
        let (mut raw, _) = fixture.assemble("pointer-raw", &source, &slots);
        let (mut new, _) = fixture.assemble("pointer-new", &code, &slots);
        for input in 0..=255u8 {
            run(&mut raw, &[input]);
            run(&mut new, &[input]);
            equal(&raw, &new);
        }
    }
    let live_hl = "entry:\nld hl,4660\nld a,(INPUT)\nsub 1\nld (INPUT),a\nld (OUTPUT),hl\nret\n";
    let code = optimize(live_hl, &slots, &BTreeSet::new(), true);
    assert!(!code.contains("dec (hl)"));
    let slots = BTreeMap::from([("first".into(), (0x1000, 1)), ("same".into(), (0x1000, 1))]);
    let pinned = BTreeSet::from(["first".into(), "same".into()]);
    let source = "entry:\nld a,(first)\ninc a\nld (same),a\nret\n";
    let code = optimize(source, &slots, &pinned, true);
    assert!(code.contains("inc (hl)"), "{code}");
    let (mut raw, _) = fixture.assemble("alias-raw", source, &slots);
    let (mut new, _) = fixture.assemble("alias-new", &code, &slots);
    raw.trace(0x1000, 1);
    new.trace(0x1000, 1);
    for input in 0..=255u8 {
        run(&mut raw, &[input]);
        run(&mut new, &[input]);
        equal(&raw, &new);
        assert_eq!(raw.memory[0x1000], new.memory[0x1000]);
    }
}

#[test]
fn post_store_rereads_are_preserved_even_when_update_itself_fuses() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let source = "entry:\nld a,(INPUT)\nsub 1\nld (INPUT),a\nld a,(INPUT)\nld (OUTPUT),a\nret\n";
    let code = optimize(source, &slots, &BTreeSet::new(), true);
    assert!(code.contains("dec (hl)"), "{code}");
    assert!(
        code.contains("ld a,(INPUT)"),
        "volatile reread removed: {code}"
    );
    let (mut raw, _) = fixture.assemble("reread-raw", source, &slots);
    let (mut new, _) = fixture.assemble("reread-new", &code, &slots);
    for input in 0..=255u8 {
        run(&mut raw, &[input]);
        run(&mut new, &[input]);
        equal(&raw, &new);
    }
}

#[test]
fn private_initialization_remains_live_after_named_access_becomes_indirect_rmw() {
    let fixture = Fixture::new();
    let slots = BTreeMap::from([("snapshot".into(), (0x1000, 1))]);
    let source = "entry:\nld a,(INPUT)\nld (snapshot),a\ncall opaque\nld a,(snapshot)\nsub 1\nld (snapshot),a\nor a\njr z,zero\nld a,1\njr done\nzero:\nld a,0\ndone:\nld (OUTPUT),a\nxor a\ncall opaque\nld a,(snapshot)\nld (OUTPUT+1),a\nret\n";
    let mut options = options(true);
    options
        .calls
        .insert("opaque".into(), machine::CallAbi::default());
    let code = machine::clean_with_options(source, &slots, &BTreeSet::new(), &options);
    assert!(code.contains("dec (hl)"), "{code}");
    assert!(
        code.contains("ld (snapshot),a"),
        "RMW lost its initializing private store: {code}"
    );
    let raw_source = source.to_owned() + "opaque:\nret\n";
    let optimized = code + "opaque:\nret\n";
    let (mut raw, _) = fixture.assemble("private-init-raw", &raw_source, &slots);
    let (mut new, _) = fixture.assemble("private-init-new", &optimized, &slots);
    for input in 0..=255u8 {
        for cpu in [&mut raw, &mut new] {
            cpu.memory[0x1000] = !input;
            cpu.memory[0x9000..0x9040].fill(0xcc);
            cpu.memory[0x9000] = input;
            cpu.call(0x4000).unwrap();
        }
        equal(&raw, &new);
        assert_eq!(new.memory[0x9010], u8::from(input != 1));
    }
}
