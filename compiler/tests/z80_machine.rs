//! Differential execution of the machine pass, independent of C lowering.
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
                "z80-machine-{}-{}",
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

#[test]
fn byte_pairs_match_raw_and_handwritten_across_carry_and_decimal_adjust() {
    let fixture = Fixture::new();
    let slots = slots(&[
        ("tmp0", 0x1000, 1),
        ("tmp1", 0x1001, 1),
        ("tmp2", 0x1002, 1),
    ]);
    let source="entry:\nld a,(INPUT)\nld (tmp0),a\nld a,(INPUT+1)\nld (tmp1),a\nld a,(tmp0)\nld c,a\nld a,(tmp1)\nadd a,c\nld (tmp2),a\nld a,(tmp2)\ndaa\nld (OUTPUT),a\nld a,(tmp2)\nld c,a\nld a,(tmp1)\nadc a,c\nld (OUTPUT+1),a\nret\n";
    let hand="entry:\nld a,(INPUT)\nld b,a\nld a,(INPUT+1)\nld c,a\nadd a,b\nld d,a\ndaa\nld (OUTPUT),a\nld a,c\nadc a,d\nld (OUTPUT+1),a\nret\n";
    let optimized = machine::clean(source, &slots, &BTreeSet::new());
    let (mut raw, raw_size) = fixture.assemble("raw", source, &slots);
    let (mut opt, opt_size) = fixture.assemble("opt", &optimized, &slots);
    let (mut hand, hand_size) = fixture.assemble("hand", hand, &slots);
    assert!(opt_size < raw_size, "{raw_size}->{opt_size}\n{optimized}");
    let mut raw_cycles = 0;
    let mut opt_cycles = 0;
    for a in 0..=255u8 {
        for b in 0..=255u8 {
            for cpu in [&mut raw, &mut opt, &mut hand] {
                run(cpu, &[a, b]);
            }
            equal(&raw, &opt);
            equal(&raw, &hand);
            assert_eq!(raw.f, opt.f);
            raw_cycles += raw.cycles;
            opt_cycles += opt.cycles;
        }
    }
    assert!(opt_cycles < raw_cycles);
    eprintln!("Z80 machine byte-pair kernel: raw {raw_size}, optimized {opt_size}, handwritten {hand_size}; cycles {raw_cycles}->{opt_cycles}");
}

#[test]
fn physical_word_byte_aliases_and_all_register_pairs_preserve_values() {
    let fixture = Fixture::new();
    let slots = slots(&[
        ("word", 0x1000, 2),
        ("alias", 0x1000, 2),
        ("upper_byte", 0x1001, 1),
    ]);
    let source="entry:\nld hl,(INPUT)\nld (word),hl\nld de,(alias)\nld a,(INPUT+2)\nld (upper_byte),a\nld bc,(alias)\nld (OUTPUT),de\nld (OUTPUT+2),bc\nld hl,(word)\nld (OUTPUT+4),hl\nret\n";
    let optimized = machine::clean(source, &slots, &BTreeSet::new());
    let (mut raw, raw_size) = fixture.assemble("raw", source, &slots);
    let (mut opt, opt_size) = fixture.assemble("opt", &optimized, &slots);
    assert!(optimized.contains("ld e,l\n    ld d,h"));
    assert!(opt_size < raw_size);
    for word in [0u16, 1, 255, 256, 0x55aa, 0xaa55, 0x7fff, 0x8000, 0xffff] {
        for high in 0..=255u8 {
            let [lo, hi] = word.to_le_bytes();
            run(&mut raw, &[lo, hi, high]);
            run(&mut opt, &[lo, hi, high]);
            equal(&raw, &opt);
            assert_eq!(&opt.memory[0x9010..0x9016], &[lo, hi, lo, high, lo, high]);
        }
    }
}

#[test]
fn cfg_join_and_loop_liveness_keep_snapshot_definitions() {
    let fixture = Fixture::new();
    let slots = slots(&[("choice", 0x1000, 1), ("sum", 0x1001, 1)]);
    let source="entry:\nld a,(INPUT)\nand 1\njp z,left\nld a,7\nld (choice),a\njp join\nleft:\nld a,9\nld (choice),a\njoin:\nld a,(choice)\nld (sum),a\nld a,(INPUT+1)\nld b,a\nrepeat:\nld a,(sum)\nadd a,3\nld (sum),a\ndec b\njp nz,repeat\nld a,(sum)\nld (OUTPUT),a\nret\n";
    let optimized = machine::clean(source, &slots, &BTreeSet::new());
    let (mut raw, raw_size) = fixture.assemble("raw", source, &slots);
    let (mut opt, opt_size) = fixture.assemble("opt", &optimized, &slots);
    assert!(opt_size < raw_size);
    assert!(optimized.contains("djnz repeat"));
    for choose in 0..=1u8 {
        for count in 0..=255u8 {
            run(&mut raw, &[choose, count]);
            run(&mut opt, &[choose, count]);
            equal(&raw, &opt);
        }
    }
}

