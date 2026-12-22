//! Native flag reuse against unchanged code and same-ABI handwritten kernels.
//! Observe every flag bit when promised, and ordered public memory accesses.
#[path = "../src/targets/z80/backend/machine.rs"]
mod machine;
#[path = "z80_support/mod.rs"]
mod support;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
use support::Cpu;

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/z80-flags-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn assemble(&self, name: &str, source: &str) -> (Cpu, usize) {
        let path = self.0.join(format!("{name}.asm"));
        let binary = path.with_extension("bin");
        fs::write(
            &path,
            format!("INPUT EQU 0x9000\nOUTPUT EQU 0x9010\nORG 0x4000\n{source}"),
        )
        .unwrap();
        let result = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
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
        let mut cpu = Cpu::new(&image, 0x4000);
        cpu.allow_memory(0x9000, 64);
        cpu.trace(0x9000, 64);
        (cpu, image.len())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
fn clean(source: &str, enabled: bool) -> String {
    machine::clean_with_options(
        source,
        &BTreeMap::new(),
        &BTreeSet::new(),
        &machine::MachineOptions {
            cfg_registers: true,
            flag_reuse: enabled,
            return_registers: BTreeSet::from(["a".into()]),
            ..Default::default()
        },
    )
}
// Load arbitrary AF without changing it, and an independent second operand.
const PREFIX: &str = "ld a,(INPUT+2)\nld b,a\nld hl,(INPUT)\npush hl\npop af\n";
const CAPTURE: &str = "ld (OUTPUT),a\npush af\npop hl\nld (OUTPUT+1),hl\nret\n";
fn run(cpu: &mut Cpu, a: u8, b: u8, flags: u8) {
    cpu.memory[0x9000..0x9040].fill(0xa5);
    cpu.memory[0x9000] = flags;
    cpu.memory[0x9001] = a;
    cpu.memory[0x9002] = b;
    cpu.call(0x4000).unwrap();
}
fn equal(left: &Cpu, right: &Cpu, context: &str) {
    assert_eq!(
        &left.memory[0x9010..0x9020],
        &right.memory[0x9010..0x9020],
        "{context}"
    );
    assert_eq!(left.accesses, right.accesses, "public bus order: {context}");
}
fn branch(condition: &str) -> String {
    // The branch observes exactly one flag; XOR retires the others before RET.
    format!("jp {condition},yes\nld a,0\njp done\nyes:\nld a,1\ndone:\nld (OUTPUT),a\nxor a\nret\n")
}

#[test]
fn consecutive_equality_tests_shrink_and_run_faster_for_every_af() {
    let fixture = Fixture::new();
    let source = format!(
        "entry:\n{PREFIX}cp 1\njr z,one\ncp 2\njr z,two\ncp 3\njr z,three\n\
         ld a,19\njp done\none:\nld a,43\njp done\ntwo:\nld a,57\njp done\n\
         three:\nld a,71\ndone:\nxor b\n{CAPTURE}"
    );
    let (mut old, old_size) = fixture.assemble("old", &clean(&source, false));
    let (mut new, new_size) = fixture.assemble("new", &clean(&source, true));
    assert_eq!(old_size - new_size, 3);
    for a in 0..=255u8 {
        for flags in 0..=255u8 {
            run(&mut old, a, flags ^ a, flags);
            run(&mut new, a, flags ^ a, flags);
            equal(&old, &new, "countdown");
            assert!(new.cycles < old.cycles);
        }
    }
}

#[test]
fn logical_flags_match_hand_code_for_every_pair_and_all_af_bits() {
    let fixture = Fixture::new();
    for op in ["or b", "xor b"] {
        let source = format!("entry:\n{PREFIX}{op}\nor a\n{CAPTURE}");
        let hand = format!("entry:\n{PREFIX}{op}\n{CAPTURE}");
        let before = clean(&source, false);
        let after = clean(&source, true);
        let (mut raw, _) = fixture.assemble("raw", &source);
        let (mut old, old_size) = fixture.assemble("old", &before);
        let (mut new, new_size) = fixture.assemble("new", &after);
        let (mut hand, hand_size) = fixture.assemble("hand", &hand);
        assert_eq!(old_size - new_size, 1, "{after}");
        assert_eq!(new_size, hand_size);
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                for cpu in [&mut raw, &mut old, &mut new, &mut hand] {
                    run(cpu, a, b, a ^ b);
                }
                equal(&raw, &old, op);
                equal(&raw, &new, op);
                equal(&raw, &hand, op);
                assert_eq!(old.cycles - new.cycles, 4);
            }
        }
    }
}

