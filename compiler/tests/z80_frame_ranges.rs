//! Private spills can survive a disjoint object access without assuming that
//! every pointer in the function is bounded. The last byte of user memory
//! borders the first byte of the spill area, making width mistakes observable.
#[allow(dead_code)]
#[path = "../src/targets/z80/backend/machine.rs"]
mod machine;
mod z80_support;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use z80_support::Cpu;

fn optimize(code: &str, width: usize, enhanced: bool) -> String {
    let mut options = machine::MachineOptions {
        cfg_registers: true,
        instruction_combine: true,
        address_retention: true,
        spill_promotion: true,
        spill_webs: true,
        word_promotion: true,
        private_frame: enhanced,
        ..Default::default()
    };
    if enhanced {
        options.global_sizes = BTreeMap::from([("__eb_obj_io".into(), 8)]).into();
    }
    let cells = BTreeMap::from([("saved".into(), (0x1000, width))]);
    machine::clean_with_options(code, &cells, &BTreeSet::new(), &options)
}

fn cpu(body: &str) -> (Cpu, usize) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("cc8b-region-{}-{id}.asm", std::process::id()));
    let bin = path.with_extension("bin");
    let code = format!("__eb_obj_io EQU 4088\nsaved EQU 4096\nORG 16384\n{body}\n");
    fs::write(&path, &code).unwrap();
    let run = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
        .arg("--bin")
        .arg(&path)
        .arg(&bin)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}\n{code}",
        String::from_utf8_lossy(&run.stderr)
    );
    let image = fs::read(&bin).unwrap();
    fs::remove_file(path).unwrap();
    fs::remove_file(bin).unwrap();
    let mut cpu = Cpu::new(&image, 0x4000);
    cpu.allow_memory(0xff8, 10);
    cpu.trace(0xff8, 8);
    (cpu, image.len())
}

fn differential(source: &str, width: usize, expect_gain: bool) {
    let candidate = optimize(source, width, true);
    let control = optimize(source, width, false);
    let (mut raw, _) = cpu(source);
    let (mut old, old_bytes) = cpu(&control);
    let (mut new, new_bytes) = cpu(&candidate);
    if expect_gain {
        assert!(new_bytes < old_bytes, "{control}\n=>\n{candidate}");
    }
    let mut cycles = [0u64; 2];
    for value in 0..=u16::MAX {
        let [lo, hi] = value.to_le_bytes();
        for machine in [&mut raw, &mut old, &mut new] {
            machine.memory[0xff8..0x1002].copy_from_slice(&[
                lo,
                hi,
                lo ^ hi,
                !lo,
                0,
                0,
                0,
                0,
                0x55,
                0xaa,
            ]);
            machine.call(0x4000).unwrap();
        }
        assert_eq!(raw.accesses, new.accesses, "{value} {candidate}");
        assert_eq!(&raw.memory[0xff8..0x1000], &new.memory[0xff8..0x1000]);
        cycles[0] += old.cycles;
        cycles[1] += new.cycles;
    }
    if expect_gain {
        assert!(cycles[1] < cycles[0]);
        eprintln!("width {width} {old_bytes} -> {new_bytes} bytes, {cycles:?} T-states");
    }
}

#[test]
fn scoped_byte_and_word_spills_across_both_conditional_paths() {
    for (reg, width) in [("a", 1), ("hl", 2)] {
        let body = format!(
            "ld {reg},(__eb_obj_io)
ld (saved),{reg}
ld {reg},(__eb_obj_io+2)
ld (__eb_obj_io+4),{reg}
ld a,(__eb_obj_io+1)
or a
jr z,done
ld (__eb_obj_io+3),a
done:
ld {reg},(saved)
ld (__eb_obj_io+6),{reg}
ret"
        );
        differential(&body, width, true);
    }
}

#[test]
fn a_word_crossing_the_end_of_the_object_may_alias_the_frame() {
    let body = "ld a,(__eb_obj_io)
ld (saved),a
ld hl,(__eb_obj_io+1)
ld (__eb_obj_io+7),hl
ld a,(saved)
ld (__eb_obj_io+6),a
ret";
    differential(body, 1, false);
}

#[test]
fn indirect_writes_on_a_single_path_invalidate_the_allocation() {
    let body = "ld hl,(__eb_obj_io)
ld (saved),hl
ld a,(__eb_obj_io+1)
or a
jr z,done
ld hl,4097
ld (hl),17
done:
ld hl,(saved)
ld (__eb_obj_io+6),hl
ret";
    differential(body, 2, false);
}