#[test]
fn pinned_accesses_unknown_pointer_writes_and_calls_are_preserved() {
    let fixture = Fixture::new();
    let slots = slots(&[("snapshot", 0x1000, 1)]);
    let pinned = BTreeSet::from(["snapshot".into()]);
    let source="entry:\nld a,7\nld (snapshot),a\nld hl,4096\nld a,(INPUT)\nld (hl),a\nld a,(snapshot)\nld (OUTPUT),a\ncall change\nld a,(snapshot)\nld (OUTPUT+1),a\nld a,(snapshot)\nld (OUTPUT+2),a\nret\nchange:\nld a,(INPUT+1)\nld (snapshot),a\nret\n";
    let optimized = machine::clean(source, &slots, &pinned);
    assert_eq!(optimized.matches("ld a,(snapshot)").count(), 3);
    let (mut raw, _) = fixture.assemble("raw", source, &slots);
    let (mut opt, _) = fixture.assemble("opt", &optimized, &slots);
    raw.trace(0x1000, 1);
    opt.trace(0x1000, 1);
    for value in 0..=255u8 {
        run(&mut raw, &[value, !value]);
        run(&mut opt, &[value, !value]);
        equal(&raw, &opt);
    }
}

#[test]
fn dead_stores_are_removed_per_physical_byte_but_user_memory_is_retained() {
    let fixture = Fixture::new();
    let slots = slots(&[
        ("first", 0x1000, 2),
        ("same", 0x1000, 2),
        ("upper", 0x1001, 1),
    ]);
    let source="entry:\nld hl,0x1234\nld (first),hl\nld a,0x55\nld (upper),a\nld a,0x66\nld (upper),a\nld a,(same)\nld (OUTPUT),a\nld a,(same+1)\nld (OUTPUT+1),a\nld a,1\nld (OUTPUT+2),a\nld a,2\nld (OUTPUT+2),a\nret\n";
    let optimized = machine::clean(source, &slots, &BTreeSet::new());
    let (mut raw, raw_size) = fixture.assemble("raw", source, &slots);
    let (mut opt, opt_size) = fixture.assemble("opt", &optimized, &slots);
    run(&mut raw, &[]);
    run(&mut opt, &[]);
    equal(&raw, &opt);
    assert!(opt_size < raw_size);
    assert_eq!(optimized.matches("ld (OUTPUT+2),a").count(), 2);
    // A legal assembler expression outside the pass's symbol+offset grammar
    // must pin its private object, not make the producer look unused.
    let expression = "entry:\nld a,0x42\nld (first+1),a\nld a,(first+1*1)\nld (OUTPUT),a\nret\n";
    let optimized = machine::clean(expression, &slots, &BTreeSet::new());
    let (mut raw, _) = fixture.assemble("expression-raw", expression, &slots);
    let (mut opt, _) = fixture.assemble("expression-opt", &optimized, &slots);
    run(&mut raw, &[]);
    run(&mut opt, &[]);
    equal(&raw, &opt);
    assert_eq!(opt.memory[0x9010], 0x42);
}

#[test]
fn djnz_requires_dead_changed_flags_but_preserves_live_carry() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let safe="entry:\nld a,(INPUT)\nld b,a\nld a,0\nscf\nrepeat:\nadc a,0\ndec b\njp nz,repeat\nadc a,0\nld (OUTPUT),a\nret\n";
    let unsafe_flags="entry:\nld a,(INPUT)\nld b,a\nld a,0\nscf\nrepeat:\nadc a,0\ndec b\njp nz,repeat\npush af\npop hl\nld (OUTPUT),hl\nret\n";
    for (index, source, wants_djnz) in [(0, safe, true), (1, unsafe_flags, false)] {
        let optimized = machine::clean(source, &slots, &BTreeSet::new());
        assert_eq!(optimized.contains("djnz repeat"), wants_djnz, "{optimized}");
        let (mut raw, _) = fixture.assemble(&format!("raw{index}"), source, &slots);
        let (mut opt, _) = fixture.assemble(&format!("opt{index}"), &optimized, &slots);
        for count in 0..=255u8 {
            run(&mut raw, &[count]);
            run(&mut opt, &[count]);
            equal(&raw, &opt);
        }
    }
    // DAA at the backedge observes DEC's N/H, so the loop cannot use DJNZ.
    let source = "entry:\nld b,3\nrepeat:\ndaa\ndec b\njp nz,repeat\nret\n";
    assert!(!machine::clean(source, &slots, &BTreeSet::new()).contains("djnz"));
}

