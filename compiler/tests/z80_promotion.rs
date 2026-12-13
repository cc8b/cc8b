//! Native differential tests for private-byte hardware register allocation.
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
                "z80-promotion-{}-{}",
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
        spill_promotion: enabled,
        isolated_frame: true,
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
fn diamond_selected_byte_stays_in_a_register() {
    let fixture = Fixture::new();
    let slots = slots(&[("choice", 0x1000, 1), ("snapshot", 0x1001, 1)]);
    let source = "entry:\nld a,(INPUT)\ncp 200\njr c,two\nld a,16\nld (choice),a\njr join\ntwo:\ncp 150\njr c,three\nld a,8\nld (choice),a\njr join\nthree:\ncp 100\njr c,four\nld a,4\nld (choice),a\njr join\nfour:\ncp 50\njr c,five\nld a,2\nld (choice),a\njr join\nfive:\nld a,1\nld (choice),a\njoin:\nld a,(INPUT+1)\nand 224\nld (snapshot),a\nld a,(choice)\nld c,a\nld a,(snapshot)\nor c\nld (OUTPUT),a\npush af\npop de\nld (OUTPUT+2),de\nret\n";
    let code = compare(
        &fixture,
        "meter",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=255u8).flat_map(|sample| (0..=255u8).map(move |command| vec![sample, command])),
    );
    assert!(!code.contains("(choice)"), "{code}");
    // Independent hand allocation uses B for the selected mask and never
    // publishes a compiler-local object to RAM.
    let hand = source
        .replace("ld (choice),a", "ld b,a")
        .replace("ld a,(choice)", "ld a,b");
    let (mut original, _) = fixture.assemble("meter-original", source, &slots);
    let (mut manual, _) = fixture.assemble("meter-hand", &hand, &slots);
    for sample in 0..=255u8 {
        for command in [0, 31, 32, 127, 224, 255] {
            run(&mut original, &[sample, command]);
            run(&mut manual, &[sample, command]);
            equal(&original, &manual);
        }
    }
}

#[test]
fn physical_aliases_loop_reexecution_and_overlapping_lifetimes_preserve_values() {
    let fixture = Fixture::new();
    let slots = slots(&[
        ("sum", 0x1000, 1),
        ("alias", 0x1000, 1),
        ("saved", 0x1001, 1),
    ]);
    let source = "entry:\nld a,(INPUT)\nld (sum),a\nld a,(INPUT+1)\nld b,a\nloop:\nld a,(alias)\nld (saved),a\nld a,(INPUT+2)\nld c,a\nld a,(sum)\nadd a,c\nld (alias),a\nld a,(saved)\nxor 91\nld (OUTPUT),a\ndjnz loop\nld a,(sum)\nld (OUTPUT+1),a\nret\n";
    compare(
        &fixture,
        "loop-alias",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=255u8).flat_map(|v| {
            [1, 2, 17, 0]
                .into_iter()
                .map(move |count| vec![v, count, v.wrapping_add(73)])
        }),
    );
}

#[test]
fn pair_accesses_and_taken_addresses_block_byte_promotion() {
    let fixture = Fixture::new();
    let slots = slots(&[
        ("word", 0x1000, 2),
        ("low_byte", 0x1000, 1),
        ("high_byte", 0x1001, 1),
    ]);
    let source = "entry:\nld hl,(INPUT)\nld (word),hl\nld a,(INPUT+2)\nld (high_byte),a\nld de,(word)\nld (OUTPUT),de\nld hl,word\ninc (hl)\nld a,(low_byte)\nld (OUTPUT+2),a\nret\n";
    compare(
        &fixture,
        "pair-alias",
        source,
        &slots,
        &BTreeSet::new(),
        false,
        (0..=255u8).map(|v| vec![v, !v, v.wrapping_mul(3)]),
    );
    let pinned = BTreeSet::from(["low_byte".into()]);
    let byte_source = "entry:\nld a,(INPUT)\nld (low_byte),a\nld a,(INPUT+1)\nld c,a\nld a,(low_byte)\nadd a,c\nld (OUTPUT),a\nret\n";
    let no = machine::clean_with_options(byte_source, &slots, &pinned, &options(false));
    let yes = machine::clean_with_options(byte_source, &slots, &pinned, &options(true));
    assert_eq!(no, yes);
}

