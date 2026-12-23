//! Native differential execution of instruction combining, independent of C
//! lowering. Raw, previous-pass, and combined code share the same bus contract.
include!("z80_support/optimizer.rs");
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
fn byte_loads_retarget_in_place_even_if_the_source_changes() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (n, (before, between, from)) in [
        ("ld hl,INPUT", "inc hl\nld c,(hl)", "(hl)"),
        ("ld ix,INPUT+1", "ld c,(ix+0)", "(ix-1)"),
        ("ld hl,(INPUT)", "inc l\nld c,h", "l"),
    ]
    .into_iter()
    .enumerate()
    {
        let body = |reg: &str, copy: &str| {
            format!("{before}\nld {reg},{from}\n{between}\n{copy}ld (OUTPUT),bc\nret\n")
        };
        let source = body("a", "ld b,a\n");
        let code = optimized(&source, &slots, true);
        let (mut raw, old_size) = fixture.assemble(&format!("before-{n}"), &source, &slots);
        let (mut actual, size) = fixture.assemble(&format!("after-{n}"), &code, &slots);
        let (mut hand, best) = fixture.assemble(&format!("hand-{n}"), &body("b", ""), &slots);
        assert!(size < old_size && size <= best, "{code}");
        for value in 0..=255u8 {
            for cpu in [&mut raw, &mut actual, &mut hand] {
                run(cpu, 0x4000, &[value, !value]);
            }
            equal(&raw, &actual);
            equal(&hand, &actual);
            assert!(actual.cycles <= hand.cycles);
        }
    }
}

#[test]
fn byte_retargeting_respects_implicit_uses_pairs_and_live_results() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (n, (between, after)) in [
        ("push af\npop hl\nld (OUTPUT+2),hl", ""),
        ("ld (OUTPUT+2),bc", ""),
        ("inc a", ""),
        ("inc bc\nld (OUTPUT+2),bc", ""),
        ("ld c,(ix+1)", "ld (OUTPUT+2),a\n"),
        ("cp 128\njr c,skip\ninc a\nskip:", ""),
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!(
            "ld ix,INPUT\nld bc,517\nld a,(ix+0)\n{between}\nld b,a\n{after}ld (OUTPUT),bc\nret\n"
        );
        let code = optimized(&source, &slots, true);
        let (mut raw, _) = fixture.assemble(&format!("before-{n}"), &source, &slots);
        let (mut actual, _) = fixture.assemble(&format!("after-{n}"), &code, &slots);
        for value in 0..=255u8 {
            run(&mut raw, 0x4000, &[value, !value]);
            run(&mut actual, 0x4000, &[value, !value]);
            equal(&raw, &actual);
        }
    }
}

#[test]
fn ordinary_indexed_fields_keep_their_value_across_neighboring_writes() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let body = "ld ix,INPUT+3\nld hl,(INPUT)\nld (ix-1),h\nld (ix+0),l\n\
                inc (ix+1)\nld a,(ix-1)\nld (OUTPUT),a\nret\n";
    let mut opts = options(true);
    let lower = |opts: &machine::MachineOptions| {
        machine::clean_with_options(body, &slots, &BTreeSet::new(), opts)
    };
    let guarded = lower(&opts);
    assert!(guarded.contains("ld a,(ix-1)"), "{guarded}");
    opts.ordinary_loads = true;
    let selected = lower(&opts);
    assert!(selected.contains("ld a,h"), "{selected}");
    let (mut raw, _) = fixture.assemble("raw", body, &slots);
    let (mut before, old_size) = fixture.assemble("guarded", &guarded, &slots);
    let (mut after, new_size) = fixture.assemble("selected", &selected, &slots);
    assert_eq!(old_size - new_size, 2);
    for high in 0..=255u8 {
        let input = [!high, high, 0, 0, high];
        for cpu in [&mut raw, &mut before, &mut after] {
            run(cpu, 0x4000, &input);
        }
        equal(&raw, &before);
        assert_eq!(before.cycles - after.cycles, 15);
        assert_eq!(
            before.accesses.remove(6),
            z80_support::Access::Read {
                address: 0x9002,
                value: high
            }
        );
        equal(&before, &after);
    }
}

#[test]
fn global_word_store_invalidates_reads_through_aliasing_pointers() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let opts = machine::MachineOptions {
        ordinary_loads: true,
        address_retention: true,
        isolated_frame: true,
        global_sizes: BTreeMap::from([("__eb_obj_pair".into(), 2)]).into(),
        ..options(true)
    };
    let header = "__eb_obj_pair EQU INPUT+2\n";
    for (base, source, displacement) in [("hl", "(hl)", 0), ("ix", "(ix-1)", 1)] {
        let body = format!(
            "ld {base},(INPUT)\nld de,0xa53c\nld a,{source}\nld c,a\n\
             ld (__eb_obj_pair),de\nld a,{source}\nxor c\nld (OUTPUT),a\nret\n"
        );
        let code = machine::clean_with_options(&body, &slots, &BTreeSet::new(), &opts);
        let (mut raw, _) = fixture.assemble("raw", &format!("{header}{body}"), &slots);
        let (mut selected, _) = fixture.assemble("selected", &format!("{header}{code}"), &slots);
        for (offset, written) in [0x3c, 0xa5].into_iter().enumerate() {
            let input = [2 + offset as u8 + displacement, 0x90, 7, 7];
            run(&mut raw, 0x4000, &input);
            run(&mut selected, 0x4000, &input);
            assert_eq!(selected.memory[0x9010], written ^ 7, "{code}");
            equal(&raw, &selected);
        }
    }
}