#[test]
fn relative_branch_boundaries_are_assembled_after_layout_proofs() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    for (padding, short) in [(126, true), (127, true), (128, false), (129, false)] {
        let source = format!(
            "entry:\nld a,(INPUT)\nor a\njp z,done\n{}done:\nret\n",
            "nop\n".repeat(padding)
        );
        let optimized = machine::clean(&source, &slots, &BTreeSet::new());
        assert_eq!(optimized.contains("jr z,done"), short, "padding {padding}");
        let (mut raw, _) = fixture.assemble(&format!("forward-raw{padding}"), &source, &slots);
        let (mut opt, _) = fixture.assemble(&format!("forward-opt{padding}"), &optimized, &slots);
        for input in [0, 1] {
            run(&mut raw, &[input]);
            run(&mut opt, &[input]);
            equal(&raw, &opt);
        }
    }
    for (padding, short) in [(125, true), (126, true), (127, false), (128, false)] {
        let source = format!(
            "entry:\nld a,1\nor a\nback:\n{}jp z,back\nret\n",
            "nop\n".repeat(padding)
        );
        let optimized = machine::clean(&source, &slots, &BTreeSet::new());
        assert_eq!(optimized.contains("jr z,back"), short, "padding {padding}");
        let (mut raw, _) = fixture.assemble(&format!("back-raw{padding}"), &source, &slots);
        let (mut opt, _) = fixture.assemble(&format!("back-opt{padding}"), &optimized, &slots);
        run(&mut raw, &[]);
        run(&mut opt, &[]);
        equal(&raw, &opt);
    }
}

#[test]
fn unknown_special_register_forms_are_barriers_and_disable_shortening() {
    for instruction in ["ld a,i", "ld a,r", "ld a,ixh", "ld a,(iy+1)", "inc ix"] {
        let source = format!("entry:\n{instruction}\n{instruction}\njp z,done\nnop\ndone:\nret\n");
        let optimized = machine::clean(&source, &Slots::new(), &BTreeSet::new());
        assert_eq!(optimized.matches(instruction).count(), 2, "{optimized}");
        assert!(optimized.contains("jp z,done"), "{optimized}");
    }
    // Documented IX byte loads now have an exact length. Both observable
    // reads remain, while the local branch can safely use its short form.
    let source = "entry:\nld a,(ix+1)\nld a,(ix+1)\njp z,done\nnop\ndone:\nret\n";
    let optimized = machine::clean(source, &Slots::new(), &BTreeSet::new());
    assert_eq!(optimized.matches("ld a,(ix+1)").count(), 2);
    assert!(optimized.contains("jr z,done"));
    // A symbol containing 'ix' is not an indexed addressing mode.
    let source = "entry:\nld a,(pixel)\nor a\njp z,done\nnop\ndone:\nret\n";
    assert!(machine::clean(source, &Slots::new(), &BTreeSet::new()).contains("jr z,done"));
}

fn cfg_options(returns: &[&str], calls: &[(&str, &[&str])]) -> machine::MachineOptions {
    machine::MachineOptions {
        cfg_registers: true,
        instruction_combine: false,
        address_retention: false,
        memory_updates: false,
        branch_fusion: false,
        spill_promotion: false,
        spill_webs: false,
        indexed_addressing: false,
        indexed_trials: false,
        word_promotion: false,
        flag_reuse: false,
        call_preserved: Default::default(),
        isolated_frame: false,
        return_registers: returns.iter().map(|name| (*name).into()).collect(),
        calls: calls
            .iter()
            .map(|(name, args)| {
                (
                    (*name).into(),
                    machine::CallAbi {
                        argument_registers: args.iter().map(|name| (*name).into()).collect(),
                    },
                )
            })
            .collect(),
        ..Default::default()
    }
}