#[test]
fn arithmetic_result_flags_remove_only_the_redundant_test() {
    let fixture = Fixture::new();
    for op in [
        "and b", "add a,b", "adc a,b", "sub b", "sbc a,b", "inc a", "dec a", "rl a", "rr a",
        "rlc a", "rrc a", "sla a", "sra a", "srl a",
    ] {
        for condition in ["z", "m"] {
            let tail = branch(condition);
            let source = format!("entry:\n{PREFIX}{op}\nor a\n{tail}");
            let hand = format!("entry:\n{PREFIX}{op}\n{tail}");
            let before = clean(&source, false);
            let after = clean(&source, true);
            let (mut old, old_size) = fixture.assemble("old", &before);
            let (mut new, new_size) = fixture.assemble("new", &after);
            let (mut hand, _) = fixture.assemble("hand", &hand);
            assert_eq!(old_size - new_size, 1, "{op}: {after}");
            for a in 0..=255u8 {
                for b in [0, 1, 15, 127, 128, 255] {
                    for flags in [0, 1, 0xfe, 0xff] {
                        for cpu in [&mut old, &mut new, &mut hand] {
                            run(cpu, a, b, flags);
                        }
                        equal(&old, &new, op);
                        equal(&old, &hand, op);
                    }
                }
            }
        }
    }
}

#[test]
fn carry_overflow_and_decimal_adjust_observers_keep_required_tests() {
    let fixture = Fixture::new();
    for (op, consumer) in [
        ("add a,b", format!("adc a,0\n{CAPTURE}")),
        ("sub b", format!("sbc a,0\n{CAPTURE}")),
        ("add a,b", branch("pe")),
        ("inc a", branch("po")),
        ("and b", format!("daa\n{CAPTURE}")),
        ("dec a", format!("daa\n{CAPTURE}")),
        ("rl a", format!("adc a,0\n{CAPTURE}")),
        ("and b", CAPTURE.into()),
        ("sub b", CAPTURE.into()),
    ] {
        let source = format!("entry:\n{PREFIX}{op}\nor a\n{consumer}");
        let before = clean(&source, false);
        let after = clean(&source, true);
        assert_eq!(before, after, "required flag normalization after {op}");
        let (mut raw, _) = fixture.assemble("raw", &source);
        let (mut new, _) = fixture.assemble("new", &after);
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                for cpu in [&mut raw, &mut new] {
                    run(cpu, a, b, b);
                }
                equal(&raw, &new, op);
            }
        }
    }
}

#[test]
fn deleting_an_or_does_not_invent_cleared_carry_for_the_next_or() {
    let fixture = Fixture::new();
    let source =
        format!("entry:\n{PREFIX}add a,b\nor a\nld (OUTPUT+4),a\nor a\nadc a,0\n{CAPTURE}");
    let after = clean(&source, true);
    assert_eq!(
        after.lines().filter(|line| line.trim() == "or a").count(),
        1,
        "{after}"
    );
    let (mut raw, _) = fixture.assemble("raw", &source);
    let (mut new, _) = fixture.assemble("new", &after);
    for a in 0..=255u8 {
        for b in 0..=255u8 {
            run(&mut raw, a, b, b);
            run(&mut new, a, b, b);
            equal(&raw, &new, "partial facts after a removed OR");
        }
    }
}