#[test]
fn only_the_edge_that_calls_must_reload_an_ordinary_global() {
    let fixture = Fixture::new();
    let body = "ld a,(__eb_obj_mode)\ncp 7\njr nz,__eb_label_join\ncall change\n\
                __eb_label_join:\nld a,(__eb_obj_mode)\npush af\npop hl\nld (OUTPUT),hl\nret\n";
    let header = "__eb_obj_mode EQU 0x9000\n";
    let change = "change:\nld a,42\nld (__eb_obj_mode),a\nxor a\nret\n";
    let mut opts = machine::MachineOptions {
        address_retention: true,
        branch_fusion: true,
        calls: BTreeMap::from([("change".into(), machine::CallAbi::default())]),
        global_sizes: BTreeMap::from([("__eb_obj_mode".into(), 1)]).into(),
        ..options(true)
    };
    let slots = Slots::new();
    let lower = |opts: &machine::MachineOptions| {
        machine::clean_with_options(body, &slots, &BTreeSet::new(), opts)
    };
    let guarded = lower(&opts);
    assert!(guarded.contains("call z,change"), "{guarded}");
    assert_eq!(guarded.matches("ld a,(__eb_obj_mode)").count(), 2);
    opts.ordinary_loads = true;
    let code = lower(&opts);
    assert!(
        code.contains("call change\n    ld a,(__eb_obj_mode)\n__eb_label_join:"),
        "{code}"
    );
    let (mut old, _) = fixture.assemble("reload-raw", &format!("{header}{body}{change}"), &slots);
    let (mut fused, _) =
        fixture.assemble("reload-cond", &format!("{header}{guarded}{change}"), &slots);
    let (mut new, _) = fixture.assemble("reload-join", &format!("{header}{code}{change}"), &slots);
    for mode in 0..=255 {
        run(&mut old, 0x4000, &[mode]);
        run(&mut fused, 0x4000, &[mode]);
        run(&mut new, 0x4000, &[mode]);
        equal(&old, &fused);
        if mode != 7 {
            assert_eq!(old.cycles - new.cycles, 13);
            assert_eq!(fused.cycles - new.cycles, 11);
            assert_eq!(
                old.accesses.remove(1),
                z80_support::Access::Read {
                    address: 0x9000,
                    value: mode
                }
            );
        }
        equal(&old, &new);
    }
    // An unrelated register value cannot supply the reload. The delayed
    // conditional-call fold must still run when there was no opportunity.
    let changed = body.replacen("cp 7", "and 7", 1);
    let fallback = machine::clean_with_options(&changed, &slots, &BTreeSet::new(), &opts);
    assert!(fallback.contains("call z,change"), "{fallback}");
    assert_eq!(fallback.matches("ld a,(__eb_obj_mode)").count(), 2);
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
fn dead_address_arithmetic_obeys_call_abi_with_or_without_combining() {
    let slots = Slots::new();
    for combine in [false, true] {
        let mut opts = options(combine);
        opts.calls.insert("child".into(), Default::default());
        let select = |tail: &str| {
            // Replace HL before the call so only flag uses can keep ADD alive.
            let body = format!("ld de,13\nadd hl,de\nld hl,0\n{tail}\nret\n");
            machine::clean_with_options(&body, &slots, &BTreeSet::new(), &opts)
        };
        let dead = select("call child");
        assert!(
            !dead.contains("add hl,de") && !dead.contains("ld de,13"),
            "{dead}"
        );
        for tail in [
            "call unknown",
            "call c,child",
            "push af\npop bc\nld (OUTPUT),bc\ncall child",
            "jr z,skip\ncall child\nskip:\nadc a,1\nld (OUTPUT),a",
        ] {
            let code = select(tail);
            assert!(
                code.contains("add hl,de"),
                "{tail} lost carry or AF: {code}"
            );
        }
    }
}

#[test]
fn neutral_byte_operands_can_be_on_either_side_only_when_flags_are_dead() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (op, identity) in [("add a,", 0), ("or ", 0), ("xor ", 0), ("and ", 255)] {
        for (side, setup) in [
            ("left", format!("ld a,(INPUT)\nld b,a\nld a,{identity}")),
            ("right", format!("ld b,{identity}\nld a,(INPUT)")),
        ] {
            for (flags, save) in [
                ("dead", ""),
                ("live", "push af\npop hl\nld (OUTPUT+1),hl\n"),
            ] {
                let source = format!("{setup}\n{op}b\n{save}ld (OUTPUT),a\nret\n");
                let code = optimized(&source, &slots, true);
                if flags == "dead" {
                    assert_eq!(
                        code.lines().map(str::trim).collect::<Vec<_>>(),
                        ["ld a,(INPUT)", "ld (OUTPUT),a", "ret"]
                    );
                }
                let case = format!("{}-{side}-{flags}", op.split_whitespace().next().unwrap());
                let (mut raw, _) = fixture.assemble(&format!("raw-{case}"), &source, &slots);
                let (mut actual, _) = fixture.assemble(&case, &code, &slots);
                for value in 0..=255u8 {
                    run(&mut raw, 0x4000, &[value]);
                    run(&mut actual, 0x4000, &[value]);
                    equal(&raw, &actual);
                }
            }
        }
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
fn reversed_comparison_returns_zero_for_every_unsigned_failure() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let source = "ld hl,(INPUT)\nld a,h\nadd a,5\nld c,a\nld a,l\ncp c\n\
                  jr c,__eb_label_pass\nxor a\nret\n\
                  __eb_label_pass:\nld a,(INPUT+2)\nret\n";
    let mut opts = options(true);
    opts.return_registers.insert("a".into());
    let code = machine::clean_with_options(source, &slots, &BTreeSet::new(), &opts);
    assert!(
        code.contains("cp l\n") && code.contains("ret z\n"),
        "{code}"
    );
    let (mut raw, before) = fixture.assemble("return-raw", source, &slots);
    let (mut result, after) = fixture.assemble("return-folded", &code, &slots);
    assert_eq!(before - after, 2, "{code}");
    for pair in 0..=u16::MAX {
        let [lhs, byte] = pair.to_le_bytes();
        let rhs = byte.wrapping_add(5);
        for cpu in [&mut raw, &mut result] {
            run(cpu, 0x4000, &[lhs, byte, 37]);
            assert_eq!(cpu.a, if lhs < rhs { 37 } else { 0 });
        }
        // In particular the third input must only be read on success.
        equal(&raw, &result);
        let saved = match lhs.cmp(&rhs) {
            std::cmp::Ordering::Less => 3,
            std::cmp::Ordering::Equal => 6,
            std::cmp::Ordering::Greater => 11,
        };
        assert_eq!(raw.cycles - result.cycles, saved);
    }
}

#[test]
fn conditional_zero_return_preserves_continuation_flags_and_live_values() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let mut opts = options(true);
    opts.return_registers.insert("a".into());
    let fold = |text: &str| machine::clean_with_options(text, &slots, &BTreeSet::new(), &opts);
    let source = "ld a,(INPUT)\ncp 23\njr nz,__eb_label_pass\nxor a\nret\n\
                  __eb_label_pass:\nld a,(INPUT+1)\nadc a,0\nret\n";
    let code = fold(source);
    assert!(code.contains("ret z\n"), "{code}");
    let (mut raw, before) = fixture.assemble("zero-raw", source, &slots);
    let (mut result, after) = fixture.assemble("zero-folded", &code, &slots);
    assert_eq!(before - after, 1);
    for input in 0..=u8::MAX {
        for cpu in [&mut raw, &mut result] {
            run(cpu, 0x4000, &[input, 42]);
        }
        equal(&raw, &result);
        assert_eq!(raw.a, result.a);
    }
    let test = "ld hl,(INPUT)\nld a,h\nadd a,5\nld c,a\nld a,l\ncp c\n\
                jr c,__eb_label_pass\nxor a\nret\n__eb_label_pass:\n";
    for use_live in ["ld a,c", "ld a,h\nadc a,0", "ld (OUTPUT),a"] {
        let selected = fold(&format!("{test}{use_live}\nret\n"));
        assert!(!selected.contains("cp l\n"), "{selected}");
    }
    let live_a = fold(&format!("{test}ld (OUTPUT),a\nret\n"));
    assert!(!live_a.contains("ret nc\n"), "{live_a}");
    let effect = fold(&source.replace("xor a", "ld (OUTPUT),a\nxor a"));
    assert!(!effect.contains("ret z\n"), "{effect}");
}

// Find the first enabled sample below the threshold. The hit takes a
// tail exit, while the exhausted path uses a normal call to the same sink.
const RECORD_SCAN: &str = "__eb_fn_find:
    ld hl,0x91f9
    ld a,248
    ld de,2
__eb_label_head:
    bit 0,(hl)
    jr z,__eb_label_next
    ld e,a
    push hl
    pop ix
    ld a,(ix+1)
    ld b,a
    ld a,(INPUT)
    ld c,a
    ld a,b
    cp c
    jr nc,__eb_label_miss
    ld a,e
    add a,8
    jp __eb_fn_report
__eb_label_miss:
    ld a,e
    ld e,2
