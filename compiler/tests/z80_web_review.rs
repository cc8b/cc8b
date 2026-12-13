//! Independent review of spill-web reaching definitions and ABI boundaries.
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
                "z80-web-review-{}-{}",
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
        indexed_addressing: true,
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
fn indexed_word_read_blocks_byte_promotion_of_both_physical_cells() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 2), ("alias", 0x1000, 1)]);
    let source = "entry:\nld a,(INPUT)\nld (temp),a\nld a,(INPUT+1)\nld (temp+1),a\nld ix,(temp)\nld a,(INPUT+2)\nld c,a\nld a,(alias)\nadd a,c\nld (OUTPUT),a\nld a,(ix+0)\nld (OUTPUT+1),a\nret\n";
    compare(
        &fixture,
        "indexed-word",
        source,
        &slots,
        &BTreeSet::new(),
        false,
        (0..=255u8).map(|a| vec![0x30 + (a & 15), 0x90, a]),
    );
}

#[test]
fn transitive_diamond_definitions_share_one_allocation() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 1), ("alias", 0x1000, 1)]);
    let source = "entry:\nld a,(INPUT)\nor a\njr z,left\nld a,(INPUT+1)\nld (temp),a\njr first\nleft:\nld a,(INPUT+2)\nld (alias),a\nfirst:\nld a,(temp)\nld (OUTPUT),a\nld a,(INPUT+3)\nor a\njr z,second\nld a,(INPUT+4)\nld (temp),a\nsecond:\nld a,(alias)\nld (OUTPUT+1),a\nld a,(INPUT+5)\nld (temp),a\ncall clobber\nld a,(temp)\nld (OUTPUT+2),a\nret\nclobber:\nld bc,4660\nld de,22136\nld hl,39612\nret\n";
    compare(
        &fixture,
        "transitive-diamond",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=255u8).flat_map(|a| {
            [0, 1].into_iter().flat_map(move |first| {
                [0, 1]
                    .into_iter()
                    .map(move |second| vec![first, a, !a, second, a.wrapping_add(7), a ^ 91])
            })
        }),
    );
}

#[test]
fn indirect_entry_and_calls_cannot_join_uninitialized_and_fresh_webs() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 1)]);
    let source = "entry:\nld a,(INPUT)\nor a\njr z,read\nld a,(INPUT+1)\nld (temp),a\nread:\nld a,(temp)\nld (OUTPUT),a\nld a,(INPUT+2)\nld (temp),a\nld a,(INPUT+3)\nld c,a\nld a,(temp)\nadd a,c\nld (OUTPUT+1),a\ncall clobber\nld a,(INPUT+4)\nld (temp),a\nld a,(INPUT+5)\nld b,a\nld a,(temp)\nadd a,b\nld (OUTPUT+2),a\nret\nclobber:\nld bc,4660\nld de,22136\nld hl,39612\nret\n";
    compare(
        &fixture,
        "unknown-entry-call",
        source,
        &slots,
        &BTreeSet::new(),
        true,
        (0..=255u8).flat_map(|a| {
            [0, 1].into_iter().map(move |condition| {
                vec![
                    condition,
                    a,
                    !a,
                    a.wrapping_mul(3),
                    a ^ 91,
                    a.wrapping_add(15),
                ]
            })
        }),
    );
}