#[test]
fn stack_spills_require_the_entire_access_to_be_disjoint() {
    let options = machine::MachineOptions {
        address_retention: true,
        global_sizes: BTreeMap::from([("__eb_obj_io".into(), 8)]).into(),
        ..Default::default()
    };
    let cells = BTreeMap::from([("saved".into(), (0x1000, 2))]);
    let trial = |effect| {
        let code = format!("ld (saved),hl\n{effect}\nld hl,(saved)\nret");
        machine::stack_spills::apply(&code, &cells, &BTreeSet::new(), 2, &options)
    };
    let (body, depth) = trial("ld (__eb_obj_io+6),de").unwrap();
    assert_eq!(depth, 2);
    assert!(
        body.contains("push hl") && body.contains("pop hl"),
        "{body}"
    );
    for effect in [
        "ld (__eb_obj_io+7),de",
        "ld de,(__eb_obj_io+7)",
        "ld (__eb_obj_unknown),de",
        "ld (hl),a",
        "call child",
    ] {
        assert!(trial(effect).is_none(), "{effect}");
    }
}

#[path = "z80_ir_support/mod.rs"]
mod support;

#[test]
fn volatile_stores_survive_a_later_unbounded_pointer_write() {
    let source = r#"
#include <stdint.h>
volatile uint8_t device[16];
volatile uint8_t *cursor;

static uint8_t update(void) {
    uint8_t x = device[0];
    uint8_t y = device[1];
    device[2] = (uint8_t)(x + y);
    if (y != 0u) device[3] = y;
    device[4] = x;
    *cursor = y;
    return x;
}
void run(void) { device[5] = update(); }
"#;
    let program = eightbit_c::c99::compile(source, &[], &["run".into()], true).unwrap();
    let mut n = support::Native::program(&program, Default::default());
    let base = n.labels["device"];
    n.cpu.trace(base, 16);
    // Keep the same public entry, one private call and all visible bus
    // accesses. The hand version keeps x and y in B and C, respectively.
    let assembly = format!(
        "device EQU {base}
cursor EQU {}
ORG 0x4000
    call update
    ld (device+5),a
    ret
update:
    ld a,(device)
    ld b,a
    ld a,(device+1)
    ld c,a
    add a,b
    ld (device+2),a
    ld a,c
    or a
    jr z,skip
    ld (device+3),a
skip:
    ld a,b
    ld (device+4),a
    ld hl,(cursor)
    ld (hl),c
    ld a,b
    ret
",
        n.labels["cursor"]
    );
    let hand_size = n.hand(&assembly, 0x4000);
    let mut cycles = [0u64; 2];
    let mut steps = [0usize; 2];
    // The previous absolute reloads cost 55 code bytes.
    assert!(n.code < 55, "{}", n.code);
    for pair in 0..=u16::MAX {
        let [x, y] = pair.to_le_bytes();
        let target = u16::from((x ^ y) & 15);
        use z80_support::Access::{Read, Write};
        let store = |offset: u16, value| Write {
            address: base + offset,
            value,
        };
        let mut expected = vec![
            Read {
                address: base,
                value: x,
            },
            Read {
                address: base + 1,
                value: y,
            },
            store(2, x.wrapping_add(y)),
        ];
        if y != 0 {
            expected.push(store(3, y));
        }
        expected.extend([store(4, x), store(target, y), store(5, x)]);
        for (i, pc) in [n.labels["run"], 0x4000].into_iter().enumerate() {
            n.region("device", 2).copy_from_slice(&[x, y]);
            n.region("cursor", 2)
                .copy_from_slice(&(base + target).to_le_bytes());
            n.cpu.call(pc).unwrap();
            assert_eq!(n.cpu.accesses, expected);
            cycles[i] += n.cpu.cycles;
            steps[i] += n.cpu.steps;
        }
    }
    assert_eq!(hand_size, 36);
    // 256 input pairs take JR Z, all others perform the conditional write.
    assert_eq!(cycles[1], 173 * 65536 - 8 * 256);
    assert!(cycles[0] < 255 * 65536);
    eprintln!(
        "cc8b vs hand ({} vs {hand_size} bytes), {cycles:?} T-states, {steps:?} instructions",
        n.code
    );
}