__eb_label_next:
    add hl,de
    inc a
    jr nz,__eb_label_head
    ld a,255
    call __eb_fn_report
    ret
__eb_fn_report:
    ld (OUTPUT),a
    ret\n";

#[test]
fn countdown_preserves_indices_and_ordered_reads_across_page_boundaries() {
    let fixture = Fixture::new();
    let private = BTreeSet::from(["find"]);
    for n in [8usize, 256] {
        let source = RECORD_SCAN
            .replace("ld a,248", &format!("ld a,{}", 256 - n))
            .replace("add a,8", &format!("add a,{}", n % 256));
        let selected = machine::private_bytes(&source, &private, |_| false).unwrap();
        assert!(selected.contains("djnz __eb_label_head"), "{selected}");
        let (mut old, bytes) = fixture.assemble("scan", &source, &Slots::new());
        let (mut new, size) = fixture.assemble("count", &selected, &Slots::new());
        assert!(size < bytes);
        old.trace(0x91f9, 2 * n);
        new.trace(0x91f9, 2 * n);
        let mut cycles = [0u64; 2];
        let mut check = |limit: u8, rows: &[u8]| {
            for (i, cpu) in [&mut old, &mut new].into_iter().enumerate() {
                cpu.memory[0x91f9..0x91f9 + rows.len()].copy_from_slice(rows);
                run(cpu, 0x4000, &[limit]);
                cycles[i] += cpu.cycles;
            }
            equal(&old, &new);
            let first = rows
                .chunks_exact(2)
                .position(|r| r[0] & 1 != 0 && r[1] < limit);
            assert_eq!(new.memory[0x9010], first.unwrap_or(255) as u8);
            assert!(new.cycles < old.cycles);
        };
        if n == 8 {
            for active in 0..=u8::MAX {
                for accepted in 0..=u8::MAX {
                    let rows: [u8; 16] = std::array::from_fn(|i| {
                        let mask = 1 << (i / 2);
                        if i % 2 == 0 {
                            u8::from(active & mask != 0)
                        } else {
                            128 - u8::from(accepted & mask != 0)
                        }
                    });
                    check(128, &rows);
                }
            }
        } else {
            let mut rows = [0; 512];
            check(255, &rows);
            for i in 0..256 {
                rows[2 * i] = 1;
                check(1, &rows);
                rows[2 * i] = 0;
            }
        }
        println!("scan {n} records, {bytes} -> {size} bytes, {cycles:?} clocks");
    }
}

#[test]
fn countdown_requires_dead_scratch_bytes_and_private_loop_edges() {
    let private = BTreeSet::from(["find"]);
    assert!(machine::private_bytes(RECORD_SCAN, &BTreeSet::from(["report"]), |_| false).is_none());
    let changed = RECORD_SCAN.replace("ld e,2", "ld e,3");
    let kept = machine::private_bytes(&changed, &private, |_| false).unwrap();
    assert!(kept.contains("ld e,3"), "{kept}");
    for (old, new) in [
        ("ld a,255", "ld a,b"),
        ("ld a,255", "ld a,c"),
        ("ld a,255", "ld (OUTPUT+1),a\nld a,255"),
        ("ld a,255", "adc a,0"),
        ("ld a,255", "ret nz\nld a,255"),
        ("ld (OUTPUT),a", "ld a,e\nld (OUTPUT),a"),
        ("ld (OUTPUT),a", "ld a,b\nld (OUTPUT),a"),
        ("call __eb_fn_report", "call unknown"),
        ("push hl", "push bc\npop bc\npush hl"),
        ("push hl", "ld d,a\npush hl"),
        ("ld a,(INPUT)", "ld a,e"),
        ("ld a,(INPUT)", "call unknown\nld a,(INPUT)"),
        ("add a,8", "add a,8\nret c"),
        ("ld a,255", "jr z,__eb_label_miss\nld a,255"),
        ("ld hl,0x91f9", "ld hl,__eb_label_miss"),
        ("ld hl,0x91f9", "jr z,__eb_label_head\nld hl,0x91f9"),
    ] {
        let source = RECORD_SCAN.replace(old, new);
        assert_ne!(source, RECORD_SCAN);
        assert!(
            machine::private_bytes(&source, &private, |_| false).is_none(),
            "{new}"
        );
    }
}

#[test]
fn fused_predicates_preserve_both_exits_and_ordered_reads() {
    // The second call branches on success. A scratch byte is dead after
    // the first call and observable after the second.
    let source = "__eb_fn_run:
    ld hl,INPUT
    ld b,1
    ld c,0
__eb_label_loop:
    call __eb_fn_test
    or a
    jr z,__eb_label_miss
    inc c
__eb_label_miss:
    xor a
    ld d,201
    call __eb_fn_test
    or a
    jr nz,__eb_label_hit
    inc c
    inc c
__eb_label_hit:
    xor a
    ld a,c
    ld (OUTPUT),a
    ld a,d
    ld (OUTPUT+1),a
    djnz __eb_label_loop
    ret
__eb_fn_test:
    push hl
    pop ix
    ld a,(ix+1)
    cp 23
    ld d,0
    ld a,d
    ret c
    ret z
    ld a,(ix+0)
    cp 137
    jr nc,__eb_label_return
    ld e,8
__eb_label_return:
    ld a,d
    rla
    ret\n";
    let fused = machine::private_bytes(source, &BTreeSet::from(["test"]), |_| false).unwrap();
    assert_eq!(fused.matches("ld d,0").count(), 1, "{fused}");
    assert!(!fused.contains("call"), "{fused}");
    let fixture = Fixture::new();
    let (mut before, _) = fixture.assemble("calls", source, &Slots::new());
    let (mut after, _) = fixture.assemble("fused", &fused, &Slots::new());
    // Either routine can own the shared carry-to-byte tail. The other
    // caller must still reach it when both test calls are inlined.
    let shared = source.replace(
        "djnz __eb_label_loop\n    ret",
        "djnz __eb_label_loop\n    call __eb_fn_low\n    ld (OUTPUT+2),a\n    ret",
    );
    let low = "__eb_fn_low:\n    ld d,0\n    ld a,(hl)\n    cp 101\n";
    let (prefix, tail) = shared.split_once("__eb_label_return:\n").unwrap();
    let mut layouts = [
        ("local", format!("{shared}{low}    jp __eb_label_return\n")),
        ("external", format!("{prefix}__eb_label_return:\n    jr __eb_label_common\n{low}__eb_label_common:\n{tail}")),
    ].map(|(name, body)| {
        let inlined = machine::private_bytes(&body, &BTreeSet::from(["test"]), |_| false).unwrap();
        assert!(!inlined.contains("call __eb_fn_test"));
        let (original, _) = fixture.assemble(name, &body, &Slots::new());
        let (selected, _) = fixture.assemble(&format!("{name}-fused"), &inlined, &Slots::new());
        (original, selected)
    });
    for a in 0..=255u8 {
        for b in 0..=255u8 {
            run(&mut before, 0x4000, &[a, b]);
            run(&mut after, 0x4000, &[a, b]);
            equal(&before, &after);
            let expected = if b > 23 && a < 137 { 1 } else { 2 };
            assert_eq!(&after.memory[0x9010..0x9012], &[expected, 0]);
            assert!(after.cycles < before.cycles);
            for (original, selected) in &mut layouts {
                run(original, 0x4000, &[a, b]);
                run(selected, 0x4000, &[a, b]);
                equal(original, selected);
                assert_eq!(selected.memory[0x9012], u8::from(a < 101));
                assert!(selected.cycles < original.cycles);
            }
        }
    }
}