#[test]
fn second_sweep_reuses_adjacent_addresses_exposed_by_memory_arithmetic() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let mut options = cfg_options(&[], &[]);
    options.instruction_combine = true;
    options.address_retention = true;
    let source = "entry:\nld a,(INPUT+2)\n\
                  ld b,a\nld a,(INPUT+1)\nld c,a\nld a,b\nadd a,c\n\
                  ld b,a\nld a,(INPUT)\nld c,a\nld a,b\nadc a,c\nld (OUTPUT),a\nret\n";
    let first = machine::clean_with_options(source, &slots, &BTreeSet::new(), &options);
    options.spill_webs = true;
    let second = machine::clean_with_options(source, &slots, &BTreeSet::new(), &options);
    assert!(first.contains("add a,(hl)\n    ld hl,INPUT\n"), "{first}");
    assert!(
        second.contains("add a,(hl)\n    dec hl\n    adc a,(hl)"),
        "{second}"
    );
    let (mut raw, _) = fixture.assemble("raw", source, &slots);
    let (mut opt, _) = fixture.assemble("opt", &second, &slots);
    for a in 0..=255u8 {
        for input in [[a, !a, a], [a, !a, a.wrapping_add(1)]] {
            run(&mut raw, &input);
            run(&mut opt, &input);
            equal(&raw, &opt);
            assert_eq!(raw.f, opt.f);
        }
    }
}

#[test]
fn late_pair_load_preserves_both_adjacent_private_byte_stores() {
    let fixture = Fixture::new();
    let slots = slots(&[("part0", 0x1000, 1), ("part1", 0x1001, 1)]);
    let pinned = BTreeSet::new();
    let mut options = cfg_options(&[], &[]);
    options.instruction_combine = true;
    options.spill_webs = true;
    options.private_frame = true;
    let source = "entry:\nld a,(INPUT)\nld (part0),a\nld a,(INPUT+1)\nld (part1),a\n\
                  ld a,(INPUT+2)\nld (OUTPUT+2),a\n\
                  ld a,(part0)\nld e,a\nld a,(part1)\nld d,a\nld (OUTPUT),de\nret\n";
    // Keep cleanup before pairing. A two-byte read through the one-byte
    // part0 symbol would hide part1 from private-slot liveness.
    let clean = machine::clean_with_options(source, &slots, &pinned, &options);
    let paired = machine::finish_transfers(&clean, &slots, &pinned, &options).unwrap();
    assert!(
        paired.contains("ld (part1),a") && paired.contains("ld de,(part0)"),
        "{paired}"
    );
    let (mut raw, _) = fixture.assemble("raw", source, &slots);
    let (mut opt, _) = fixture.assemble("opt", &paired, &slots);
    for high in 0..=255u8 {
        let input = [!high, high, high.rotate_left(1)];
        run(&mut raw, &input);
        run(&mut opt, &input);
        equal(&raw, &opt);
        assert_eq!(&opt.memory[0x9010..0x9013], &input);
    }
}

#[test]
fn cfg_partitions_retain_equal_values_at_diamonds_without_equating_different_inputs() {
    let fixture = Fixture::new();
    let slots = slots(&[("snapshot", 0x1000, 1)]);
    let source="entry:\nld a,(INPUT)\nld b,a\nld a,(INPUT+1)\nand 1\njp z,left\nld a,b\nld (snapshot),a\njp joined\nleft:\nld a,b\nld (snapshot),a\njoined:\nld a,(snapshot)\nld (OUTPUT),a\nret\n";
    let options = cfg_options(&[], &[]);
    let local = machine::clean(source, &slots, &BTreeSet::new());
    let optimized = machine::clean_with_options(source, &slots, &BTreeSet::new(), &options);
    assert!(!optimized.contains("(snapshot)"), "{optimized}");
    let (mut raw, _) = fixture.assemble("raw", source, &slots);
    let (mut old, old_size) = fixture.assemble("local", &local, &slots);
    let (mut opt, opt_size) = fixture.assemble("cfg", &optimized, &slots);
    assert!(
        opt_size < old_size,
        "local {old_size}, CFG {opt_size}\n{optimized}"
    );
    for a in 0..=255u8 {
        for b in 0..=255u8 {
            for cpu in [&mut raw, &mut old, &mut opt] {
                run(cpu, &[a, b]);
            }
            equal(&raw, &old);
            equal(&raw, &opt);
            assert_eq!(opt.memory[0x9010], a);
        }
    }
    // The same instruction on successive iterations does not denote the same
    // dynamic value. A different entry value and changing backedge must meet.
    let changing="entry:\nld a,(INPUT)\nld (snapshot),a\nld b,4\nrepeat:\nld a,(snapshot)\ninc a\nld (snapshot),a\nld c,a\nld a,(INPUT+1)\ninc c\ndec b\njp nz,repeat\nld a,(snapshot)\nld (OUTPUT),a\nret\n";
    let optimized = machine::clean_with_options(changing, &slots, &BTreeSet::new(), &options);
    let (mut raw, _) = fixture.assemble("changing-raw", changing, &slots);
    let (mut opt, _) = fixture.assemble("changing-cfg", &optimized, &slots);
    for a in 0..=255u8 {
        run(&mut raw, &[a, !a]);
        run(&mut opt, &[a, !a]);
        equal(&raw, &opt);
        assert_eq!(opt.memory[0x9010], a.wrapping_add(4));
    }
    eprintln!("Z80 CFG diamond: local {old_size} bytes -> CFG {opt_size} bytes");
}

