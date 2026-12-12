//! Native differential execution of instruction combining, independent of C
//! lowering. Raw, previous-pass, and combined code share the same bus contract.
#[path = "../src/z80/backend/machine.rs"]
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
                "z80-combine-{}-{}",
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
fn options(combine: bool) -> machine::MachineOptions {
    machine::MachineOptions {
        cfg_registers: true,
        instruction_combine: combine,
        ..Default::default()
    }
}
fn optimized(source: &str, slots: &Slots, combine: bool) -> String {
    machine::clean_with_options(source, slots, &BTreeSet::new(), &options(combine))
}
fn run(cpu: &mut Cpu, entry: u16, input: &[u8]) {
    cpu.memory[0x1000..0x2000].fill(0xa5);
    cpu.memory[0x8ff0..0x9040].fill(0xcc);
    cpu.memory[0x9000..0x9000 + input.len()].copy_from_slice(input);
    cpu.call(entry).unwrap();
}
fn equal(left: &Cpu, right: &Cpu) {
    assert_eq!(&left.memory[0x9010..0x9020], &right.memory[0x9010..0x9020]);
    assert_eq!(
        left.accesses, right.accesses,
        "observable memory-access sequence changed"
    );
}

#[test]
fn immediate_compare_matches_every_byte_pair_and_all_eight_flags() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let table: String = (0..256).map(|value| format!("jp case_{value}\n")).collect();
    let (mut raw, mut previous, mut combined, mut handwritten) =
        (table.clone(), table.clone(), table.clone(), table);
    for value in 0..256 {
        let body = format!("case_{value}:\nld a,{value}\nld c,a\nld a,(INPUT)\ncp c\npush af\npop hl\nld (OUTPUT),hl\nret\n");
        raw.push_str(&body);
        previous.push_str(&optimized(&body, &slots, false));
        let code = optimized(&body, &slots, true);
        assert!(code.contains(&format!("cp {value}\n")), "{code}");
        combined.push_str(&code);
        handwritten.push_str(&format!(
            "case_{value}:\nld a,(INPUT)\ncp {value}\npush af\npop hl\nld (OUTPUT),hl\nret\n"
        ));
    }
    let (mut raw, raw_size) = fixture.assemble("raw", &raw, &slots);
    let (mut previous, previous_size) = fixture.assemble("previous", &previous, &slots);
    let (mut combined, combined_size) = fixture.assemble("combined", &combined, &slots);
    let (mut handwritten, hand_size) = fixture.assemble("handwritten", &handwritten, &slots);
    assert_eq!(combined_size, hand_size);
    assert!(combined_size < previous_size && previous_size <= raw_size);
    for right in 0..=255u8 {
        for left in 0..=255u8 {
            let entry = 0x4000 + 3 * u16::from(right);
            for cpu in [&mut raw, &mut previous, &mut combined, &mut handwritten] {
                run(cpu, entry, &[left]);
            }
            equal(&raw, &previous);
            equal(&raw, &combined);
            equal(&raw, &handwritten);
            // CP's undocumented flag bits come from the operand, for both
            // register and immediate encodings, not the subtraction result.
            assert_eq!(combined.memory[0x9010] & 0x28, right & 0x28);
        }
    }
    eprintln!("256 CP kernels: previous {previous_size} B, combined {combined_size} B, handwritten {hand_size} B");
}

#[test]
fn immediate_alu_selection_preserves_carry_decimal_and_captured_flags() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for operation in [
        "add a,c", "adc a,c", "sbc a,c", "sub c", "and c", "or c", "xor c",
    ] {
        for constant in [0, 1, 0x28, 0x7f, 0x80, 0xff] {
            for carry in [false, true] {
                let prefix = if carry { "scf" } else { "xor a" };
                let source = format!("entry:\n{prefix}\nld a,{constant}\nld c,a\nld a,(INPUT)\n{operation}\npush af\npop hl\nld (OUTPUT),hl\ndaa\nld (OUTPUT+2),a\nret\n");
                let code = optimized(&source, &slots, true);
                let immediate = format!("{}{constant}", operation.strip_suffix('c').unwrap());
                let hand = source
                    .replace(&format!("ld a,{constant}\nld c,a\n"), "")
                    .replace(operation, &immediate);
                let (mut raw, _) = fixture.assemble("raw-alu", &source, &slots);
                let (mut combined, _) = fixture.assemble("combined-alu", &code, &slots);
                let (mut hand, _) = fixture.assemble("hand-alu", &hand, &slots);
                for value in 0..=255u8 {
                    for cpu in [&mut raw, &mut combined, &mut hand] {
                        run(cpu, 0x4000, &[value]);
                    }
                    equal(&raw, &combined);
                    equal(&raw, &hand);
                }
            }
        }
    }
}