#[test]
fn conditional_returns_preload_only_pure_byte_values() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let mut opts = options(true);
    opts.return_registers.insert("a".into());
    let fold = |text: &str| machine::clean_with_options(text, &slots, &BTreeSet::new(), &opts);
    let template = "ld hl,(INPUT)\nld a,h\ncp 23\njr c,__eb_label_pass\nld a,l\nret\n\
                    __eb_label_pass:\nld a,(INPUT+2)\nadc a,0\nret\n";
    for src in ["l", "173"] {
        let text = template.replace("ld a,l", &format!("ld a,{src}"));
        let code = fold(&text);
        assert!(code.contains("ret nc\n"), "{code}");
        let (mut raw, old) = fixture.assemble("return-source", &text, &slots);
        let (mut opt, new) = fixture.assemble("return-selected", &code, &slots);
        assert!(new < old);
        for byte in 0..=u8::MAX {
            for cpu in [&mut raw, &mut opt] {
                run(cpu, 0x4000, &[!byte, byte, 19]);
            }
            equal(&raw, &opt);
            assert_eq!((raw.a, raw.f), (opt.a, opt.f));
        }
    }
    for load in ["ld a,(hl)", "ld a,(ix+1)", "ld a,(INPUT+3)"] {
        let code = fold(&template.replace("ld a,l", load));
        assert!(!code.contains("ret nc\n"), "{code}");
    }
    let live = fold(&template.replace("ld a,(INPUT+2)\n", ""));
    assert!(!live.contains("ret nc\n"), "{live}");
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

#[test]
fn indirect_compare_keeps_the_address_byte_supplied_in_a() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let setup = "ld hl,INPUT+15\nld a,(INPUT)\n";
    let body = "ld l,a\nld a,(hl)\nld c,a\nld a,l\ncp c\npush af\npop hl\nld (OUTPUT),hl\nret\n";
    let code = optimized(body, &slots, true);
    // The comparison can use (HL) directly only after L takes the input.
    let (before, _) = code.split_once("cp (hl)").expect(&code);
    assert!(before.contains("ld l,a\n"), "{code}");
    let (mut raw, _) = fixture.assemble("address-raw", &format!("{setup}{body}"), &slots);
    let (mut folded, _) = fixture.assemble("address-folded", &format!("{setup}{code}"), &slots);
    for offset in 1u8..15 {
        let mut input = [0; 16];
        input[0] = offset;
        for value in 0..=255u8 {
            input[usize::from(offset)] = value;
            for cpu in [&mut raw, &mut folded] {
                run(cpu, 0x4000, &input);
            }
            equal(&raw, &folded);
            assert_eq!(folded.memory[0x9011], offset);
            assert_eq!(folded.memory[0x9010] & 0x28, value & 0x28);
        }
    }
}

#[test]
fn indirect_alu_preserves_operands_flags_and_ordered_reads() {
    let fixture = Fixture::new();
    let slots = Slots::from([("saved".into(), (0x1000, 1))]);
    let opts = machine::MachineOptions {
        address_retention: true,
        isolated_frame: true,
        ..options(true)
    };
    // Supply both forms of the pointer and vary the incoming carry via RLCA.
    let setup = "ld hl,INPUT+1\nld ix,INPUT+4\nld a,(INPUT)\nld (saved),a\nld d,a\nrlca\n";
    for (operand, load, op) in [
        ("(hl)", "", "add a,"),
        ("(ix-3)", "ld a,d\n", "adc a,"),
        ("(hl)", "ld a,(saved)\n", "sbc a,"),
        ("(ix-3)", "ld a,128\n", "sub "),
        ("(hl)", "ld a,d\n", "and "),
        ("(ix-3)", "", "or "),
        ("(hl)", "", "xor "),
        ("(ix-3)", "ld a,(saved)\nld e,a\n", "cp "),
    ] {
        let source = format!(
            "ld c,{operand}\n{load}{op}c\npush af\npop hl\nld (OUTPUT),hl\nld (OUTPUT+2),de\nret\n"
        );
        let code = machine::clean_with_options(&source, &slots, &BTreeSet::new(), &opts);
        assert!(code.contains(&format!("{op}{operand}\n")), "{code}");
        let (mut raw, before) = fixture.assemble("alu-raw", &format!("{setup}{source}"), &slots);
        let (mut folded, after) = fixture.assemble("alu-folded", &format!("{setup}{code}"), &slots);
        assert_eq!(before - after, 1, "{code}");
        for left in [0, 1, 0x7f, 0x80, 0xfe, 0xff] {
            for right in 0..=255u8 {
                for cpu in [&mut raw, &mut folded] {
                    run(cpu, 0x4000, &[left, right]);
                }
                equal(&raw, &folded);
                assert_eq!(raw.cycles - folded.cycles, 4, "{code}");
            }
        }
    }
}

#[test]
fn folded_distance_can_read_an_ordinary_global_before_the_indirect_operand() {
    let opts = machine::MachineOptions {
        address_retention: true,
        spill_webs: true,
        branch_fusion: true,
        ordinary_loads: true,
        global_sizes: BTreeMap::from([("__eb_obj_origin".into(), 1)]).into(),
        ..options(true)
    };
    let slots = Slots::new();
    let header = "__eb_obj_origin equ INPUT\nld ix,INPUT+3\n";
    let body = "ld b,(ix-2)\nld a,(__eb_obj_origin)\nld c,b\ncp b\n\
                jr nc,__eb_label_ordered\nld c,a\nld a,b\njr __eb_label_join\n\
                __eb_label_ordered:\n__eb_label_join:\nsub c\nld (OUTPUT),a\nret\n";
    let fold = |opts: &machine::MachineOptions| {
        machine::finish_transfers(body, &slots, &BTreeSet::new(), opts).unwrap()
    };
    let code = fold(&opts);
    assert!(
        code.contains("sub (ix-2)") && code.contains("neg\n"),
        "{code}"
    );
    let mut ordered = opts.clone();
    ordered.ordinary_loads = false;
    assert!(!fold(&ordered).contains("sub (ix-2)"));
    let mut unknown = opts.clone();
    unknown.global_sizes = Default::default();
    assert!(!fold(&unknown).contains("sub (ix-2)"));

    let fixture = Fixture::new();
    let (mut raw, _) = fixture.assemble("distance-memory", &format!("{header}{body}"), &slots);
    let (mut folded, _) = fixture.assemble("distance-folded", &format!("{header}{code}"), &slots);
    for x in [0, 1, 127, 128, 254, 255] {
        for y in 0..=255 {
            for cpu in [&mut raw, &mut folded] {
                run(cpu, 0x4000, &[x, y]);
            }
            // Both reads are ordinary. The new instruction selects the
            // second address as the arithmetic operand.
            raw.accesses.swap(0, 1);
            equal(&raw, &folded);
            assert_eq!(folded.memory[0x9010], x.abs_diff(y));
        }
    }
}