#[test]
fn neutral_memory_operations_preserve_flags_but_accumulator_loads_do_not() {
    let fixture = Fixture::new();
    for middle in ["ld (OUTPUT+4),a\nld c,b\ninc hl\n", "ld a,(INPUT+2)\n"] {
        let source = format!("entry:\n{PREFIX}xor b\n{middle}or a\n{CAPTURE}");
        let before = clean(&source, false);
        let after = clean(&source, true);
        assert_eq!(before == after, middle.starts_with("ld a,"), "{after}");
        let (mut raw, _) = fixture.assemble("raw", &source);
        let (mut new, _) = fixture.assemble("new", &after);
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                run(&mut raw, a, b, b);
                run(&mut new, a, b, b);
                equal(&raw, &new, middle);
            }
        }
    }
}

#[test]
fn joins_loops_and_calls_do_not_inherit_flags_from_the_textual_predecessor() {
    let fixture = Fixture::new();
    for middle in [
        "ld c,3\nloop:\nor a\nld (OUTPUT+4),a\ninc a\ndec c\njr nz,loop\n",
        "jp z,joined\ninc a\njoined:\nor a\n",
        "call change\nor a\n",
    ] {
        let source = format!("entry:\n{PREFIX}xor b\n{middle}{CAPTURE}change:\ninc a\nret\n");
        let after = clean(&source, true);
        let (mut raw, _) = fixture.assemble("raw", &source);
        let (mut new, _) = fixture.assemble("new", &after);
        for a in 0..=255u8 {
            for b in [0, 1, 127, 128, 255] {
                run(&mut raw, a, b, b);
                run(&mut new, a, b, b);
                equal(&raw, &new, middle);
            }
        }
    }
}

#[test]
fn partial_flag_writes_and_full_af_reads_do_not_hide_xy_or_half_carry() {
    let fixture = Fixture::new();
    for middle in [
        "scf",
        "ccf",
        "inc b",
        "dec b",
        "bit 7,b",
        "cp b",
        "add hl,de",
        "pop af\npush af",
    ] {
        let source = format!("entry:\n{PREFIX}xor b\npush af\n{middle}\npush af\npop hl\nld (OUTPUT+4),hl\npop bc\nor a\n{CAPTURE}");
        let before = clean(&source, false);
        let after = clean(&source, true);
        assert_eq!(before, after, "partial flag mutation {middle}");
        let (mut raw, _) = fixture.assemble("raw", &source);
        let (mut new, _) = fixture.assemble("new", &after);
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                run(&mut raw, a, b, b);
                run(&mut new, a, b, b);
                equal(&raw, &new, middle);
            }
        }
    }
}

#[test]
fn every_annotated_indirect_successor_contributes_flag_liveness() {
    let fixture = Fixture::new();
    for operation in ["and b", "xor b"] {
        for target in ["full_flags", "carry"] {
            let source = format!("entry:\n{PREFIX}{operation}\nor a\nld hl,{target}\njp (hl) ; cc8b targets: full_flags,carry\nunreachable:\nxor a\nret\nfull_flags:\n{CAPTURE}carry:\nadc a,0\n{CAPTURE}");
            let before = clean(&source, false);
            let after = clean(&source, true);
            assert_eq!(before == after, operation == "and b", "{after}");
            let (mut raw, _) = fixture.assemble("raw", &source);
            let (mut new, _) = fixture.assemble("new", &after);
            for a in 0..=255u8 {
                for b in 0..=255u8 {
                    run(&mut raw, a, b, b);
                    run(&mut new, a, b, b);
                    equal(&raw, &new, target);
                }
            }
        }
    }
}

#[test]
fn carry_known_clear_survives_inc_and_dec_but_not_scf() {
    let fixture = Fixture::new();
    for operation in ["inc a", "dec a", "scf"] {
        let source = format!("entry:\n{PREFIX}xor b\n{operation}\npush af\npop hl\nld (OUTPUT+4),hl\nor a\nadc a,0\n{CAPTURE}");
        let before = clean(&source, false);
        let after = clean(&source, true);
        assert_eq!(before == after, operation == "scf", "{after}");
        let (mut raw, _) = fixture.assemble("raw", &source);
        let (mut new, _) = fixture.assemble("new", &after);
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                run(&mut raw, a, b, b);
                run(&mut new, a, b, b);
                equal(&raw, &new, operation);
            }
        }
    }
}