#[test]
fn cfg_address_facts_survive_backedges_only_when_all_paths_preserve_them() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let options = cfg_options(&[], &[]);
    for changed in [false, true] {
        let source=format!("entry:\nld hl,OUTPUT\nld de,INPUT\nld b,4\nrepeat:\nld hl,OUTPUT\nld a,(de)\nld (hl),a\ninc de\n{}dec b\njp nz,repeat\nret\n",if changed{"inc hl\n"}else{""});
        let optimized = machine::clean_with_options(&source, &slots, &BTreeSet::new(), &options);
        let (mut raw, _) = fixture.assemble(&format!("address-raw{changed}"), &source, &slots);
        let (mut opt, _) = fixture.assemble(&format!("address-cfg{changed}"), &optimized, &slots);
        for a in 0..=255u8 {
            run(&mut raw, &[a, !a, a.wrapping_add(1), a.wrapping_sub(1)]);
            run(&mut opt, &[a, !a, a.wrapping_add(1), a.wrapping_sub(1)]);
            equal(&raw, &opt);
        }
        if !changed {
            assert_eq!(optimized.matches("ld hl,OUTPUT").count(), 1, "{optimized}");
        }
    }
}

#[test]
fn cfg_register_dce_preserves_private_returns_arguments_and_external_tail_calls() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let body="entry:\nld a,(INPUT)\nld b,99\ncall helper\nld (OUTPUT),a\nld hl,0x1234\nld de,0x5678\njp tail\n";
    let helpers =
        "helper:\nadd a,7\nret\ntail:\nld (OUTPUT+1),hl\nld (OUTPUT+3),de\nld a,42\nret\n";
    let options = cfg_options(&["a"], &[("helper", &["a"]), ("tail", &["hl", "de"])]);
    let optimized = machine::clean_with_options(body, &slots, &BTreeSet::new(), &options);
    assert!(!optimized.contains("ld b,99"));
    assert!(optimized.contains("ld hl,4660") || optimized.contains("ld hl,0x1234"));
    let (mut raw, _) = fixture.assemble("calls-raw", &format!("{body}{helpers}"), &slots);
    let (mut opt, _) = fixture.assemble("calls-cfg", &format!("{optimized}{helpers}"), &slots);
    for input in 0..=255u8 {
        run(&mut raw, &[input]);
        run(&mut opt, &[input]);
        equal(&raw, &opt);
        assert_eq!(raw.a, opt.a);
    }
    // Unknown calls may consume any register. Do not discard their producers.
    let body = "entry:\nld bc,INPUT\ncall mystery\nld (OUTPUT),a\nret\n";
    let helper = "mystery:\nld a,(bc)\nret\n";
    let optimized =
        machine::clean_with_options(body, &slots, &BTreeSet::new(), &cfg_options(&["a"], &[]));
    assert!(optimized.contains("ld bc,INPUT"));
    let (mut raw, _) = fixture.assemble("unknown-raw", &format!("{body}{helper}"), &slots);
    let (mut opt, _) = fixture.assemble("unknown-cfg", &format!("{optimized}{helper}"), &slots);
    run(&mut raw, &[73]);
    run(&mut opt, &[73]);
    equal(&raw, &opt);
    for returns in [&["a"][..], &["hl"][..], &["de", "hl"][..]] {
        let source = "entry:\nld a,(INPUT)\nld hl,0x1234\nld de,0x5678\nret\n";
        let optimized = machine::clean_with_options(
            source,
            &slots,
            &BTreeSet::new(),
            &cfg_options(returns, &[]),
        );
        let name = returns.join("-");
        let (mut raw, _) = fixture.assemble(&format!("return-raw{name}"), source, &slots);
        let (mut opt, _) = fixture.assemble(&format!("return-cfg{name}"), &optimized, &slots);
        run(&mut raw, &[37]);
        run(&mut opt, &[37]);
        equal(&raw, &opt);
        for name in returns {
            match *name {
                "a" => assert_eq!(raw.a, opt.a),
                "hl" => assert_eq!(raw.hl(), opt.hl()),
                "de" => assert_eq!(raw.de(), opt.de()),
                _ => unreachable!(),
            }
        }
    }
}