#[test]
fn calls_register_pressure_and_undefined_entry_storage_are_not_promoted() {
    let fixture = Fixture::new();
    let slots = slots(&[("snapshot", 0x1000, 1)]);
    let call = "entry:\nld a,(INPUT)\nld (snapshot),a\ncall clobber\nld a,(snapshot)\nld (OUTPUT),a\nret\nclobber:\nld bc,4660\nld de,22136\nld hl,39612\nld a,123\nret\n";
    let code = compare(
        &fixture,
        "call-clobber",
        call,
        &slots,
        &BTreeSet::new(),
        false,
        (0..=255u8).map(|v| vec![v]),
    );
    assert!(code.contains("(snapshot)"));
    let pressure = "entry:\nld bc,(INPUT)\nld de,(INPUT+2)\nld hl,(INPUT+4)\nld a,(INPUT+6)\nld (snapshot),a\nxor 91\nld (OUTPUT+6),a\nld a,(snapshot)\nld (OUTPUT+7),a\nld (OUTPUT),bc\nld (OUTPUT+2),de\nld (OUTPUT+4),hl\nret\n";
    compare(
        &fixture,
        "pressure",
        pressure,
        &slots,
        &BTreeSet::new(),
        false,
        (0..=255u8).map(|v| vec![v, !v, v.wrapping_add(1), 19, 83, 167, v]),
    );
    let entry = "entry:\nld a,(INPUT)\nor a\njr z,read\nld a,19\nld (snapshot),a\nread:\nld a,(snapshot)\nld (OUTPUT),a\nret\n";
    compare(
        &fixture,
        "entry-memory",
        entry,
        &slots,
        &BTreeSet::new(),
        false,
        (0..=255u8).map(|v| vec![v]),
    );
}

#[test]
fn unknown_writes_and_unproven_frames_retain_memory_semantics() {
    let slots = slots(&[("snapshot", 0x1000, 1)]);
    let source = "entry:\nld a,(INPUT)\nld (snapshot),a\nld hl,4096\nld a,23\nld (hl),a\nld a,(snapshot)\nld (OUTPUT),a\nret\n";
    let mut control = options(false);
    control.isolated_frame = false;
    let mut promoted = control.clone();
    promoted.spill_promotion = true;
    assert_eq!(
        machine::clean_with_options(source, &slots, &BTreeSet::new(), &control),
        machine::clean_with_options(source, &slots, &BTreeSet::new(), &promoted)
    );
}

fn compare_abi(
    fixture: &Fixture,
    name: &str,
    source: &str,
    tail: &str,
    abi: machine::MachineOptions,
    returns: &[&str],
) -> String {
    let slots = slots(&[("snapshot", 0x1000, 1)]);
    let mut control = abi.clone();
    control.spill_promotion = false;
    let baseline = machine::clean_with_options(source, &slots, &BTreeSet::new(), &control);
    let candidate = machine::clean_with_options(source, &slots, &BTreeSet::new(), &abi);
    // The external tail target is appended only after optimizing the caller.
    // Otherwise it would become a local CFG label instead of an ABI boundary.
    let (mut raw, _) = fixture.assemble(&format!("{name}-raw"), &format!("{source}{tail}"), &slots);
    let (mut old, before) =
        fixture.assemble(&format!("{name}-old"), &format!("{baseline}{tail}"), &slots);
    let (mut new, after) = fixture.assemble(
        &format!("{name}-new"),
        &format!("{candidate}{tail}"),
        &slots,
    );
    assert!(after <= before, "{name}: {before}->{after}");
    for value in 0..=255u8 {
        let input = [
            value,
            value.wrapping_mul(17),
            !value,
            value.wrapping_add(1),
            0x80,
            value ^ 0x59,
            value.wrapping_sub(1),
        ];
        for cpu in [&mut raw, &mut old, &mut new] {
            run(cpu, &input);
        }
        equal(&raw, &old);
        equal(&raw, &new);
        for &register in returns {
            let read = |cpu: &Cpu| match register {
                "a" => u32::from(cpu.a),
                "hl" => u32::from(cpu.hl()),
                "dehl" => u32::from(cpu.hl()) | (u32::from(cpu.de()) << 16),
                _ => panic!("unsupported reference result {register}"),
            };
            assert_eq!(read(&raw), read(&old), "{name} old {register} input{value}");
            assert_eq!(read(&raw), read(&new), "{name} new {register} input{value}");
        }
    }
    candidate
}