#[test]
fn indirect_alu_rejects_exposed_loads_and_register_interference() {
    let slots = Slots::from([("saved".into(), (0x1000, 1))]);
    let opts = machine::MachineOptions {
        address_retention: true,
        isolated_frame: true,
        global_sizes: BTreeMap::from([("__eb_obj_byte".into(), 1)]).into(),
        ..options(true)
    };
    let check = |body: &str, opts: &machine::MachineOptions, pinned: BTreeSet<String>| {
        let source = format!("ld c,(hl)\n{body}\npush af\npop hl\nld (OUTPUT),hl\nret\n");
        let code = machine::clean_with_options(&source, &slots, &pinned, opts);
        assert!(!code.contains("cp (hl)"), "{source}\n{code}");
    };
    for body in [
        "ld a,(INPUT)\ncp c",
        "ld a,(__eb_obj_byte)\ncp c",
        "ld a,c\ncp c",
        "ld a,d\nld c,a\ncp c",
        "ld a,d\nld h,a\ncp c\nld (OUTPUT+2),hl",
        "cp c\nld (OUTPUT+2),bc",
    ] {
        check(body, &opts, BTreeSet::new());
    }
    let reload = "ld a,(saved)\ncp c";
    check(reload, &opts, BTreeSet::from(["saved".into()]));
    check(reload, &options(true), BTreeSet::new());
}

#[test]
fn direct_byte_updates_preserve_accumulator_and_captured_flags() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for op in ["inc", "dec"] {
        for reg in ["b", "c", "d", "e", "h", "l"] {
            let source = format!("entry:\nld a,(INPUT)\nld {reg},a\nscf\nld a,{reg}\n{op} a\nld {reg},a\npush af\nld a,{reg}\nld (OUTPUT),a\npop hl\nld (OUTPUT+1),hl\nret\n");
            let code = optimized(&source, &slots, true);
            let (mut raw, _) = fixture.assemble("raw-update", &source, &slots);
            let (mut optimized, _) = fixture.assemble("direct-update", &code, &slots);
            for value in 0..=255 {
                run(&mut raw, 0x4000, &[value]);
                run(&mut optimized, 0x4000, &[value]);
                equal(&raw, &optimized);
            }
        }
    }
}

#[test]
fn countdown_exposes_djnz_only_if_accumulator_and_flags_are_dead() {
    let slots = Slots::new();
    let source = "entry:\nld a,(INPUT)\nld b,a\nrepeat:\nld a,(hl)\nld (OUTPUT),a\ninc hl\nld a,b\ndec a\nld b,a\njp nz,repeat\nret\n";
    let code = optimized(source, &slots, true);
    assert!(code.contains("djnz repeat"), "{code}");
    for observe in ["ld (OUTPUT+1),a", "push af\npop hl\nld (OUTPUT+1),hl"] {
        let live = source.replace("ret\n", &format!("{observe}\nret\n"));
        assert!(!optimized(&live, &slots, true).contains("djnz repeat"));
    }
}

#[test]
fn half_clear_keeps_the_copied_zero_when_the_first_byte_is_overwritten() {
    let slots = Slots::new();
    let fixture = Fixture::new();
    for (copy, replacement) in [
        ("ld l,0\nld h,l\nld l,a", "ld h,0\n    ld l,a"),
        ("ld h,0\nld l,h\nld h,a", "ld l,0\n    ld h,a"),
    ] {
        let source = format!("entry:\nld a,(INPUT)\n{copy}\nld (OUTPUT),hl\nret\n");
        let code = optimized(&source, &slots, true);
        assert!(code.contains(replacement), "{code}");
        let (mut old, _) = fixture.assemble("clear-raw", &source, &slots);
        let (mut new, _) = fixture.assemble("clear-compact", &code, &slots);
        for x in 0..=255 {
            run(&mut old, 0x4000, &[x]);
            run(&mut new, 0x4000, &[x]);
            equal(&old, &new);
        }
    }
}

#[test]
fn pair_exchanges_require_both_source_bytes_to_be_dead() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (src, dst, copy) in [
        ("de", "hl", "ld l,e\nld h,d"),
        ("hl", "de", "ld d,h\nld e,l"),
    ] {
        let body = format!("entry:\nld {src},(INPUT)\nscf\n{copy}\nld (OUTPUT),{dst}\n");
        for reg in src.chars() {
            // Overwrite the copy so forwarding cannot satisfy the source
            // read from the destination and make the source genuinely dead.
            let live =
                format!("{body}inc {dst}\nld (OUTPUT+3),{dst}\nld a,{reg}\nld (OUTPUT+2),a\nret\n");
            let code = optimized(&live, &slots, true);
            assert!(!code.contains("ex de,hl"), "{live}became\n{code}");
            let (mut old, _) = fixture.assemble("raw-live", &live, &slots);
            let (mut new, _) = fixture.assemble("combined-live", &code, &slots);
            for x in 0..=255 {
                run(&mut old, 0x4000, &[x, !x]);
                run(&mut new, 0x4000, &[x, !x]);
                equal(&old, &new);
            }
        }
        let source = format!("{body}push af\npop hl\nld (OUTPUT+2),hl\nret\n");
        let code = optimized(&source, &slots, true);
        assert!(code.contains("ex de,hl"), "{code}");
        let (mut old, _) = fixture.assemble("raw-copy", &source, &slots);
        let (mut new, _) = fixture.assemble("pair-exchange", &code, &slots);
        for x in 0..=255 {
            run(&mut old, 0x4000, &[x, !x]);
            run(&mut new, 0x4000, &[x, !x]);
            equal(&old, &new);
        }
    }
}

#[test]
fn shift_in_uses_carry_and_preserves_observable_or_flags() {
    let fixture = Fixture::new();
    for (i, condition) in [
        "rlca\nand 1",
        "rlca\nrlca\nand 3\nand 1",
        "cp 153\nld a,0\nrla",
    ]
    .into_iter()
    .enumerate()
    {
        let body = format!("entry:\nld a,(INPUT)\nadd a,a\nld b,a\nld a,(INPUT+1)\n{condition}\nld c,a\nld a,b\nor c\npush af\npop hl\nld (OUTPUT),hl\nret\n");
        let code = optimized(&body, &Slots::new(), true);
        assert!(
            code.contains("rla\n") && !code.contains("add a,a"),
            "{code}"
        );
        let (mut reference, old) = fixture.assemble(&format!("before-{i}"), &body, &Slots::new());
        let (mut fast, new) = fixture.assemble(&format!("after-{i}"), &code, &Slots::new());
        assert!(new < old);
        for x in 0..=255 {
            for y in 0..=255 {
                run(&mut reference, 0x4000, &[x, y]);
                run(&mut fast, 0x4000, &[x, y]);
                equal(&reference, &fast);
            }
        }
        for reg in ["b", "c"] {
            let observed = body.replace("ret\n", &format!("ld a,{reg}\nld (OUTPUT+2),a\nret\n"));
            assert!(optimized(&observed, &Slots::new(), true).contains("add a,a"));
        }
    }
}

#[test]
fn unsigned_window_tests_agree_for_every_input_and_preserve_live_results() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let source = "ld a,(INPUT)\ncp 40\njr c,outside\ncp 93\njr nc,outside\n\
                  ld a,7\nld (OUTPUT),a\nret\noutside:\nxor a\nld (OUTPUT),a\nret\n";
    let code = optimized(source, &slots, true);
    assert!(
        code.contains("sub 40\n") && code.contains("cp 53\n"),
        "{code}"
    );
    let (mut reference, before) = fixture.assemble("range-before", source, &slots);
    let (mut fast, after) = fixture.assemble("range-after", &code, &slots);
    assert!(after < before);
    for x in 0..=255 {
        run(&mut reference, 0x4000, &[x]);
        run(&mut fast, 0x4000, &[x]);
        equal(&reference, &fast);
    }
    for guard in [
        source.replace("xor a", "inc a"),
        source.replace("ld a,7", "push af\npop hl\nld a,l"),
        source.replace("cp 93", "cp 12"),
        source
            .replace("jr nc,outside", "jr nc,other")
            .replace("outside:", "other:\nnop\noutside:"),
    ] {
        assert!(
            !optimized(&guard, &slots, true).contains("sub 40\n"),
            "{guard}"
        );
    }
}