#[test]
fn cfg_dead_native_operations_respect_carry_decimal_flags_and_user_reads() {
    let fixture = Fixture::new();
    let slots = Slots::new();
    let options = cfg_options(&[], &[]);
    let sources=[
        "entry:\nld hl,0x1234\nld de,7\nadd hl,de\nld a,(INPUT)\nadd a,1\nld a,0\nld hl,0\ninc hl\nadc a,0\nld (OUTPUT),a\nret\n",
        "entry:\nld a,(INPUT)\nsub 1\nld a,0x10\ndaa\nld (OUTPUT),a\nret\n",
        "entry:\nld a,(INPUT)\nld a,(INPUT+1)\nld hl,OUTPUT\nld a,(hl)\nld a,7\nld (OUTPUT),a\nret\n",
        "entry:\nld a,8\nscf\nld a,0\npush af\npop hl\nld (OUTPUT),hl\nret\n",
        "entry:\nld a,32\nccf\nld a,0\npush af\npop hl\nld (OUTPUT),hl\nret\n",
    ];
    for (index, source) in sources.iter().enumerate() {
        let optimized = machine::clean_with_options(source, &slots, &BTreeSet::new(), &options);
        let (mut raw, raw_size) = fixture.assemble(&format!("flags-raw{index}"), source, &slots);
        let (mut opt, opt_size) =
            fixture.assemble(&format!("flags-cfg{index}"), &optimized, &slots);
        for input in 0..=255u8 {
            run(&mut raw, &[input, !input]);
            run(&mut opt, &[input, !input]);
            equal(&raw, &opt);
        }
        if index == 0 {
            assert!(opt_size + 6 < raw_size);
            assert!(optimized.contains("add a,1"));
            assert!(!optimized.contains("inc hl"));
        }
        if index == 1 {
            assert!(optimized.contains("sub 1"));
        }
    }
}

#[test]
fn cfg_partial_pair_moves_handle_constants_overlap_order_and_reject_swaps() {
    let fixture = Fixture::new();
    let slots = slots(&[("word", 0x1000, 2)]);
    let options = cfg_options(&[], &[]);
    let sources=[
        // Both result bytes are already in A; no full pair contains the value.
        "entry:\nld a,(INPUT)\nld (word),a\nld (word+1),a\nld de,(word)\nld (OUTPUT),de\nret\n",
        // L must receive old H before H is replaced by A.
        "entry:\nld a,7\nld (word),a\nld h,a\nld l,99\nld a,(INPUT)\nld (word+1),a\nld hl,(word)\nld (OUTPUT),hl\nret\n",
        // An all-zero high word should become LD DE,0, not two spills/reload.
        "entry:\nld a,0\nld (word),a\nld (word+1),a\nld de,(word)\nld (OUTPUT),de\nret\n",
        // Neither byte order can restore this swapped pair without a scratch
        // register. Arithmetic observes the swap so dead-write cleanup cannot
        // make the hazard disappear before the restoring load.
        "entry:\nld hl,(INPUT)\nld (word),hl\nld a,h\nld h,l\nld l,a\nld a,h\nadd a,l\nld b,a\nld hl,(word)\nld (OUTPUT),hl\nld a,b\nld (OUTPUT+2),a\nret\n",
    ];
    for (index, source) in sources.iter().enumerate() {
        let optimized = machine::clean_with_options(source, &slots, &BTreeSet::new(), &options);
        let (mut raw, raw_size) = fixture.assemble(&format!("pairs-raw{index}"), source, &slots);
        let (mut opt, opt_size) =
            fixture.assemble(&format!("pairs-cfg{index}"), &optimized, &slots);
        for a in 0..=255u8 {
            for b in [0, 1, 127, 128, 255] {
                run(&mut raw, &[a, b]);
                run(&mut opt, &[a, b]);
                equal(&raw, &opt);
            }
        }
        if index < 3 {
            assert!(opt_size < raw_size, "{optimized}");
            assert!(!optimized.contains("(word)"), "{optimized}");
        }
        if index == 0 {
            assert!(
                optimized.contains("ld e,a") && optimized.contains("ld d,a"),
                "{optimized}"
            );
        }
        if index == 3 {
            assert!(
                optimized.contains("ld hl,(word)"),
                "cycle was not rejected:\n{optimized}"
            );
        }
    }
}