#[test]
fn constant_address_construction_matches_direct_handwritten_accesses() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (base, offset, expected) in [
        ("INPUT", "1", "INPUT+1"),
        ("INPUT+3", "65535", "INPUT+2"),
        ("65535", "36865", "INPUT"),
    ] {
        let source = format!(
            "entry:\nld hl,{base}\nld de,{offset}\nadd hl,de\nld a,(hl)\nld (OUTPUT),a\nret\n"
        );
        let code = optimized(&source, &slots, true);
        let hand = format!("entry:\nld a,({expected})\nld (OUTPUT),a\nret\n");
        let (mut raw, raw_size) = fixture.assemble("raw-address", &source, &slots);
        let (mut combined, combined_size) = fixture.assemble("combined-address", &code, &slots);
        let (mut hand, hand_size) = fixture.assemble("hand-address", &hand, &slots);
        assert_eq!(combined_size, hand_size, "{code}");
        assert!(combined_size < raw_size);
        for value in 0..=255u8 {
            for cpu in [&mut raw, &mut combined, &mut hand] {
                run(cpu, 0x4000, &[value, value ^ 0x55, !value]);
            }
            equal(&raw, &combined);
            equal(&raw, &hand);
        }
    }
    let stores = "entry:\nld a,(INPUT)\nld hl,OUTPUT\nld de,2\nadd hl,de\nld (hl),a\nret\n";
    let code = optimized(stores, &slots, true);
    assert!(code.contains("ld (OUTPUT+2),a"), "{code}");
    let (mut raw, _) = fixture.assemble("raw-store", stores, &slots);
    let (mut combined, _) = fixture.assemble("combined-store", &code, &slots);
    for value in 0..=255u8 {
        run(&mut raw, 0x4000, &[value]);
        run(&mut combined, 0x4000, &[value]);
        equal(&raw, &combined);
    }
}

#[test]
fn address_arithmetic_keeps_live_flags_and_live_pointer_registers() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let source = "entry:\nld hl,INPUT\nld de,1\nadd hl,de\npush af\npop bc\nld (OUTPUT+2),bc\nld a,(hl)\nld (OUTPUT),a\ninc hl\nld a,(hl)\nld (OUTPUT+1),a\nret\n";
    let code = optimized(source, &slots, true);
    assert!(
        code.contains("add hl,de"),
        "captured flags were discarded: {code}"
    );
    let (mut raw, _) = fixture.assemble("raw-flags", source, &slots);
    let (mut combined, _) = fixture.assemble("combined-flags", &code, &slots);
    for value in 0..=255u8 {
        run(&mut raw, 0x4000, &[value, !value, value ^ 0x28]);
        run(&mut combined, 0x4000, &[value, !value, value ^ 0x28]);
        equal(&raw, &combined);
    }
}

#[test]
fn cfg_joins_backedges_calls_and_unknown_aliases_keep_addresses_honest() {
    let fixture = Fixture::new();
    let slots = BTreeMap::from([
        ("snapshot".into(), (0x1000, 2)),
        ("alias".into(), (0x1000, 2)),
    ]);
    let cases = [
        "entry:\nld a,(INPUT)\nand 1\njp z,left\nld hl,INPUT+1\njp join\nleft:\nld hl,INPUT\ninc hl\njoin:\nld de,1\nadd hl,de\nld a,(hl)\nld (OUTPUT),a\nret\n",
        "entry:\nld a,(INPUT)\nand 1\njp z,left\nld hl,INPUT+1\njp join\nleft:\nld hl,INPUT+2\njoin:\nld a,(hl)\nld (OUTPUT),a\nret\n",
        "entry:\nld hl,INPUT+1\nld b,2\nrepeat:\nld a,(hl)\nld (OUTPUT),a\ninc hl\ndjnz repeat\nret\n",
        "entry:\nld hl,INPUT\ncall change\nld a,(hl)\nld (OUTPUT),a\nret\nchange:\nld hl,INPUT+1\nret\n",
        "entry:\nld hl,INPUT\nld (snapshot),hl\nld hl,INPUT+1\nld (alias),hl\nld hl,(snapshot)\nld a,(hl)\nld (OUTPUT),a\nret\n",
        "entry:\nld hl,INPUT\nld (snapshot),hl\nld hl,snapshot\nld a,1\nld (hl),a\nld hl,(snapshot)\nld a,(hl)\nld (OUTPUT),a\nret\n",
    ];
    for (index, source) in cases.iter().enumerate() {
        // The optimizer's contract is one function, with its own return ABI.
        // Keep the separate deliberately opaque callee outside that region.
        let code = if let Some((entry, callee)) = source.split_once("change:\n") {
            optimized(entry, &slots, true) + "change:\n" + callee
        } else {
            optimized(source, &slots, true)
        };
        let (mut raw, _) = fixture.assemble(&format!("raw-cfg-{index}"), source, &slots);
        let (mut combined, _) = fixture.assemble(&format!("combined-cfg-{index}"), &code, &slots);
        for value in 0..=255u8 {
            run(&mut raw, 0x4000, &[value, !value, value ^ 0x28]);
            run(&mut combined, 0x4000, &[value, !value, value ^ 0x28]);
            equal(&raw, &combined);
        }
    }
}