#[test]
fn absolute_address_cancellation_requires_a_proven_base_and_dead_scratch_and_flags() {
    let slots = Slots::new();
    let source = "ld hl,(INPUT)\nld de,__eb_obj_window-36864\nadd hl,de\nld (OUTPUT),hl\nret\n";
    let rewrite = |source: &str, base| {
        let mut config = options(true);
        config.fixed_bases = BTreeMap::from([("__eb_obj_window".to_owned(), base)]).into();
        machine::clean_with_options(source, &slots, &BTreeSet::new(), &config)
    };
    let code = rewrite(source, 0x9000);
    assert!(!code.contains("add hl,de"), "{code}");
    assert!(optimized(source, &slots, true).contains("add hl,de"));
    assert!(rewrite(source, 0x9001).contains("add hl,de"));
    for read in ["ld (OUTPUT+2),de", "push af\npop bc\nld (OUTPUT+2),bc"] {
        let observed = source.replace("ret\n", &format!("{read}\nret\n"));
        assert!(rewrite(&observed, 0x9000).contains("add hl,de"));
    }
}

#[test]
fn repeated_displacements_keep_a_running_address_across_ordered_stores() {
    let slots = BTreeMap::from([("index".to_owned(), (0x1010, 2))]);
    let config = machine::MachineOptions {
        isolated_frame: true,
        address_retention: true,
        ..options(true)
    };
    let fixture = Fixture::new();
    for (base, stride) in [(0, 8), (16, -8)] {
        let mut source = String::from("ld hl,(INPUT)\nld a,(INPUT+2)\nld (index),hl\n");
        for k in 0..3 {
            if k > 0 {
                source.push_str("ld hl,(index)\n");
            }
            source.push_str(&format!(
                "ld de,OUTPUT+{}\nadd hl,de\nld (hl),a\ninc a\n",
                base + k * stride
            ));
        }
        source.push_str("ret\n");
        let (code, _) =
            machine::stack_spills::apply(&source, &slots, &BTreeSet::new(), 2, &config).unwrap();
        assert!(!code.contains("push") && !code.contains("pop"), "{code}");
        assert_eq!(code.matches("ld de,").count(), 2, "{code}");
        let (mut raw, before) = fixture.assemble("raw", &source, &slots);
        let (mut fast, after) = fixture.assemble("fast", &code, &slots);
        assert!(after < before);
        for index in -8i16..8 {
            for byte in 0..=255 {
                let [lo, hi] = index.to_le_bytes();
                run(&mut raw, 0x4000, &[lo, hi, byte]);
                run(&mut fast, 0x4000, &[lo, hi, byte]);
                equal(&raw, &fast);
                assert!(fast.cycles < raw.cycles);
            }
        }
    }
}

#[test]
fn page_bases_preserve_index_carries_and_require_dead_flags_and_scratch() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let rewrite = |source: &str, base| {
        let mut config = options(true);
        config.address_retention = true;
        config.fixed_bases = BTreeMap::from([("__eb_obj_window".to_owned(), base)]).into();
        machine::clean_with_options(source, &slots, &BTreeSet::new(), &config)
    };
    for (base, shifts, pair) in [(0x6900u16, 2, "de"), (0xff00, 3, "bc"), (0x8100, 8, "de")] {
        let double = "add hl,hl\n".repeat(shifts);
        let source = format!(
            "ld a,(INPUT)\nld l,a\nld h,0\n{double}ld {pair},__eb_obj_window+16\n\
             add hl,{pair}\nld (OUTPUT),hl\nret\n"
        );
        let add = format!("add hl,{pair}");
        let window = base - 16;
        let code = rewrite(&source, window);
        assert!(!code.contains(&add), "{code}");
        let resolve = |body: &str| body.replace("__eb_obj_window", &window.to_string());
        let (mut raw, before) = fixture.assemble("raw", &resolve(&source), &slots);
        let (mut fast, after) = fixture.assemble("fast", &resolve(&code), &slots);
        assert!(after < before);
        for index in 0..=255u8 {
            run(&mut raw, 0x4000, &[index]);
            run(&mut fast, 0x4000, &[index]);
            equal(&raw, &fast);
            let address = base.wrapping_add(u16::from(index) << shifts);
            assert_eq!(&fast.memory[0x9010..0x9012], &address.to_le_bytes());
            assert!(fast.cycles < raw.cycles);
        }
        assert!(rewrite(&source, window + 1).contains(&add));
        let unresolved = source.replace("__eb_obj_window", "__eb_obj_unfixed");
        assert!(rewrite(&unresolved, window).contains(&add));
        for read in [
            format!("ld (OUTPUT+2),{pair}"),
            "push af\npop bc\nld (OUTPUT+2),bc".into(),
        ] {
            let observed = source.replace("ret\n", &format!("{read}\nret\n"));
            assert!(rewrite(&observed, window).contains(&add));
        }
    }
}

#[test]
fn zero_branch_reuses_the_accumulator_and_all_flags_only_on_proven_edges() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let mut config = options(true);
    config.flag_reuse = true;
    let rewrite =
        |source: &str| machine::clean_with_options(source, &slots, &BTreeSet::new(), &config);
    let source = "ld a,(INPUT)\nor a\njr z,__eb_label_clear\ninc a\njr __eb_label_done\n\
                  __eb_label_clear:\nxor a\n__eb_label_done:\npush af\npop hl\nld (OUTPUT),hl\nret\n";
    let code = rewrite(source);
    assert!(!code.contains("xor a"), "{code}");
    let (mut raw, before) = fixture.assemble("raw", source, &slots);
    let (mut fast, after) = fixture.assemble("fast", &code, &slots);
    assert!(after < before);
    for input in 0..=255 {
        run(&mut raw, 0x4000, &[input]);
        run(&mut fast, 0x4000, &[input]);
        equal(&raw, &fast);
    }
    for guard in [
        source.replacen("or a", "cp 1", 1),
        source.replacen("or a", "jr c,__eb_label_clear\nor a", 1),
        source.replacen("or a", "or a\njp z,__eb_label_clear+1\nor a", 1),
        source.replacen("or a", "ld de,__eb_label_clear\nld (OUTPUT+2),de\nor a", 1),
        source.replace("jr __eb_label_done", "jr nz,__eb_label_done"),
    ] {
        let code = rewrite(&guard);
        assert!(code.contains("xor a"), "{code}");
    }
}

