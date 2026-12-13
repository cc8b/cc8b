//! Measured two-access IX windows versus unchanged HL code and hand assembly.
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

fn slots() -> BTreeMap<String, (usize, usize)> {
    BTreeMap::from([("base".into(), (0x1000, 2))])
}
fn clean(source: &str, mode: u8) -> String {
    machine::clean_with_options(
        source,
        &slots(),
        &BTreeSet::new(),
        &machine::MachineOptions {
            cfg_registers: true,
            instruction_combine: true,
            address_retention: true,
            memory_updates: true,
            branch_fusion: true,
            isolated_frame: true,
            indexed_addressing: mode != 0,
            indexed_trials: mode == 2,
            ..Default::default()
        },
    )
}
fn assemble(source: &str) -> (Cpu, usize) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "z80-indexed-trials-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("code.asm");
    fs::write(
        &path,
        format!("base EQU 0x1000\nOUTPUT EQU 0x9400\nCHOICE EQU 0x9000\nORG 0x4000\n{source}"),
    )
    .unwrap();
    let bin = path.with_extension("bin");
    let result = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
        .arg("--bin")
        .arg(&path)
        .arg(&bin)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}: {}",
        path.display(),
        String::from_utf8_lossy(&result.stderr)
    );
    let image = fs::read(&bin).unwrap();
    let size = image.len();
    let mut cpu = Cpu::new(&image, 0x4000);
    cpu.allow_memory(0, 0x2000);
    cpu.allow_memory(0x9000, 0x800);
    cpu.trace(0, 0x100);
    cpu.trace(0x9000, 0x800);
    (cpu, size)
}
fn init(cpu: &mut Cpu, pointer: u16, seed: u8, choice: u8) {
    for i in 0..0x100 {
        cpu.memory[i] = (i as u8).wrapping_mul(7).wrapping_add(seed);
    }
    for i in 0..0x800 {
        cpu.memory[0x9000 + i] = (i as u8)
            .wrapping_mul(13)
            .wrapping_add(seed)
            .wrapping_add((i >> 8) as u8);
    }
    cpu.memory[0x1000..0x1002].copy_from_slice(&pointer.to_le_bytes());
    cpu.memory[0x9000] = choice;
}
fn check(source: &str, hand: Option<&str>) -> (usize, usize, usize, String) {
    let variants = [clean(source, 0), clean(source, 1), clean(source, 2)];
    assert_eq!(
        variants[2],
        clean(source, 2),
        "search must be deterministic"
    );
    let mut native: Vec<_> = variants.iter().map(|s| assemble(s)).collect();
    let sizes = [native[0].1, native[1].1, native[2].1];
    assert!(sizes[2] <= sizes[1] && sizes[2] <= sizes[0]);
    if let Some(hand) = hand {
        native.push(assemble(hand));
    }
    for pointer in [0x9100u16, 0x91f0, 0xffd0] {
        for seed in 0..=255u8 {
            for choice in [0, 1] {
                for (cpu, _) in &mut native {
                    init(cpu, pointer, seed, choice);
                    cpu.call(0x4000).unwrap();
                }
                for (cpu, _) in &native[1..] {
                    assert_eq!(
                        &cpu.memory[0x9400..0x9420],
                        &native[0].0.memory[0x9400..0x9420],
                        "pointer{pointer:04x},seed{seed},choice{choice}"
                    );
                    assert_eq!(cpu.accesses, native[0].0.accesses, "public bus order");
                }
            }
        }
    }
    (sizes[0], sizes[1], sizes[2], variants[2].clone())
}
fn distant(first: usize) -> String {
    format!("ld hl,(base)\nld de,47\nadd hl,de\nld a,(hl)\nld (OUTPUT+{first}),a\nld hl,(base)\nld de,99\nadd hl,de\nld a,(hl)\nld (OUTPUT+{}),a\n",first+1)
}

#[test]
fn two_distant_fields_match_a_handwritten_index_kernel() {
    let source = format!("entry:\n{}ret\n", distant(0));
    let hand =
        "entry:\nld ix,(base)\nld a,(ix+47)\nld (OUTPUT),a\nld a,(ix+99)\nld (OUTPUT+1),a\nret\n";
    let (plain, legacy, trials, text) = check(&source, Some(hand));
    assert_eq!(plain, legacy);
    assert!(trials < legacy, "{text}");
    assert_eq!(trials, assemble(hand).1, "same-ABI handwritten code size");
    assert!(text.contains("ld ix,"));
    eprintln!("two fields: HL{plain}B / legacy{legacy}B / measured IX{trials}B");
}

#[test]
fn sequential_walk_is_rejected_even_beside_a_profitable_window() {
    let sequential = "ld hl,(base)\nld a,(hl)\nld (OUTPUT),a\ninc hl\nld a,(hl)\nld (OUTPUT+1),a\n";
    let (_, legacy, trials, text) = check(&format!("entry:\n{sequential}ret\n"), None);
    assert_eq!(trials, legacy);
    assert!(!text.contains("ld ix,"));
    let source = format!(
        "entry:\n{sequential}call fence\ngood:\n{}ret\nfence:\nret\n",
        distant(2)
    );
    let (_, legacy, trials, text) = check(&source, None);
    assert!(trials < legacy);
    assert_eq!(text.matches("ld ix,").count(), 1, "{text}");
}

#[test]
fn address_carry_and_full_af_observations_remain_live() {
    let source=format!("entry:\n{}push af\npop bc\nld a,c\nld (OUTPUT+3),a\nld a,0\nadc a,0\nld (OUTPUT+2),a\nret\n",distant(0));
    let _ = check(&source, None);
}

#[test]
fn capture_slots_redefined_by_either_byte_use_their_current_pointer() {
    for write in [
        "ld a,64\nld (4096),a\n",
        "ld a,146\nld (4097),a\n",
        "ld hl,0x9240\nld (base),hl\n",
    ] {
        let source = format!("entry:\n{}{write}{}ret\n", distant(0), distant(2));
        let _ = check(&source, None);
    }
}

#[test]
fn existing_index_windows_and_relative_branch_boundaries_are_preserved() {
    for filler in [95, 100, 103] {
        let source = format!(
            "entry:\nld a,(CHOICE)\nor a\njr z,done\n{}{}done:\nret\n",
            distant(0),
            "nop\n".repeat(filler)
        );
        let _ = check(&source, None);
    }
    let source =
        "entry:\nld ix,(base)\nld a,(ix+47)\nld (OUTPUT),a\nld a,(ix+99)\nld (OUTPUT+1),a\nret\n";
    let (_, legacy, trials, _) = check(source, None);
    assert_eq!(trials, legacy);
}
