//! Native differential execution of instruction combining, independent of C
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

#[test]
fn biased_index_matches_one_relocated_add_for_every_word() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (pair, arithmetic, offset) in [
        ("de", "or a\nsbc hl,de", -17408i32),
        ("bc", "add hl,bc", 17408),
    ] {
        let source = format!("ld hl,(INPUT)\nld {pair},17408\n{arithmetic}\nld {pair},OUTPUT+3\nadd hl,{pair}\nld (OUTPUT),hl\nret\n");
        let hand = format!(
            "ld hl,(INPUT)\nld {pair},OUTPUT{:+}\nadd hl,{pair}\nld (OUTPUT),hl\nret\n",
            offset + 3
        );
        let optimized = optimized(&source, &slots, true);
        let (mut raw, before) = fixture.assemble("bias", &source, &slots);
        let (mut selected, after) = fixture.assemble("fold", &optimized, &slots);
        let (mut expected, hand_size) = fixture.assemble("one-add", &hand, &slots);
        assert_eq!(after, hand_size, "{optimized}");
        assert!(after < before);
        for word in 0..=u16::MAX {
            for cpu in [&mut raw, &mut selected, &mut expected] {
                cpu.memory[0x9000..0x9002].copy_from_slice(&word.to_le_bytes());
                cpu.call(0x4000).unwrap();
            }
            equal(&raw, &selected);
            equal(&selected, &expected);
        }
        assert_eq!((selected.steps, selected.cycles), (5, 63));
        assert_eq!(selected.cycles, expected.cycles);
        assert_eq!(
            raw.cycles - selected.cycles,
            if pair == "de" { 29 } else { 21 }
        );
    }
}

#[test]
fn immediate_words_and_low_first_stores_match_the_hand_bus_trace() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let source="ld a,205\nld l,a\nld a,171\nld h,a\nld (OUTPUT+2),hl\nld a,127\nld (__eb_obj_port),a\nld a,192\nld (__eb_obj_port+1),a\nld a,0\nld (OUTPUT+4),a\nret\n";
    let hand =
        "ld hl,43981\nld (OUTPUT+2),hl\nld hl,49279\nld (OUTPUT),hl\nxor a\nld (OUTPUT+4),a\nret\n";
    let optimized = optimized(source, &slots, true);
    let assemble = |name: &str, code: &str| {
        fixture.assemble(name, &format!("__eb_obj_port EQU OUTPUT\n{code}"), &slots)
    };
    let (mut raw, before) = assemble("setup", source);
    let (mut selected, after) = assemble("setup-opt", &optimized);
    let (mut expected, hand_size) = assemble("setup-hand", hand);
    for cpu in [&mut raw, &mut selected, &mut expected] {
        cpu.call(0x4000).unwrap();
    }
    equal(&raw, &selected);
    equal(&selected, &expected);
    assert_eq!(after, hand_size, "{optimized}");
    assert_eq!((before, raw.cycles), (25, 108));
    assert_eq!((after, selected.steps, selected.cycles), (17, 7, 79));
    assert_eq!(selected.cycles, expected.cycles);
}

#[test]
fn live_flags_registers_and_control_flow_block_constant_fusion() {
    let slots = Slots::new();
    let bias = "ld hl,(INPUT)\nld de,17408\nor a\nsbc hl,de\nld de,OUTPUT\nadd hl,de\n";
    for suffix in [
        "push af\npop bc\nld (OUTPUT+2),bc",
        "ld (OUTPUT+2),de",
        "jr z,end\nld (OUTPUT+2),a\nend:",
    ] {
        let selected = optimized(
            &format!("{bias}{suffix}\nld (OUTPUT),hl\nret\n"),
            &slots,
            true,
        );
        assert!(selected.contains("sbc hl,de"), "{selected}");
    }
    let live = optimized("ld a,(INPUT)\ncp 4\nld a,0\nld l,a\nld h,a\npush af\npop de\nld (OUTPUT+2),de\nld (OUTPUT),hl\nret\n",&slots,true);
    assert!(!live.contains("xor a"), "{live}");
    for suffix in ["ld (OUTPUT),hl", "ld (OUTPUT),a"] {
        let source=format!("ld hl,(INPUT)\nld a,3\nld (__eb_obj_port),a\nld a,4\nld (__eb_obj_port+1),a\n{suffix}\nret\n");
        let code = optimized(&source, &slots, true);
        assert!(code.contains("ld (__eb_obj_port),a"), "{code}");
    }
}

#[test]
fn late_memory_alu_matches_hand_code_for_every_pair_and_carry() {
    let slots = Slots::new();
    let fixture = Fixture::new();
    for operation in [
        "add a,", "adc a,", "sub ", "sbc a,", "and ", "xor ", "or ", "cp ",
    ] {
        let end = "push af\npop hl\nld (OUTPUT),hl\nret\n";
        let source =
            format!("ld a,(INPUT)\nld b,a\nld a,(INPUT+1)\nld c,a\nld a,b\n{operation}c\n{end}");
        let hand = format!("ld a,(INPUT)\nld hl,INPUT+1\n{operation}(hl)\n{end}");
        let code = optimized(&source, &slots, true);
        // Cpu::call resets AF. Enter through OR A or SCF to exercise both
        // carry inputs using real instructions outside the optimized body.
        let assemble = |name: &str, body: &str| {
            fixture.assemble(name, &format!("or a\njr body\nscf\nbody:\n{body}"), &slots)
        };
        let (mut raw, before) = assemble("alu-source", &source);
        let (mut result, after) = assemble("alu-final", &code);
        let (reference, hand_size) = assemble("alu-hand", &hand);
        assert_eq!(after, hand_size, "{code}");
        assert_eq!(before - after, 3);
        assert_eq!(
            &result.memory[0x4000..0x4000 + after],
            &reference.memory[0x4000..0x4000 + after]
        );
        for state in 0..=u16::MAX {
            let [left, right] = state.to_le_bytes();
            for (entry, carry) in [(0x4000, 0), (0x4003, 1)] {
                for cpu in [&mut raw, &mut result] {
                    cpu.memory[0x9000..0x9002].copy_from_slice(&[left, right]);
                    cpu.call(entry).unwrap();
                }
                if operation == "adc a," {
                    assert_eq!(result.a, left.wrapping_add(right).wrapping_add(carry));
                } else if operation == "sbc a," {
                    assert_eq!(result.a, left.wrapping_sub(right).wrapping_sub(carry));
                }
                equal(&raw, &result);
                assert_eq!(raw.cycles - result.cycles, 12);
            }
        }
    }
}

