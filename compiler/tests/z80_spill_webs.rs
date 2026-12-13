//! Independent spill lifetimes may use different hardware registers.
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
                "z80-spill-webs-{}-{}",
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
        spill_webs: enabled,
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
fn independent_lifetimes_in_one_physical_byte_can_use_different_registers() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 1), ("alias", 0x1000, 1)]);
    let source = "entry:\nld de,(INPUT+4)\nld hl,(INPUT+6)\nld a,(INPUT+8)\nld c,a\nld a,(INPUT)\nld (temp),a\nld a,(INPUT+1)\nadd a,c\nld (OUTPUT),a\nld a,(alias)\nxor 91\nld (OUTPUT+1),a\nld a,(INPUT+9)\nld b,a\nld a,(INPUT+2)\nld (alias),a\nld a,(INPUT+3)\nadd a,b\nld (OUTPUT+2),a\nld a,(temp)\nxor 61\nld (OUTPUT+3),a\nld (OUTPUT+4),de\nld (OUTPUT+6),hl\nret\n";
    let code = compare(
        &fixture,
        "different-registers",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=255u8).map(|a| {
            vec![
                a,
                !a,
                a.wrapping_add(1),
                a.wrapping_mul(73),
                0x91,
                0x73,
                a,
                !a,
            ]
        }),
    );
    assert!(
        !code.contains("(temp)") && !code.contains("(alias)"),
        "{code}"
    );
}

#[test]
fn one_call_crossing_web_does_not_pin_a_separate_short_lifetime() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 1)]);
    let source = "entry:\nld a,(INPUT)\nld (temp),a\ncall clobber\nld a,(temp)\nld (OUTPUT),a\nld a,(INPUT+1)\nld (temp),a\nld a,(INPUT+2)\nld c,a\nld a,(temp)\nadd a,c\nld (OUTPUT+1),a\nret\nclobber:\nld bc,4660\nld de,22136\nld hl,39612\nld a,123\nret\n";
    let code = compare(
        &fixture,
        "call-web",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=255u8).map(|a| vec![a, !a, a.wrapping_add(7)]),
    );
    assert_eq!(code.matches("(temp)").count(), 2, "{code}");
}

#[test]
fn loop_carried_definitions_join_their_web_and_reexecute_each_iteration() {
    let fixture = Fixture::new();
    let slots = slots(&[("sum", 0x1000, 1)]);
    let source = "entry:\nld a,(INPUT)\nld (sum),a\nld a,(INPUT+1)\nld b,a\nloop:\nld a,(sum)\nadd a,13\nld (sum),a\nld a,(INPUT+2)\nor a\njr z,join\nld a,(sum)\nxor 91\nld (sum),a\njoin:\ndjnz loop\nld a,(sum)\nld (OUTPUT),a\nld a,(INPUT+3)\nld (sum),a\ncall clobber\nld a,(sum)\nld (OUTPUT+1),a\nret\nclobber:\nld bc,4660\nld de,22136\nld hl,39612\nret\n";
    compare(
        &fixture,
        "loop-join",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=255u8).flat_map(|a| {
            [0, 1, 2, 17]
                .into_iter()
                .flat_map(move |n| [0, 1].into_iter().map(move |flag| vec![a, n, flag, !a]))
        }),
    );
}

#[test]
fn entry_memory_and_missing_definition_paths_remain_observable() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 1)]);
    let source = "entry:\nld a,(INPUT)\nor a\njr z,read\nld a,(INPUT+1)\nld (temp),a\nread:\nld a,(temp)\nld (OUTPUT),a\nld a,(INPUT+2)\nld (temp),a\nld a,(INPUT+3)\nld c,a\nld a,(temp)\nadd a,c\nld (OUTPUT+1),a\nret\n";
    let code = compare(
        &fixture,
        "entry-and-fresh",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=255u8).flat_map(|a| {
            [0, 1]
                .into_iter()
                .map(move |condition| vec![condition, a, !a, a.wrapping_add(39)])
        }),
    );
    assert!(code.contains("(temp)"));
}
