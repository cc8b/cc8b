//! Raw machine regressions for explicit indirect-dispatch CFG metadata.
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
                "z80-switch-review-{}-{}",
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

fn options(_enabled: bool) -> machine::MachineOptions {
    machine::MachineOptions {
        cfg_registers: true,
        instruction_combine: true,
        address_retention: true,
        spill_promotion: true,
        spill_webs: true,
        indexed_addressing: true,
        indexed_trials: true,
        word_promotion: true,
        branch_fusion: true,
        memory_updates: true,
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
    let baseline = machine::clean(source, slots, pinned);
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
fn all_indirect_targets_retain_live_private_aliases_registers_and_flags() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 1), ("alias", 0x1000, 1)]);
    let source="entry:\nld a,(INPUT)\nld (temp),a\nld a,(INPUT+1)\nld b,a\nld hl,left\nld a,(INPUT+2)\nor a\njr z,dispatch\nld hl,right\ndispatch:\nld a,(INPUT+3)\nscf\njp (hl) ; cc8b targets: left,right\nunreachable:\nxor a\nld (temp),a\nld b,a\nret\nleft:\npush af\npop de\nld (OUTPUT+4),de\nld a,(temp)\nadc a,b\nld (OUTPUT),a\npush af\npop de\nld (OUTPUT+1),de\nret\nright:\npush af\npop de\nld (OUTPUT+4),de\nld a,(alias)\nsbc a,b\nld (OUTPUT),a\npush af\npop de\nld (OUTPUT+1),de\nret\n";
    let candidate = compare(
        &fixture,
        "targets-live",
        source,
        &slots,
        &BTreeSet::new(),
        false,
        (0..=255u8).flat_map(|a| {
            [0, 1, 255]
                .into_iter()
                .flat_map(move |b| [0, 1].into_iter().map(move |path| vec![a, b, path, a ^ 91]))
        }),
    );
    assert!(
        candidate.contains("cc8b targets: left,right"),
        "{candidate}"
    );
    let again = machine::clean_with_options(&candidate, &slots, &BTreeSet::new(), &options(true));
    let (mut once, _) = fixture.assemble("targets-once", &candidate, &slots);
    let (mut twice, _) = fixture.assemble("targets-twice", &again, &slots);
    for a in 0..=255u8 {
        for path in [0, 1] {
            let input = [a, !a, path, a ^ 91];
            run(&mut once, &input);
            run(&mut twice, &input);
            equal(&once, &twice);
        }
    }
}

#[test]
fn indirect_backedges_join_new_spill_definitions_and_have_no_fallthrough() {
    let fixture = Fixture::new();
    let slots = slots(&[("temp", 0x1000, 1)]);
    let source="entry:\nld a,(INPUT)\nld (temp),a\nld a,(INPUT+1)\nld b,a\ndispatch:\nld hl,done\nld a,b\nor a\njr z,go\nld hl,step\ngo:\njp (hl) ; cc8b targets: step,done\nunreachable:\nxor a\nld (temp),a\nld b,a\nret\nstep:\nld a,(temp)\nadd a,13\nld (temp),a\ndec b\njp dispatch\ndone:\nld a,(temp)\nld (OUTPUT),a\nret\n";
    compare(
        &fixture,
        "indirect-loop",
        source,
        &slots,
        &BTreeSet::new(),
        false,
        (0..=255u8).flat_map(|a| {
            [0, 1, 2, 17, 255]
                .into_iter()
                .map(move |count| vec![a, count])
        }),
    );
}

#[test]
fn unknown_missing_or_empty_dispatch_annotations_disable_every_cleanup() {
    let slots = slots(&[("temp", 0x1000, 1)]);
    for jump in [
        "jp (hl)",
        "jp (hl) ; arbitrary comment",
        "jp (hl) ; cc8b targets: target,missing",
        "jp (hl) ; cc8b targets: ",
        "jp (ix)",
        "jp (iy)",
    ] {
        let source=format!("entry:\nld a,(INPUT)\nld (temp),a\nld hl,target\n{jump}\nunreachable:\nxor a\nld (temp),a\nret\ntarget:\nld a,(temp)\nld (OUTPUT),a\nret\n");
        assert_eq!(
            machine::clean(&source, &slots, &BTreeSet::new()),
            source,
            "legacy {jump}"
        );
        assert_eq!(
            machine::clean_with_options(&source, &slots, &BTreeSet::new(), &options(true)),
            source,
            "full {jump}"
        );
    }
}