#[test]
fn interval_checks_respect_block_entries_and_the_return_abi() {
    let slots = Slots::new();
    let probe = "ld a,(INPUT)\ncp 17\nret c\n__eb_label_upper:\ncp 29\nret nc\n\
                 ld a,1\nld (OUTPUT),a\nret\n";
    let code = optimized(probe, &slots, true);
    assert!(
        code.contains("sub 17\n") && code.contains("cp 12\n"),
        "{code}"
    );
    let mut returns_a = options(true);
    returns_a.return_registers.insert("a".to_owned());
    let returned = machine::clean_with_options(probe, &slots, &BTreeSet::new(), &returns_a);
    assert!(!returned.contains("sub 17\n"), "{returned}");
    let two_entries = format!("ld a,(INPUT+1)\nor a\njr nz,__eb_label_upper\n{probe}");
    let code = optimized(&two_entries, &slots, true);
    assert!(!code.contains("sub 17\n"), "{code}");
}

const BYTE_DISTANCE: &str = "ld hl,(INPUT)
    ld a,l
    ld c,h
    cp h
    jr nc,__eb_label_ordered
    ld c,a
    ld a,h
    jr __eb_label_join
__eb_label_ordered:
__eb_label_join:
    sub c
    ld (OUTPUT),a
    ret
";

fn fold_distance(source: &str) -> String {
    let mut opts = options(true);
    opts.branch_fusion = true;
    machine::finish_transfers(source, &Slots::new(), &BTreeSet::new(), &opts)
        .unwrap_or_else(|| source.to_owned())
}

#[test]
fn unsigned_distance_matches_every_byte_pair_including_wrapped_differences() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let code = fold_distance(BYTE_DISTANCE);
    assert!(code.contains("sub h\n") && code.contains("neg\n"), "{code}");
    let (mut raw, before) = fixture.assemble("distance-raw", BYTE_DISTANCE, &slots);
    let (mut folded, after) = fixture.assemble("distance-opt", &code, &slots);
    assert_eq!(before - after, 4);
    for pair in 0..=u16::MAX {
        let input = pair.to_le_bytes();
        for cpu in [&mut raw, &mut folded] {
            cpu.memory[0x9000..0x9002].copy_from_slice(&input);
            cpu.call(0x4000).unwrap();
            assert_eq!(cpu.memory[0x9010], input[0].abs_diff(input[1]));
        }
        equal(&raw, &folded);
        let saved = if input[0] < input[1] { 20 } else { 8 };
        assert_eq!(raw.cycles - folded.cycles, saved);
    }
}

#[test]
fn unsigned_distance_requires_a_private_join_dead_scratch_and_compatible_flags() {
    let folded = |source: &str| fold_distance(source).contains("neg\n");
    let split = BYTE_DISTANCE
        .replace(
            "    jr __eb_label_join",
            "    sub c\n    jr __eb_label_join",
        )
        .replace("__eb_label_join:\n    sub c", "    sub c\n__eb_label_join:");
    assert_eq!(fold_distance(&split), fold_distance(BYTE_DISTANCE));
    let simple = BYTE_DISTANCE
        .replace("    jr __eb_label_join\n", "")
        .replace("__eb_label_join:\n", "");
    assert!(folded(&simple));
    for flag in ["z", "m"] {
        assert!(folded(&simple.replace(
            "ld (OUTPUT),a",
            &format!("ret {flag}\nld (OUTPUT),a")
        )));
    }
    for observer in [
        "ret c",
        "ret pe",
        "daa",
        "push af\npop de\nld (OUTPUT+2),de",
        "ld (OUTPUT+2),bc",
    ] {
        let source = BYTE_DISTANCE.replace("sub c", &format!("sub c\n{observer}"));
        assert!(!folded(&source), "{source}");
    }
    for source in [
        format!("jp z,__eb_label_ordered\n{BYTE_DISTANCE}"),
        format!("jp z,__eb_label_join\n{BYTE_DISTANCE}"),
        format!("{BYTE_DISTANCE}dw __eb_label_join+1\n"),
        format!("{BYTE_DISTANCE}jp (hl) ; cc8b targets: __eb_label_ordered\n"),
        BYTE_DISTANCE.replace("jr nc,", "jr c,"),
        BYTE_DISTANCE.replace("ld a,h", "ld a,d"),
        BYTE_DISTANCE.replace("__eb_label_ordered", "external"),
    ] {
        assert!(!folded(&source), "{source}");
    }
}

#[test]
fn equality_can_compare_the_last_read_with_a_register() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let compare = "ld hl,INPUT\nld b,(hl)\nld a,(INPUT+1)\nld c,a\nld a,b\ncp c\n";
    let source = format!("{compare}ld a,0\njr nz,miss\ninc a\nmiss:\nld (OUTPUT),a\nret\n");
    let code = optimized(&source, &slots, true);
    assert!(code.contains("cp b\n"), "{code}");
    let (mut raw, before) = fixture.assemble("eq-raw", &source, &slots);
    let (mut result, after) = fixture.assemble("eq-opt", &code, &slots);
    assert!(after < before);
    for inputs in 0..=u16::MAX {
        let input = inputs.to_le_bytes();
        for cpu in [&mut raw, &mut result] {
            cpu.memory[0x9000..0x9002].copy_from_slice(&input);
            cpu.call(0x4000).unwrap();
            assert_eq!(cpu.memory[0x9010], u8::from(input[0] == input[1]));
        }
        equal(&raw, &result);
        assert!(result.cycles < raw.cycles);
    }
    for use_result in [
        "ret c",
        "push af\npop hl\nld (OUTPUT),hl",
        "ld (OUTPUT),a",
        "ld (OUTPUT),bc",
    ] {
        let source = format!("{compare}{use_result}\nret\n");
        let code = optimized(&source, &slots, true);
        assert!(!code.contains("cp b\n"), "{code}");
    }
}

const BYTE_INDEX: &str = "entry:
    ld a,(INPUT)
__eb_label_top:
    ld hl,0x90fe
    ld e,a
    ld d,0
    add hl,de
    ld a,(hl)
    or a
    jr z,__eb_label_step
    ld (OUTPUT+2),de
    ret
__eb_label_step:
    ld a,e
    inc a
    cp 7
    jr nz,__eb_label_top
    push af
    pop hl
    ld (OUTPUT),hl
    ret
";

fn carry_byte_index(source: &str) -> Option<String> {
    let mut opts = options(true);
    opts.address_retention = true;
    machine::finish_transfers(source, &Slots::new(), &BTreeSet::new(), &opts)
}

fn carry_stride(source: &str) -> Option<String> {
    let mut opts = options(true);
    opts.address_retention = true;
    opts.isolated_frame = true;
    machine::finish_transfers(source, &Slots::new(), &BTreeSet::new(), &opts)
}

const STRIDED_STORE: &str = "\
    ld a,(INPUT)
    ld b,a
    ld hl,255
__eb_label_loop:
    push hl
    ld de,ARRAY
    add hl,de
    xor a
    ld (hl),a
    pop hl
    ld e,4
    ld d,a
    add hl,de
    djnz __eb_label_loop
    ld (OUTPUT),a
    ret
";