#[test]
fn late_repeated_stores_keep_low_first_bus_order_and_live_registers() {
    let slots = Slots::new();
    let fixture = Fixture::new();
    let setup = "ld a,(INPUT)\n";
    let words = concat!(
        "ld (__eb_obj_device),a\nld (__eb_obj_device+1),a\n",
        "ld (__eb_obj_device+5),a\nld (__eb_obj_device+6),a\n",
    );
    let tail = "push af\npop hl\nld (OUTPUT+8),hl\nret\n";
    let source = format!("{setup}{words}{tail}");
    let hand = format!("{setup}ld l,a\nld h,a\nld (OUTPUT),hl\nld (OUTPUT+5),hl\n{tail}");
    let code = optimized(&source, &slots, true);
    let assemble = |name: &str, text: &str| {
        fixture.assemble(name, &format!("__eb_obj_device EQU OUTPUT\n{text}"), &slots)
    };
    let (mut raw, before) = assemble("stores", &source);
    let (mut result, after) = assemble("stores-final", &code);
    let (mut reference, hand_size) = assemble("stores-hand", &hand);
    assert_eq!(after, hand_size, "{code}");
    assert_eq!(before - after, 4);
    for value in 0..=255u8 {
        for cpu in [&mut raw, &mut result, &mut reference] {
            run(cpu, 0x4000, &[value]);
        }
        equal(&raw, &result);
        equal(&reference, &result);
        assert_eq!(raw.cycles - result.cycles, 12);
    }
    let live = format!("{setup}{words}ld (OUTPUT+10),hl\nret\n");
    assert_eq!(optimized(&live, &slots, true).matches("),a").count(), 4);
    let reverse = "ld a,(INPUT)\nld (__eb_obj_device+1),a\nld (__eb_obj_device),a\nret\n";
    assert_eq!(optimized(reverse, &slots, true).matches("),a").count(), 2);
}

#[test]
fn late_compare_folds_test_all_bytes_and_reject_live_results() {
    let slots = Slots::new();
    let fixture = Fixture::new();
    for (test, condition, replacement) in [
        ("cp 1", "z", "dec a"),
        ("cp 255", "nz", "inc a"),
        ("cp 1", "nc", "or a"),
        ("cp 128", "c", "rlca"),
        ("and 1", "z", "rrca"),
        ("and 128", "nz", "rlca"),
    ] {
        let prefix = format!("ld a,(INPUT)\n{test}\njr {condition},taken\n");
        let source =
            format!("{prefix}ld a,17\nld (OUTPUT),a\nret\ntaken:\nld a,29\nld (OUTPUT),a\nret\n");
        let code = optimized(&source, &slots, true);
        assert!(code.contains(replacement), "{code}");
        let (mut raw, before) = fixture.assemble("compare", &source, &slots);
        let (mut result, after) = fixture.assemble("compare-final", &code, &slots);
        assert_eq!(before - after, 1);
        for value in 0..=255u8 {
            for cpu in [&mut raw, &mut result] {
                run(cpu, 0x4000, &[value]);
            }
            equal(&raw, &result);
            assert_eq!(raw.cycles - result.cycles, 3);
        }
        for branch in ["ret\ntaken:\n", "nop\ntaken:\n"] {
            let live = format!("{prefix}{branch}push af\npop hl\nld (OUTPUT),hl\nret\n");
            let selected = optimized(&live, &slots, true);
            assert!(selected.contains(test), "{selected}");
        }
    }
}

#[test]
fn late_alu_operands_and_tail_calls_require_proven_register_and_call_abis() {
    let slots = Slots::new();
    let source = "ld b,a\nld a,(INPUT)\nld c,a\nld a,b\ncp c\n";
    for operand in ["bc", "hl"] {
        let live =
            format!("{source}ld (OUTPUT),{operand}\npush af\npop hl\nld (OUTPUT+2),hl\nret\n");
        assert!(!optimized(&live, &slots, true).contains("cp (hl)"));
    }
    let address = "ld l,a\nld a,(hl)\nld c,a\nld a,l\ncp c\npush af\npop hl\nld (OUTPUT),hl\nret\n";
    assert!(!optimized(address, &slots, true).contains("cp (hl)"));

    let mut opts = options(true);
    opts.branch_fusion = true;
    opts.calls.insert("child".into(), Default::default());
    let select = |body: &str| machine::clean_with_options(body, &slots, &Default::default(), &opts);
    assert_eq!(select("call child\nret\n").trim(), "jp child");
    for body in [
        "call unknown\nret\n",
        "call nz,child\nret\n",
        "call child\nret z\nret\n",
        "call child\nexit:\nret\n",
    ] {
        assert!(select(body).contains("call"), "{body}");
    }
}