#[test]
fn runtime_pair_offsets_wrap_and_preserve_every_flag_against_handwritten_code() {
    let fixture = Fixture::new();
    let slots = slots(&[("saved_pointer", 0x1000, 2)]);
    let mut options = cfg_options(&[], &[]);
    options.address_retention = true;
    // This assembly fixture writes only OUTPUT; its private slot is disjoint.
    options.isolated_frame = true;
    for register in ["hl", "de", "bc"] {
        let prefix = "entry:\nld bc,(INPUT+2)\npush bc\npop af\n";
        let source = format!("{prefix}ld {register},(INPUT)\nld (saved_pointer),{register}\ninc {register}\nld (OUTPUT),{register}\nld {register},(saved_pointer)\ninc {register}\ninc {register}\nld (OUTPUT+2),{register}\nld {register},(saved_pointer)\ndec {register}\nld (OUTPUT+4),{register}\nld {register},(saved_pointer)\ninc {register}\nld (OUTPUT+6),{register}\npush af\npop hl\nld (OUTPUT+8),hl\nret\n");
        let hand = format!("{prefix}ld {register},(INPUT)\ninc {register}\nld (OUTPUT),{register}\ninc {register}\nld (OUTPUT+2),{register}\ndec {register}\ndec {register}\ndec {register}\nld (OUTPUT+4),{register}\ninc {register}\ninc {register}\nld (OUTPUT+6),{register}\npush af\npop hl\nld (OUTPUT+8),hl\nret\n");
        let code = machine::clean_with_options(&source, &slots, &BTreeSet::new(), &options);
        let (mut raw, before) =
            fixture.assemble(&format!("offset-{register}-raw"), &source, &slots);
        let (mut optimized, after) =
            fixture.assemble(&format!("offset-{register}-new"), &code, &slots);
        let (mut reference, hand_size) =
            fixture.assemble(&format!("offset-{register}-hand"), &hand, &slots);
        assert!(after < before, "{before}->{after}\n{code}");
        assert!(
            after <= hand_size,
            "{after} > handwritten {hand_size}\n{code}"
        );
        for word in 0..=u16::MAX {
            let [low, high] = word.to_le_bytes();
            // The full word domain exercises every wrap/page boundary; rotating
            // flag values cover all 256 AF bit patterns for each register pair.
            let flags = low.wrapping_add(high);
            for cpu in [&mut raw, &mut optimized, &mut reference] {
                run(cpu, &[low, high, flags, !flags]);
            }
            equal(&raw, &optimized);
            equal(&raw, &reference);
            assert_eq!(&optimized.memory[0x9018..0x901a], &[flags, !flags]);
        }
    }
}

#[test]
fn runtime_pointer_relations_do_not_survive_changing_loop_iterations() {
    let fixture = Fixture::new();
    let slots = slots(&[("saved_pointer", 0x1000, 2)]);
    let mut options = cfg_options(&[], &[]);
    options.address_retention = true;
    options.isolated_frame = true;
    let source = "entry:\nld hl,(INPUT)\nld a,(INPUT+2)\nld b,a\nloop:\nld (saved_pointer),hl\ninc hl\nld hl,(saved_pointer)\ninc hl\ninc hl\ndec b\njp nz,loop\nld (OUTPUT),hl\npush af\npop hl\nld (OUTPUT+2),hl\nret\n";
    let code = machine::clean_with_options(source, &slots, &BTreeSet::new(), &options);
    let (mut raw, _) = fixture.assemble("offset-loop-raw", source, &slots);
    let (mut optimized, _) = fixture.assemble("offset-loop-new", &code, &slots);
    for base in [0u16, 1, 254, 255, 256, 32767, 65534, 65535] {
        for count in 0..=u8::MAX {
            let [low, high] = base.to_le_bytes();
            run(&mut raw, &[low, high, count]);
            run(&mut optimized, &[low, high, count]);
            equal(&raw, &optimized);
            let iterations = if count == 0 { 256 } else { u16::from(count) };
            assert_eq!(
                &optimized.memory[0x9010..0x9012],
                &base.wrapping_add(2 * iterations).to_le_bytes()
            );
        }
    }
}

fn retain_addresses(source: &str, storage: &Slots, isolated_frame: bool) -> String {
    let options = machine::MachineOptions {
        cfg_registers: true,
        instruction_combine: true,
        address_retention: true,
        isolated_frame,
        ..Default::default()
    };
    machine::clean_with_options(source, storage, &BTreeSet::new(), &options)
}