#[test]
fn strided_stores_keep_every_write_in_order_including_a_zero_count() {
    let fixture = Fixture::new();
    let slots = Slots::from([("ARRAY".to_owned(), (0x9200, 1536))]);
    for (stride, start) in [(4, 255), (65532, 1024), (0, 1)] {
        let mut source = STRIDED_STORE.replace("hl,255", &format!("hl,{start}"));
        if stride != 4 {
            source = source.replace("ld e,4\n    ld d,a", &format!("ld de,{stride}"));
        }
        let code = carry_stride(&source).unwrap();
        assert!(
            code.contains("__eb_label_loop:\n    ld (hl),a\n    add hl,de\n    djnz"),
            "{code}"
        );
        let (mut raw, old) = fixture.assemble("stride-raw", &source, &slots);
        let (mut opt, new) = fixture.assemble("stride-opt", &code, &slots);
        assert!(new < old);
        for cpu in [&mut raw, &mut opt] {
            cpu.allow_memory(0x9200, 1536);
            cpu.trace(0x9200, 1536);
        }
        for count in 0..=255 {
            run(&mut raw, 0x4000, &[count]);
            run(&mut opt, 0x4000, &[count]);
            equal(&raw, &opt);
            assert!(opt.cycles < raw.cycles);
        }
    }
}

#[test]
fn strided_stores_require_a_single_entry_and_dead_exit_effects() {
    for changed in [
        STRIDED_STORE.replace("ld b,a", "ld b,a\n    jr z,__eb_label_loop"),
        STRIDED_STORE.replace("ld (OUTPUT),a", "ld (OUTPUT),hl"),
        STRIDED_STORE.replace("ld (OUTPUT),a", "ret c"),
        STRIDED_STORE.replace("ld (hl),a", "ld (hl),d"),
        STRIDED_STORE.replace("ld d,a", "ld d,h"),
        STRIDED_STORE.replace("ld e,4", "ld e,b"),
        STRIDED_STORE.replace("xor a", "inc a"),
        STRIDED_STORE.replace("pop hl", "pop de"),
        STRIDED_STORE.replace("push hl", "call handler\n    push hl"),
    ] {
        assert!(carry_stride(&changed).is_none(), "{changed}");
    }
}

#[test]
fn widened_indices_survive_wrap_and_short_circuit_exits() {
    let fixture = Fixture::new();
    for (pair, lo, hi) in [("de", "e", "d"), ("bc", "c", "b")] {
        for step in ["inc", "dec"] {
            let source = BYTE_INDEX
                .replace("ld e,a", &format!("ld {lo},a"))
                .replace("ld d,0", &format!("ld {hi},0"))
                .replace("ld a,e", &format!("ld a,{lo}"))
                .replace(",de", &format!(",{pair}"))
                .replace("inc a", &format!("{step} a"));
            let code = carry_byte_index(&source).unwrap();
            assert!(code.contains(&format!("{step} {lo}\n")), "{code}");
            let (mut raw, old) = fixture.assemble("index-raw", &source, &Slots::new());
            let (mut opt, new) = fixture.assemble("index-opt", &code, &Slots::new());
            assert_eq!(old, new);
            for cpu in [&mut raw, &mut opt] {
                cpu.allow_memory(0x90fe, 256);
                cpu.trace(0x90fe, 256);
            }
            for start in 0..=255 {
                for hit in [None, Some(0), Some(255), Some(7)] {
                    for cpu in [&mut raw, &mut opt] {
                        cpu.memory[0x90fe..0x91fe].fill(0);
                        if let Some(pos) = hit {
                            cpu.memory[0x90fe + pos] = 1;
                        }
                        run(cpu, 0x4000, &[start]);
                    }
                    equal(&raw, &opt);
                    let reads = raw
                        .accesses
                        .iter()
                        .filter(|a| {
                            matches!(
                                a,
                                z80_support::Access::Read {
                                    address: 0x90fe..=0x91fd,
                                    ..
                                }
                            )
                        })
                        .count();
                    assert_eq!(raw.cycles - opt.cycles, 11 * (reads as u64 - 1));
                }
            }
        }
    }
}

#[test]
fn widened_indices_require_a_closed_loop_and_a_dead_exit_byte() {
    for source in [
        BYTE_INDEX.replace("push af", "ld (OUTPUT+4),de\npush af"),
        BYTE_INDEX.replace("or a", "inc d\nor a"),
        BYTE_INDEX.replace("or a", "call other\nor a"),
        BYTE_INDEX.replace("entry:", "entry:\njp z,__eb_label_step"),
        BYTE_INDEX.replace("entry:", "entry:\nld hl,__eb_label_top"),
        BYTE_INDEX.replace("or a", "jp c,__eb_label_top\nor a"),
        BYTE_INDEX.replace("cp 7", "cp e"),
    ] {
        assert!(carry_byte_index(&source).is_none(), "{source}");
    }
}

#[test]
fn a_hot_predicate_can_keep_its_byte_return_for_another_caller() {
    // The scan only needs a branch. The last call stores the returned
    // byte. Check the ordered reads on both exits of the short circuit.
    let source = "__eb_fn_scan:
    ld hl,INPUT
    ld b,2
    ld c,0
__eb_label_loop:
    call __eb_fn_lookup
    or a
    jr z,__eb_label_skip
    inc c
__eb_label_skip:
    xor a
    ld a,c
    ld (OUTPUT),a
    djnz __eb_label_loop
    call __eb_fn_lookup
    ld (OUTPUT+1),a
    ret
__eb_fn_lookup:
    ld a,(hl)
    cp 7
    ld a,0
    ret c
    ld a,(INPUT+1)
    cp 193
    ld a,0
    rla
    ret\n";
    let private = BTreeSet::from(["lookup"]);
    let select = |code: &str| machine::private_bytes(code, &private, |name| name == "lookup");
    assert!(machine::private_bytes(source, &private, |_| false).is_none());
    for invalid in [
        source.replace("inc c", "ld c,a"),
        source.replace("inc c", "adc a,c"),
        source.replace(
            "call __eb_fn_lookup\n    ld (OUTPUT+1)",
            "call nz,__eb_fn_lookup\n    ld (OUTPUT+1)",
        ),
        format!("{source}    dw __eb_fn_lookup\n"),
        source.replace(
            "ld a,(hl)",
            &format!("{}ld a,(hl)", "ld a,(hl)\n    ".repeat(32)),
        ),
    ] {
        assert!(select(&invalid).is_none(), "{invalid}");
    }
    // A second eligible branch outside the loop cannot justify a
    // second copy. It still calls the original predicate.
    let mixed = source.replace(
        "    ld b,2",
        "    call __eb_fn_lookup\n    or a\n    jr nz,__eb_label_start\n    inc c\n__eb_label_start:\n    xor a\n    ld b,2",
    );
    let one = select(&mixed).unwrap();
    let (outside, scan) = one.split_once("__eb_label_loop:").unwrap();
    assert!(outside.contains("call __eb_fn_lookup"));
    assert_eq!(scan.matches("call __eb_fn_lookup").count(), 1);

    let selected = select(source).unwrap();
    assert_eq!(
        selected.matches("call __eb_fn_lookup").count(),
        1,
        "{selected}"
    );
    assert!(selected.contains("__eb_fn_lookup:"));
    let fixture = Fixture::new();
    let (mut old, before) = fixture.assemble("all-calls", source, &Slots::new());
    let (mut new, after) = fixture.assemble("mixed", &selected, &Slots::new());
    assert!(after <= before + 2 * 31 / 4);
    for a in 0..=u8::MAX {
        for b in 0..=u8::MAX {
            run(&mut old, 0x4000, &[a, b]);
            run(&mut new, 0x4000, &[a, b]);
            equal(&old, &new);
            let hit = u8::from(a >= 7 && b < 193);
            assert_eq!(&new.memory[0x9010..0x9012], &[hit * 2, hit]);
            assert!(new.cycles < old.cycles);
        }
    }
}