#[test]
fn declared_word_and_dword_return_registers_remain_live_under_full_pressure() {
    let fixture = Fixture::new();
    let source = "entry:\nld hl,(INPUT)\nld de,(INPUT+2)\nld bc,(INPUT+4)\nld a,(INPUT+6)\nld (snapshot),a\nxor 91\nld (OUTPUT),a\nld a,(snapshot)\nld (OUTPUT+1),a\nld (OUTPUT+2),de\nld (OUTPUT+4),bc\nret\n";
    for result in ["hl", "dehl"] {
        let mut abi = options(true);
        abi.return_registers.insert(result.into());
        let code = compare_abi(
            &fixture,
            &format!("return-{result}"),
            source,
            "",
            abi,
            &[result],
        );
        assert!(
            code.contains("(snapshot)"),
            "return registers must not be borrowed: {code}"
        );
    }
}

#[test]
fn external_tail_jump_argument_metadata_protects_byte_word_and_dword_inputs() {
    let fixture = Fixture::new();
    for (argument, protected, tail) in [
        ("c", "c", "callee_external:\nld a,c\nld (OUTPUT+2),a\nret\n"),
        ("hl", "hl", "callee_external:\nld (OUTPUT+2),hl\nret\n"),
        (
            "dehl",
            "dehl",
            "callee_external:\nld (OUTPUT+2),hl\nld (OUTPUT+4),de\nret\n",
        ),
    ] {
        let mut source = String::from("entry:\nld bc,(INPUT+1)\nld de,(INPUT+3)\nld hl,(INPUT+5)\nld a,(INPUT)\nld (snapshot),a\n");
        // Every nonargument register is independently modified and observed
        // while the private byte is live. Only ABI argument registers would
        // otherwise appear available for an incorrect allocation.
        for (index, register) in ['b', 'c', 'd', 'e', 'h', 'l'].into_iter().enumerate() {
            if !protected.contains(register) {
                source.push_str(&format!(
                    "inc {register}\nld a,{register}\nld (OUTPUT+{}),a\n",
                    8 + index
                ));
            }
        }
        source.push_str("ld a,(snapshot)\nld (OUTPUT+1),a\njp callee_external\n");
        let mut abi = options(true);
        abi.calls.insert(
            "callee_external".into(),
            machine::CallAbi {
                argument_registers: BTreeSet::from([argument.into()]),
            },
        );
        let code = compare_abi(
            &fixture,
            &format!("tail-{argument}"),
            &source,
            tail,
            abi,
            &[],
        );
        assert!(
            code.contains("(snapshot)"),
            "tail arguments must remain live: {code}"
        );
    }
}

#[test]
fn partial_pair_updates_exchange_and_block_copy_interfere_with_promoted_bytes() {
    let fixture = Fixture::new();
    let slots = slots(&[("snapshot", 0x1000, 1)]);
    for (name, operation) in [
        ("inc-pair", "inc hl\n"),
        ("dec-pair", "dec hl\n"),
        ("inc-high", "inc h\n"),
        ("dec-low", "dec l\n"),
        ("exchange", "ex de,hl\n"),
        ("block-copy", "ld hl,INPUT\nld de,OUTPUT+8\nld bc,3\nldir\n"),
    ] {
        let source = format!("entry:\nld bc,(INPUT+1)\nld de,(INPUT+3)\nld hl,(INPUT+5)\nld a,(INPUT)\nld (snapshot),a\nxor 91\nld (OUTPUT),a\n{operation}ld a,(snapshot)\nld (OUTPUT+1),a\nld (OUTPUT+2),bc\nld (OUTPUT+4),de\nld (OUTPUT+6),hl\npush af\npop de\nld (OUTPUT+12),de\nret\n");
        compare(
            &fixture,
            name,
            &source,
            &slots,
            &BTreeSet::new(),
            false,
            (0..=255u8).map(|v| vec![v, !v, v.wrapping_add(1), 0xff, v, v.wrapping_sub(1), v]),
        );
    }
    // H can stay live independently while L is genuinely spare. This positive
    // control prevents treating every partial register use as a whole pair.
    let source = "entry:\nld bc,(INPUT+1)\nld de,(INPUT+3)\nld a,(INPUT+5)\nld h,a\nld a,(INPUT)\nld (snapshot),a\nld a,(INPUT+6)\nld (OUTPUT+6),a\nld a,(snapshot)\nld (OUTPUT),a\nld a,h\nld (OUTPUT+1),a\nld (OUTPUT+2),bc\nld (OUTPUT+4),de\nret\n";
    let code = compare(
        &fixture,
        "spare-low-byte",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=255u8).map(|v| vec![v, !v, 19, v.wrapping_mul(3), 17, v.wrapping_add(1), 83]),
    );
    assert!(!code.contains("(snapshot)"), "{code}");
}