#[test]
fn fallthrough_jumps_disappear_without_changing_flags_or_memory() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for jump in [
        "jp z", "jp nz", "jp c", "jp nc", "jp pe", "jp po", "jp p", "jp m", "jr z", "jr", "jp",
    ] {
        let source = format!("entry:\nld a,(INPUT)\ncp 128\n{jump},next\nnext:\nalias:\npush af\npop hl\nld (OUTPUT),hl\nret\n").replace("jr,next", "jr next").replace("jp,next", "jp next");
        let code = optimized(&source, &slots, true);
        assert!(!code.contains(" next"), "{code}");
        let (mut raw, _) = fixture.assemble("raw-jump", &source, &slots);
        let (mut combined, _) = fixture.assemble("combined-jump", &code, &slots);
        for value in 0..=255u8 {
            run(&mut raw, 0x4000, &[value]);
            run(&mut combined, 0x4000, &[value]);
            equal(&raw, &combined);
        }
    }
}

#[test]
fn disabled_group_preserves_the_existing_pass_and_unknown_operations_fail_closed() {
    let slots = Slots::new();
    let source =
        "entry:\nld a,37\nld c,a\nld a,(INPUT)\ncp c\npush af\npop hl\nld (OUTPUT),hl\nret\n";
    let previous = optimized(source, &slots, false);
    let mut disabled = options(false);
    disabled.cfg_registers = false;
    assert_eq!(
        machine::clean(source, &slots, &BTreeSet::new()),
        machine::clean_with_options(source, &slots, &BTreeSet::new(), &disabled)
    );
    assert!(previous.contains("cp c"));
    let opaque = "entry:\nld a,5\nld c,a\nld a,r\ncp c\nret\n";
    assert_eq!(
        optimized(opaque, &slots, false),
        optimized(opaque, &slots, true)
    );
}

#[test]
fn changing_instruction_lengths_rechecks_jr_and_djnz_boundaries() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let branch = format!("entry:\nld c,7\nld a,(INPUT)\nor a\njr z,target\ncp c\n{}target:\npush af\npop hl\nld (OUTPUT),hl\nret\n", "nop\n".repeat(126));
    let code = optimized(&branch, &slots, true);
    assert!(
        code.contains("jp z,target"),
        "the longer compare needs a long branch: {code}"
    );
    assert!(code.contains("cp 7"));
    let (mut raw, _) = fixture.assemble("raw-range-jr", &branch, &slots);
    let (mut combined, _) = fixture.assemble("combined-range-jr", &code, &slots);
    for value in 0..=255u8 {
        run(&mut raw, 0x4000, &[value]);
        run(&mut combined, 0x4000, &[value]);
        equal(&raw, &combined);
    }
    // DJNZ must preserve flags. Retain the old function if its +127
    // displacement becomes +128; DEC B/JP NZ would destroy the taken-path flags.
    let loop_body = format!("entry:\nld c,7\nld a,(INPUT+1)\nld b,a\nld a,(INPUT)\nor a\ndjnz target\ncp c\n{}target:\npush af\npop hl\nld (OUTPUT),hl\nret\n", "nop\n".repeat(126));
    let previous = optimized(&loop_body, &slots, false);
    let code = optimized(&loop_body, &slots, true);
    assert_eq!(code, previous);
    let (mut raw, _) = fixture.assemble("raw-range-djnz", &loop_body, &slots);
    let (mut combined, _) = fixture.assemble("combined-range-djnz", &code, &slots);
    for value in 0..=255u8 {
        for count in [1, 2] {
            run(&mut raw, 0x4000, &[value, count]);
            run(&mut combined, 0x4000, &[value, count]);
            equal(&raw, &combined);
        }
    }
}