#[test]
fn scaled_word_reuse_follows_nonsequential_fields_across_page_and_word_wrap() {
    let fixture = Fixture::new();
    let storage = slots(&[("index", 0x1000, 2)]);
    let address = "ld hl,(index)\nadd hl,hl\nadd hl,hl\nadd hl,de\n";
    let source = format!(
        "entry:
        ld hl,(INPUT)
        ld (index),hl
        ld de,65533
        {address}
        ld (OUTPUT),hl
        {address}
        inc hl
        inc hl
        inc hl
        ld (OUTPUT+2),hl
        {address}
        inc hl
        ld (OUTPUT+4),hl
        ret\n"
    );
    let code = retain_addresses(&source, &storage, true);
    assert_eq!(code.matches("add hl,hl").count(), 2, "{code}");
    let (mut raw, before) = fixture.assemble("scaled-raw", &source, &storage);
    let (mut opt, after) = fixture.assemble("scaled-opt", &code, &storage);
    assert!(after < before, "{code}");
    for word in 0..=u16::MAX {
        run(&mut raw, &word.to_le_bytes());
        run(&mut opt, &word.to_le_bytes());
        equal(&raw, &opt);
        assert!(opt.cycles < raw.cycles);
        for (at, offset) in [(0x9010, 0), (0x9012, 3), (0x9014, 1)] {
            let expected = word.wrapping_mul(4).wrapping_sub(3).wrapping_add(offset);
            assert_eq!(&opt.memory[at..at + 2], &expected.to_le_bytes());
        }
    }
}

#[test]
fn scaled_reuse_preserves_user_accesses_live_flags_and_overlapping_slots() {
    let fixture = Fixture::new();
    let storage = slots(&[("index", 0x1000, 2), ("upper", 0x1001, 1)]);
    let scale = "ld hl,(index)\nadd hl,hl\nadd hl,de\n";
    let prefix =
        format!("entry:\nld hl,(INPUT)\nld (index),hl\nld de,65535\n{scale}ld (OUTPUT),hl\n");
    for (id, (between, after)) in [
        ("ld a,(INPUT+2)\nld (upper),a\n", ""),
        ("ld a,(INPUT+2)\nld e,a\n", ""),
        ("ld a,(INPUT+2)\nld h,a\n", ""),
        ("xor a\n", "push af\npop bc\nld (OUTPUT+4),bc\n"),
        ("ld a,(INPUT+2)\nor a\njr z,skip\ninc hl\nskip:\n", ""),
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!("{prefix}{between}{scale}{after}ld (OUTPUT+2),hl\nret\n");
        let code = retain_addresses(&source, &storage, true);
        let (mut raw, _) = fixture.assemble(&format!("guard-raw-{id}"), &source, &storage);
        let (mut opt, _) = fixture.assemble(&format!("guard-opt-{id}"), &code, &storage);
        for word in [0u16, 1, 0xff, 0x100, 0x7fff, 0x8000, 0xffff] {
            for extra in 0..=u8::MAX {
                let [lo, hi] = word.to_le_bytes();
                run(&mut raw, &[lo, hi, extra]);
                run(&mut opt, &[lo, hi, extra]);
                equal(&raw, &opt);
            }
        }
    }
}

#[test]
fn unknown_store_can_overwrite_the_index_and_repeated_device_reads_are_observable() {
    let fixture = Fixture::new();
    let storage = slots(&[("index", 0x1000, 2)]);
    for operand in ["index", "INPUT"] {
        let scale = format!("ld hl,({operand})\nadd hl,hl\nadd hl,de\n");
        let source = format!(
            "entry:\nld hl,(INPUT)\nld (index),hl\nld de,OUTPUT\nld bc,(INPUT+2)\n{scale}ld a,7\nld (bc),a\n{scale}ld (OUTPUT),hl\nret\n"
        );
        let code = retain_addresses(&source, &storage, false);
        let (mut raw, _) = fixture.assemble(&format!("{operand}-raw"), &source, &storage);
        let (mut opt, _) = fixture.assemble(&format!("{operand}-opt"), &code, &storage);
        for target in [0x1000u16, 0x1001, 0x9000, 0x9001, 0x9018] {
            let [lo, hi] = target.to_le_bytes();
            let input = [0x78, 0x56, lo, hi];
            run(&mut raw, &input);
            run(&mut opt, &input);
            equal(&raw, &opt);
        }
    }
}
