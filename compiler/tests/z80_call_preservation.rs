//! Callee summaries describe selected native bodies, including every exit.
//! Compare live caller snapshots, public memory order, hosts and hand kernels.
include!("z80_support/optimizer.rs");
#[path = "z80_ir_support/mod.rs"]
mod support;
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99, z80};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
use support::{hosts, Native};
use z80_support::Cpu;

fn registers(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).into()).collect()
}
fn all_registers() -> BTreeSet<String> {
    registers(&["a", "b", "c", "d", "e", "h", "l", "ix"])
}
fn preserved(source: &str, options: &machine::MachineOptions) -> BTreeSet<String> {
    all_registers()
        .difference(&machine::clobbered_registers(source, options))
        .cloned()
        .collect()
}

#[test]
fn summaries_count_pair_halves_conditional_exits_tail_calls_and_index_registers() {
    for (source, written) in [
        ("entry:\nret\n", vec![]),
        ("entry:\nld a,7\nret\n", vec!["a"]),
        ("entry:\nld c,7\nret\n", vec!["c"]),
        (
            "entry:\nret c\nld hl,1\nld (__eb_contract_site),hl\njp __eb_contract_fail\n",
            vec!["h", "l"],
        ),
        ("entry:\nld bc,257\nret\n", vec!["b", "c"]),
        ("entry:\ninc de\nret\n", vec!["d", "e"]),
        ("entry:\nex de,hl\nret\n", vec!["d", "e", "h", "l"]),
        ("entry:\nld ix,0x9000\nret\n", vec!["ix"]),
        ("entry:\nld a,(ix+1)\nret\n", vec!["a"]),
        ("entry:\nld (hl),c\ninc (hl)\nret\n", vec![]),
        ("entry:\nldir\nret\n", vec!["b", "c", "d", "e", "h", "l"]),
        ("entry:\nor a\nret z\nld b,99\nret\n", vec!["b"]),
        ("entry:\npush bc\nld b,7\npop bc\nret\n", vec!["b", "c"]),
    ] {
        assert_eq!(
            machine::clobbered_registers(source, &Default::default()),
            registers(&written),
            "{source}"
        );
    }
    let mut options = machine::MachineOptions::default();
    options
        .call_preserved
        .insert("leaf".into(), preserved("leaf:\nld c,5\nret\n", &options));
    for source in [
        "entry:\ncall leaf\nret\n",
        "entry:\ncall z,leaf\nret\n",
        "entry:\njp leaf\n",
        "entry:\njp nz,leaf\nret\n",
    ] {
        assert_eq!(
            machine::clobbered_registers(source, &options),
            registers(&["c"]),
            "{source}"
        );
    }
    let middle = "middle:\ncall leaf\ninc h\nret\n";
    options
        .call_preserved
        .insert("middle".into(), preserved(middle, &options));
    assert_eq!(
        machine::clobbered_registers("entry:\ncall middle\nret\n", &options),
        registers(&["c", "h"])
    );
}

#[test]
fn unknown_effects_and_incomplete_dispatches_never_claim_preservation() {
    for source in [
        "entry:\ncall unknown\nret\n",
        "entry:\njp unknown\n",
        "entry:\njp (hl)\n",
        "entry:\njp (hl) ; cc8b targets: target,missing\ntarget:\nret\n",
        "entry:\njp (hl) ; cc8b targets: \n",
        "entry:\nexx\nret\n",
        "entry:\nex af,af'\nret\n",
        "entry:\nld iy,0x9000\nret\n",
        "entry:\nunknown_opcode\nret\n",
    ] {
        assert_eq!(
            machine::clobbered_registers(source, &Default::default()),
            all_registers(),
            "{source}"
        );
    }
    let source =
        "entry:\njp (hl) ; cc8b targets: left,right\nleft:\nld b,1\nret\nright:\nld e,2\nret\n";
    assert_eq!(
        machine::clobbered_registers(source, &Default::default()),
        registers(&["b", "e"])
    );
}

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Assembly(PathBuf);
impl Assembly {
    fn new() -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/z80-call-asm-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).unwrap();
        Self(directory)
    }
    fn build(&self, name: &str, body: &str, callee: &str) -> (Cpu, usize) {
        let path = self.0.join(format!("{name}.asm"));
        fs::write(&path, format!("INPUT EQU 0x9000\nOUTPUT EQU 0x9010\nPORT EQU 0x9020\nGLOBAL EQU 0x9030\ntemp EQU 0x1000\nalias EQU 0x1000\nword EQU 0x1010\nORG 0x4000\n{body}\n{callee}")).unwrap();
        let binary = path.with_extension("bin");
        let output = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
            .arg("--bin")
            .arg(&path)
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        let bytes = fs::read(&binary).unwrap();
        let mut cpu = Cpu::new(&bytes, 0x4000);
        cpu.allow_memory(0x1000, 0x100);
        cpu.allow_memory(0x9000, 0x100);
        cpu.trace(0x9000, 0x100);
        (cpu, bytes.len())
    }
}
impl Drop for Assembly {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
fn options(callee: &str, enabled: bool) -> machine::MachineOptions {
    let mut options = machine::MachineOptions {
        cfg_registers: true,
        instruction_combine: true,
        address_retention: true,
        spill_promotion: true,
        spill_webs: true,
        word_promotion: true,
        isolated_frame: true,
        ..Default::default()
    };
    options
        .calls
        .insert("helper".into(), machine::CallAbi::default());
    if enabled {
        options
            .call_preserved
            .insert("helper".into(), preserved(callee, &options));
    }
    options
}
fn clean(source: &str, options: &machine::MachineOptions, pinned: &BTreeSet<String>) -> String {
    machine::clean_with_options(
        source,
        &BTreeMap::from([
            ("temp".into(), (0x1000, 1)),
            ("alias".into(), (0x1000, 1)),
            ("word".into(), (0x1010, 2)),
        ]),
        pinned,
        options,
    )
}
fn run(cpu: &mut Cpu, input: u16) {
    cpu.memory[0x9000..0x9100].fill(0xa5);
    cpu.memory[0x9000..0x9002].copy_from_slice(&input.to_le_bytes());
    cpu.memory[0x9002] = (input as u8) ^ ((input >> 8) as u8);
    cpu.call(0x4000).unwrap();
}
fn equal(left: &Cpu, right: &Cpu) {
    assert_eq!(&left.memory[0x9010..0x9040], &right.memory[0x9010..0x9040]);
    assert_eq!(left.accesses, right.accesses, "ordered public bus accesses");
}

const CAPTURE: &str = "visit:\nld b,a\npush hl\npop ix\nld a,(ix+1)\nret\n";
const ADJUST: &str = "helper:\nld a,(hl)\nadd a,1\nret\n";

#[test]
fn saved_argument_returned_in_ix_avoids_a_caller_reload_on_both_paths() {
    let caller = "ld hl,INPUT\nld (word),hl\nld a,(hl)\ncall visit\n\
                  ld ix,(word)\nld a,(ix+1)\nld (OUTPUT),a\nret\n";
    let assembler = Assembly::new();
    let local = BTreeMap::from([("temp".into(), (0x1000, 2))]);
    let frame = BTreeMap::from([("word".into(), (0x1010, 2))]);
    for helper in [
        "visit:\nld (temp),hl\ninc hl\nbit 0,a\nld ix,(temp)\nret z\nld h,a\nret\n",
        "visit:\npush hl\ninc hl\nbit 0,a\njr z,done\nld h,a\ndone:\npop ix\nret\n",
    ] {
        let mut opts = options(ADJUST, true);
        opts.indexed_addressing = true;
        assert!(machine::hot_words::returns_argument(
            helper,
            &local,
            &BTreeSet::new(),
            &opts,
            &BTreeSet::new()
        ));
        opts.calls.insert(
            "visit".into(),
            machine::CallAbi {
                argument_registers: registers(&["hl", "a"]),
            },
        );
        opts.call_preserved
            .insert("visit".into(), preserved(helper, &opts));
        let code = machine::hot_words::apply(
            caller,
            &frame,
            &BTreeSet::new(),
            &opts,
            &registers(&["visit"]),
        )
        .unwrap();
        let (mut old, old_bytes) = assembler.build("stored-arg", caller, helper);
        let (mut new, new_bytes) = assembler.build("returned-arg", &code, helper);
        // IX already holds the argument on return. Removing the load
        // also makes the caller's three-byte save unnecessary.
        assert!(!code.contains("(word)"), "{code}");
        assert_eq!(old_bytes - new_bytes, 7);
        for n in 0..=255u8 {
            let value = u16::from_le_bytes([n, !n]);
            run(&mut old, value);
            run(&mut new, value);
            equal(&old, &new);
            assert_eq!(old.f, new.f);
            assert_eq!(old.cycles - new.cycles, 36);
        }
    }
}

#[test]
fn shared_index_entry_survives_nested_saves_and_a_preserving_call() {
    let caller = "ld hl,INPUT
    push hl
    pop ix
    push hl
    inc hl
    push bc
    call helper
    pop bc
    pop hl
    call visit
    xor b
    ld (OUTPUT),a
    ret";
    let mut opts = options(ADJUST, true);
    opts.calls
        .insert("visit".into(), machine::CallAbi::default());
    let mut plan = machine::hot_words::EntryCopies::default();
    plan.register("visit".into(), CAPTURE);
    plan.observe(
        caller,
        &BTreeMap::new(),
        &BTreeSet::new(),
        &opts,
        &BTreeSet::new(),
    );
    let mut selected = CAPTURE.to_string();
    plan.finish(&mut selected);
    assert_eq!(selected, "visit:\nld b,a\nld a,(ix+1)\nret\n");
    let images = Assembly::new();
    let (mut original, old_size) = images.build("separate", caller, &format!("{ADJUST}{CAPTURE}"));
    let (mut reduced, size) = images.build("shared", caller, &format!("{ADJUST}{selected}"));
    assert_eq!(old_size - size, 3);
    for input in 0..=u16::MAX {
        run(&mut original, input);
        run(&mut reduced, input);
        equal(&original, &reduced);
        assert_eq!(original.cycles - reduced.cycles, 25);
    }
}

fn retain(source: &str, pinned: &[&str]) -> Option<String> {
    let mut opts = options(ADJUST, true);
    opts.indexed_addressing = true;
    opts.calls.get_mut("helper").unwrap().argument_registers = registers(&["hl"]);
    opts.calls
        .insert("visit".into(), opts.calls["helper"].clone());
    opts.call_preserved
        .insert("visit".into(), preserved(CAPTURE, &opts));
    let values = BTreeMap::from([
        ("word".into(), (0x1010, 2)),
        ("shifted".into(), (0x1011, 2)),
        ("next".into(), (0x1012, 1)),
    ]);
    machine::hot_words::apply(
        source,
        &values,
        &registers(pinned),
        &opts,
        &registers(&["visit"]),
    )
}

#[test]
fn removing_a_preserved_reload_shortens_the_spill_before_an_early_return() {
    let source = "ld hl,INPUT
    ld (word),hl
    ld ix,(word)
    call helper
    ret z
    ld hl,(word)
    ld a,(ix+1)
    add a,(hl)
    ld (OUTPUT),a
    ret";
    let mut opts = options(ADJUST, true);
    opts.indexed_addressing = true;
    opts.calls.get_mut("helper").unwrap().argument_registers = registers(&["hl"]);
    let values = BTreeMap::from([("word".into(), (0x1010, 2))]);
    let trial = |budget| {
        let mut body = source.to_owned();
        let cost = machine::stack_spills::allocate(
            &mut body,
            &values,
            &BTreeSet::new(),
            budget,
            &opts,
            Some(&BTreeSet::new()),
        );
        (body, cost)
    };
    let (small, cost) = trial(1);
    assert_eq!(cost, 0);
    assert!(
        small.contains("ld ix,(word)") && !small.contains("ld hl,(word)"),
        "{small}"
    );
    let (selected, cost) = trial(2);
    assert_eq!(cost, 2);
    assert!(
        selected.contains("push hl\n    pop ix") && !selected.contains("(word)"),
        "{selected}"
    );
    let assembler = Assembly::new();
    let (mut raw, old) = assembler.build("early-raw", source, ADJUST);
    let (mut opt, new) = assembler.build("early-opt", &selected, ADJUST);
    assert!(new < old);
    for value in 0..=u8::MAX {
        let input = u16::from_le_bytes([value, !value]);
        run(&mut raw, input);
        run(&mut opt, input);
        equal(&raw, &opt);
        assert_eq!(raw.f, opt.f);
        assert!(opt.cycles < raw.cycles);
    }
}

#[test]
fn hot_pointer_survives_nested_saves_and_callee_recapture() {
    let source = "ld hl,INPUT
    ld (word),hl
    ld ix,(word)
    push hl
    inc hl
    inc hl
    push hl
    ld hl,INPUT
    call helper
    pop ix
    ld (ix+0),a
    pop hl
    push hl
    call visit
    pop hl
    ld ix,(word)
    ld hl,(word)
    ld a,(ix+2)
    add a,(hl)
    ld (OUTPUT),a
    ret";
    let output = retain(source, &[]).unwrap();
    assert_eq!(output.matches("push hl").count(), 1);
    assert!(output.contains("ld (ix+2),a"), "{output}");
    assert_eq!(output.matches("ld ix,(word)").count(), 1);
    assert!(!output.contains("ld hl,(word)"));
    let assembler = Assembly::new();
    let helpers = format!("{ADJUST}{CAPTURE}");
    let (mut raw, original_bytes) = assembler.build("saved", source, &helpers);
    let (mut selected, optimized_bytes) = assembler.build("resident", &output, &helpers);
    assert_eq!(original_bytes - optimized_bytes, 14);
    for n in 0..=u8::MAX {
        let input = u16::from_le_bytes([n, !n]);
        run(&mut raw, input);
        run(&mut selected, input);
        equal(&raw, &selected);
        assert_eq!(raw.f, selected.f);
        assert_eq!(raw.cycles - selected.cycles, 94);
    }
}

#[test]
fn a_closed_branch_can_return_through_the_original_index_base() {
    let source = "ld hl,INPUT
    ld (word),hl
    ld ix,(word)
    ld d,0
    ld e,16
    add hl,de
    push hl
    ld hl,INPUT
    call helper
    jr nz,save
    ld a,99
save:
    pop ix
    ld (ix+1),a
    ret";
    let selected = retain(source, &[]).unwrap();
    assert!(selected.contains("ld (ix+17),a"), "{selected}");
    assert!(!selected.contains("add hl,de") && !selected.contains("push hl"));
    let assembler = Assembly::new();
    let (mut original, bytes) = assembler.build("branch", source, ADJUST);
    let (mut optimized, smaller) = assembler.build("branch-short", &selected, ADJUST);
    assert_eq!(bytes - smaller, 4);
    for input in 0..=255 {
        run(&mut original, input);
        run(&mut optimized, input);
        equal(&original, &optimized);
        assert_eq!(original.f, optimized.f);
        assert_eq!(original.cycles - optimized.cycles, 36);
    }
    // Both bytes of the displacement must agree on every path and the
    // old carry, derived HL and displaced IX must all be dead.
    for changed in [
        source.replace("ld d,0", "ld d,a"),
        source.replace("ld e,16", "ld e,127"),
        source.replace("ld e,16", "ld e,16\njr nc,join\ninc d\njoin:"),
        source.replace("push hl", "jr c,save\npush hl"),
        source.replace(
            "ld hl,INPUT\n    call",
            "ld hl,INPUT\n    jr c,save\n    call",
        ),
        source.replace("ld hl,INPUT\n    call", "call"),
        source.replace("jr nz,save", "jr nz,external"),
        source.replace("ld a,99", "ld ix,OUTPUT"),
        source
            .replace("ld a,99", "jr z,exit")
            .replace("ret", "exit:\nret"),
        source.replace("ret", "ld a,(ix+2)\nret"),
    ] {
        assert!(retain(&changed, &[]).is_none(), "{changed}");
    }
}

#[test]
fn capture_is_an_entry_postcondition_not_ix_preservation() {
    let opts = options(ADJUST, true);
    let capture = |s: &str| machine::hot_words::captures_hl(s, &opts);
    assert!(capture(CAPTURE));
    assert!(!preserved(CAPTURE, &opts).contains("ix"));
    assert!(capture(&CAPTURE.replace("ret", "jp helper")));
    for changed in [
        CAPTURE.replace("ld b,a", "ld l,a"),
        CAPTURE.replace("ld b,a", "ret z"),
        CAPTURE.replace("pop ix", "pop hl"),
        CAPTURE.replace("ret", "ret z\nld ix,123\nret"),
        CAPTURE.replace("ret", "call unknown\nret"),
        CAPTURE.replace("ret", "jp nz,unknown\nret"),
        CAPTURE.replace("ret", "jp (hl)"),
    ] {
        assert!(!capture(&changed), "{changed}");
    }
}

#[test]
fn hot_pointer_requires_uninterrupted_register_and_memory_facts() {
    let source = "ld hl,(word)\nld ix,(word)\ninc hl\npush hl\nld hl,INPUT\ncall helper\npop ix\nld a,(ix+0)\nret";
    assert!(retain(source, &[]).is_some());
    assert!(retain(source, &["word"]).is_none());
    for changed in [
        source.replace("ld ix,(word)", "ld (word+1),a\nld ix,(word)"),
        source.replace("inc hl", "jr c,join\nld h,a\njoin:\ninc hl"),
        source.replace("ld hl,INPUT", "ld h,a"),
        source.replace("ld hl,INPUT", "add hl,sp"),
        source.replace("ld hl,INPUT", "jr c,outside\nld hl,INPUT"),
        source.replace("call helper", "call visit"),
        source.replace("call helper", "call unknown"),
        source.replace("ix+0", "ix+127"),
        source.replace("ret", "ld b,(ix+1)\nret"),
    ] {
        assert!(retain(&changed, &[]).is_none(), "{changed}");
    }
    // The high byte of shifted is pinned, the low byte overlaps word.
    let overlap = "ld hl,(word)\nld ix,(word)\npush hl\nld (shifted),de\nld hl,INPUT\ncall helper\npop hl\nld hl,(word)\nld ix,(word)\nret";
    assert!(retain(overlap, &["next"]).is_none());
}

#[test]
fn slot_overwrite_after_both_loads_preserves_only_register_equality() {
    // Both registers already contain INPUT. Updating the slot changes
    // neither register but must invalidate any subsequent reload proof.
    let source = "ld hl,INPUT
    ld (word),hl
    ld ix,(word)
    ld a,(INPUT)
    ld (word+1),a
    inc hl
    push hl
    ld hl,INPUT
    call helper
    pop ix
    ld a,(ix+0)
    ld (OUTPUT),a
    ld hl,(word)
    ld (OUTPUT+1),hl
    ret";
    let selected = retain(source, &[]).unwrap();
    assert!(selected.contains("ld a,(ix+1)"), "{selected}");
    assert!(selected.contains("ld hl,(word)"), "{selected}");
    let assembler = Assembly::new();
    let (mut raw, _) = assembler.build("slot", source, ADJUST);
    let (mut optimized, _) = assembler.build("equal", &selected, ADJUST);
    for n in 0..=u8::MAX {
        let input = u16::from_le_bytes([n, !n]);
        run(&mut raw, input);
        run(&mut optimized, input);
        equal(&raw, &optimized);
        assert_eq!(&optimized.memory[0x9010..0x9013], &[!n, 0, n]);
    }
}

const CURSOR: &str = "ld hl,INPUT-1
    ld (word),hl
    ld b,8
__eb_label_scan:
    ld hl,(word)
    inc hl
    ld (word),hl
    ld a,(hl)
    or a
    jr z,__eb_label_next
    call helper
    ld (PORT),hl
__eb_label_next:
    djnz __eb_label_scan
    ret
";

#[test]
fn loop_cursor_is_saved_only_on_paths_that_call_the_clobbering_helper() {
    let helper = "helper:\nld hl,0x1234\nadd a,l\nld l,a\nret\n";
    let options = options(helper, true);
    let slots = BTreeMap::from([("word".into(), (0x1010, 2))]);
    let (code, extra) =
        machine::stack_spills::apply(CURSOR, &slots, &BTreeSet::new(), 2, &options).unwrap();
    assert_eq!(extra, 2);
    assert!(!code.contains("(word)"), "{code}");
    let fixture = Assembly::new();
    let (mut raw, before) = fixture.build("cursor-raw", CURSOR, helper);
    let (mut selected, after) = fixture.build("cursor-held", &code, helper);
    assert_eq!(before - after, 7);
    for mask in 0..=u8::MAX {
        for cpu in [&mut raw, &mut selected] {
            cpu.memory[0x9000..0x9040].fill(0);
            for i in 0..8 {
                cpu.memory[0x9000 + i] = mask & (1 << i);
            }
            cpu.call(0x4000).unwrap();
        }
        equal(&raw, &selected);
        assert_eq!(raw.f, selected.f);
        assert_eq!(
            raw.cycles - selected.cycles,
            16 + 8 * 32 - 21 * u64::from(mask.count_ones())
        );
    }
}

#[test]
fn early_exit_can_restore_a_private_word_before_deciding_to_reload_it() {
    let source = "ld hl,INPUT
    ld (word),hl
    call helper
    or a
    ret nz
    ld hl,(word)
    ld (OUTPUT),hl
    ret";
    let helper = "helper:\nld a,(hl)\nand 1\nld hl,0x1234\nret\n";
    let slots = BTreeMap::from([("word".into(), (0x1010, 2))]);
    let mut opts = options(helper, true);
    let allocate = |code: &str, budget, options: &machine::MachineOptions| {
        machine::stack_spills::apply(code, &slots, &BTreeSet::new(), budget, options)
    };
    let (code, extra) = allocate(source, 2, &opts).unwrap();
    assert_eq!(extra, 2);
    assert!(!code.contains("(word)"), "{code}");
    let fixture = Assembly::new();
    let (mut raw, before) = fixture.build("early-raw", source, helper);
    let (mut selected, after) = fixture.build("early-held", &code, helper);
    assert_eq!(before - after, 4);
    for n in 0..=u8::MAX {
        let input = u16::from_le_bytes([n, !n]);
        run(&mut raw, input);
        run(&mut selected, input);
        equal(&raw, &selected);
        assert_eq!(
            (raw.sp, raw.f, raw.a),
            (selected.sp, selected.f, selected.a)
        );
        // The early exit now pays 21 T for the save instead of 16 T
        // for the store. The continuing path also avoids a 16 T reload.
        assert_eq!(
            selected.cycles + if n & 1 == 0 { 16 } else { 0 },
            raw.cycles + 5
        );
    }
    assert!(allocate(source, 1, &opts).is_none());
    for used in [
        source.replace(
            "ret nz",
            "jr z,__eb_label_more\nld (PORT),hl\nret\n__eb_label_more:",
        ),
        source.replace("call helper", "call unknown"),
        source.replace("call helper", "call helper\ncall helper"),
        source.replace("or a", "__eb_label_split:\nld a,h\nor a"),
    ] {
        assert!(allocate(&used, 2, &opts).is_none(), "{used}");
    }
    opts.return_registers = registers(&["h", "l"]);
    assert!(allocate(source, 2, &opts).is_none());
}

#[test]
fn successive_walks_can_both_keep_their_cursor_across_a_call() {
    let helper = "helper:\nld hl,0x1234\nadd a,l\nld l,a\nret\n";
    let options = options(helper, true);
    let slots = BTreeMap::from([("word".into(), (0x1010, 2))]);
    let second = CURSOR
        .replace("__eb_label_", "__eb_label_second_")
        .replace("INPUT-1", "INPUT+7");
    let source = CURSOR.replace("    ret\n", &second);
    let allocate = |budget| {
        machine::stack_spills::apply(&source, &slots, &BTreeSet::new(), budget, &options).unwrap()
    };
    let (partial, used) = allocate(2);
    assert_eq!(used, 2);
    assert!(partial.contains("(word)"));
    let (code, upper_bound) = allocate(4);
    assert!(upper_bound <= 4);
    assert!(!code.contains("(word)"), "{code}");
    let fixture = Assembly::new();
    let (mut raw, before) = fixture.build("two-raw", &source, helper);
    let (mut opt, after) = fixture.build("two-held", &code, helper);
    assert!(after < before);
    for mask in 0..=u8::MAX {
        for cpu in [&mut raw, &mut opt] {
            for i in 0..8 {
                cpu.memory[0x9000 + i] = mask & (1 << i);
                cpu.memory[0x9008 + i] = !mask & (1 << i);
            }
            cpu.call(0x4000).unwrap();
        }
        equal(&raw, &opt);
        assert_eq!(raw.f, opt.f);
        assert!(opt.cycles < raw.cycles);
    }
}

#[test]
fn loop_cursor_requires_an_isolated_word_and_one_balanced_save() {
    let opts = options("helper:\nld hl,0x1234\nret\n", true);
    let slots = BTreeMap::from([("word".into(), (0x1010, 2)), ("high".into(), (0x1011, 1))]);
    let held =
        |source: &str, pinned: BTreeSet<String>, budget, config: &machine::MachineOptions| {
            machine::stack_spills::apply(source, &slots, &pinned, budget, config)
                .is_some_and(|(code, _)| !code.contains("(word)"))
        };
    assert!(held(CURSOR, BTreeSet::new(), 2, &opts));
    let balanced = CURSOR.replace("call helper", "push hl\ninc hl\npop hl\ncall helper");
    assert!(held(&balanced, BTreeSet::new(), 2, &opts));
    assert!(!held(CURSOR, registers(&["high"]), 2, &opts));
    assert!(!held(CURSOR, BTreeSet::new(), 1, &opts));
    let mut escaped = opts.clone();
    escaped.isolated_frame = false;
    assert!(!held(CURSOR, BTreeSet::new(), 2, &escaped));
    for body in [
        CURSOR.replace("call helper", "call unknown"),
        CURSOR.replace("call helper", "push af\nex (sp),hl\npop de\ncall helper"),
        CURSOR.replace("call helper", "push hl\ninc hl\npop de\ncall helper"),
        CURSOR.replace("call helper", "inc hl\nld a,(hl)\ncall helper"),
        CURSOR.replace("call helper", "call helper\njr z,__eb_label_next"),
        CURSOR.replace("call helper", "ld a,(high)\ncall helper"),
        CURSOR.replace("call helper", "ld (high),a\ncall helper"),
        CURSOR.replace("call helper", "call helper\nret z"),
        CURSOR.replace("call helper", "call helper\nld (OUTPUT),sp"),
        CURSOR.replace("call helper", "call helper\n__eb_label_inside:"),
        CURSOR.replace(
            "call helper",
            "__eb_label_retry:\ncall helper\nld (PORT),hl\njr c,__eb_label_retry",
        ),
        CURSOR.replace("    ret", "    ld (OUTPUT),hl\n    ret"),
        format!("jr z,__eb_label_scan\n{CURSOR}"),
    ] {
        assert!(!held(&body, BTreeSet::new(), 2, &opts), "{body}");
    }
}

#[test]
fn a_split_accumulator_can_use_a_register_only_after_the_last_clobber() {
    let source = "ld a,(INPUT)
    ld (temp),a
    call overwrite
    ld a,(temp)
    add a,13
    call helper
    ld a,(temp)
    xor 78
    ld (OUTPUT),a
    ret";
    let helper = "helper:\nld (PORT),a\nld b,a\nld de,0\nld hl,0\nxor a\nret\n";
    let callees = format!("overwrite:\nld c,0\n{helper}");
    let slots = BTreeMap::from([("temp".into(), (0x1000, 1))]);
    let mut opts = options(helper, true);
    opts.calls.insert("overwrite".into(), Default::default());
    opts.calls.get_mut("helper").unwrap().argument_registers = registers(&["a"]);
    let allocate = |code: &str, options: &machine::MachineOptions| {
        machine::stack_spills::apply(code, &slots, &BTreeSet::new(), 2, options)
            .unwrap_or_else(|| panic!("no spill for {code}"))
            .0
    };
    let code = allocate(source, &opts);
    assert_eq!(code.matches("push af").count(), 1, "{code}");
    assert!(code.contains("pop af\n    ld c,a") && code.contains("ld a,c"));
    let both = |body: &str| assert_eq!(body.matches("push af").count(), 2, "{body}");
    both(&allocate(
        &source.replace("add a,13", "inc c\nadd a,13"),
        &opts,
    ));
    both(&allocate(&source.replace("xor 78", "xor c"), &opts));
    let mut reads = opts.clone();
    reads
        .calls
        .get_mut("helper")
        .unwrap()
        .argument_registers
        .insert("c".into());
    both(&allocate(source, &reads));
    opts.call_preserved.clear();
    let slower = allocate(source, &opts);
    both(&slower);
    let fixture = Assembly::new();
    let (mut raw, _) = fixture.build("split-raw", source, &callees);
    let (mut old, before) = fixture.build("split-stack", &slower, &callees);
    let (mut opt, after) = fixture.build("split-held", &code, &callees);
    assert_eq!(before, after);
    for n in 0..=255 {
        for cpu in [&mut raw, &mut old, &mut opt] {
            run(cpu, n);
        }
        equal(&raw, &old);
        equal(&raw, &opt);
        assert_eq!(raw.f, opt.f);
        assert_eq!(old.cycles - opt.cycles, 13);
    }
}

#[test]
fn byte_snapshots_cross_calls_using_a_preserved_half_but_words_need_both_halves() {
    let fixture = Assembly::new();
    let helper = "helper:\nld a,(INPUT+2)\nld b,a\nld d,a\nld e,a\nld h,a\nld l,a\nld ix,0x1234\nld (PORT),a\nret\n";
    assert_eq!(preserved(helper, &Default::default()), registers(&["c"]));
    for (source, byte) in [
        (
            "entry:\nld a,(INPUT)\nld (temp),a\ncall helper\nld a,(alias)\nld (OUTPUT),a\nret\n",
            true,
        ),
        (
            "entry:\nld hl,(INPUT)\nld (word),hl\ncall helper\nld hl,(word)\nld (OUTPUT),hl\nret\n",
            false,
        ),
    ] {
        let before = clean(source, &options(helper, false), &BTreeSet::new());
        let after = clean(source, &options(helper, true), &BTreeSet::new());
        let (mut raw, _) = fixture.build("raw", source, helper);
        let (mut old, old_size) = fixture.build("old", &before, helper);
        let (mut new, new_size) = fixture.build("new", &after, helper);
        assert_eq!(new_size < old_size, byte, "{after}");
        for input in 0..=65535u16 {
            for cpu in [&mut raw, &mut old, &mut new] {
                run(cpu, input);
            }
            equal(&raw, &old);
            equal(&raw, &new);
        }
    }
}

#[test]
fn complete_bc_de_and_hl_pairs_retain_word_snapshots_across_native_calls() {
    let fixture = Assembly::new();
    let source =
        "entry:\nld hl,(INPUT)\nld (word),hl\ncall helper\nld hl,(word)\nld (OUTPUT),hl\nret\n";
    for pair in [["b", "c"], ["d", "e"], ["h", "l"]] {
        let mut helper = "helper:\nld a,(INPUT+2)\n".to_string();
        for register in ["b", "c", "d", "e", "h", "l"] {
            if !pair.contains(&register) {
                helper.push_str(&format!("ld {register},a\n"));
            }
        }
        helper.push_str("ld ix,0x1234\nld (PORT),a\nret\n");
        assert_eq!(preserved(&helper, &Default::default()), registers(&pair));
        let before = clean(source, &options(&helper, false), &BTreeSet::new());
        let after = clean(source, &options(&helper, true), &BTreeSet::new());
        let (mut old, old_size) = fixture.build("old", &before, &helper);
        let (mut new, new_size) = fixture.build("new", &after, &helper);
        let register = pair.concat();
        let hand =
            format!("entry:\nld {register},(INPUT)\ncall helper\nld (OUTPUT),{register}\nret\n");
        let (mut reference, reference_size) = fixture.build("hand", &hand, &helper);
        assert!(new_size < old_size, "pair{pair:?}: {after}");
        if register == "hl" {
            assert_eq!(new_size, reference_size, "{after}");
        }
        for input in 0..=65535u16 {
            run(&mut old, input);
            run(&mut new, input);
            run(&mut reference, input);
            equal(&old, &new);
            equal(&reference, &new);
        }
    }
}

#[test]
fn surviving_registers_do_not_forward_memory_or_flags_across_the_call() {
    let fixture = Assembly::new();
    for (source, helper, arguments) in [
        ("entry:\nld bc,(INPUT)\nld a,(GLOBAL)\nld (OUTPUT),a\ncall helper\nld a,(GLOBAL)\nld (OUTPUT+1),a\nret\n", "helper:\nld (GLOBAL),bc\nret\n", vec!["b", "c"]),
        ("entry:\nld a,(INPUT)\nor a\ncall helper\nadc a,0\nld (OUTPUT),a\npush af\npop hl\nld (OUTPUT+1),hl\nret\n", "helper:\nscf\nret\n", vec!["a"]),
        ("entry:\nld ix,INPUT\ncall helper\nld a,(ix+0)\nld (OUTPUT),a\nret\n", "helper:\nld a,(INPUT+2)\nld (PORT),a\nret\n", vec![]),
    ] {
        let mut enabled = options(helper, true);
        enabled.calls.get_mut("helper").unwrap().argument_registers = registers(&arguments);
        let after = clean(source, &enabled, &BTreeSet::new());
        let (mut raw, _) = fixture.build("raw", source, helper);
        let (mut new, _) = fixture.build("new", &after, helper);
        for input in 0..=65535u16 { run(&mut raw, input); run(&mut new, input); equal(&raw, &new); }
    }
}

#[test]
fn aliased_private_memory_is_not_protected_by_register_preservation() {
    let fixture = Assembly::new();
    let source =
        "entry:\nld a,(INPUT)\nld (temp),a\ncall helper\nld a,(alias)\nld (OUTPUT),a\nret\n";
    let helper = "helper:\nld a,(INPUT+2)\nld (temp),a\nret\n";
    for pinned in [false, true] {
        let mut enabled = options(helper, true);
        enabled.isolated_frame = pinned;
        let pins = if pinned {
            registers(&["temp"])
        } else {
            BTreeSet::new()
        };
        let after = clean(source, &enabled, &pins);
        let (mut raw, _) = fixture.build("raw", source, helper);
        let (mut new, _) = fixture.build("new", &after, helper);
        for input in 0..=65535u16 {
            run(&mut raw, input);
            run(&mut new, input);
            equal(&raw, &new);
        }
    }
}

const SOURCE: &str = r#"
#include <stdint.h>
volatile uint8_t port;
uint8_t counter;
static uint8_t leaf(uint8_t x){port=x;counter=(uint8_t)(counter+1u);return (uint8_t)(x+1u);}
static uint8_t relay(uint8_t x){return leaf(x);}
static uint16_t worker(uint16_t x,uint8_t twice){
 uint16_t saved=(uint16_t)(x^0x5a5au);uint8_t old=counter;
 uint8_t y=relay((uint8_t)x);
 if(twice!=0u)y=relay((uint8_t)(y+7u));
 return (uint16_t)(saved+(uint16_t)y+(uint16_t)old+(uint16_t)counter);
}
uint16_t entry(uint16_t x,uint8_t twice){counter=(uint8_t)(x>>8);return worker(x,twice);}
"#;

#[test]
fn selected_nested_callees_preserve_live_words_and_match_gcc_clang_and_reference() {
    let p = c99::compile(SOURCE, &[], &["entry".into()], false).unwrap();
    let mut old = Native::program(
        &p,
        z80::backend::EmitOptions {
            call_preservation: false,
            ..Default::default()
        },
    );
    let mut new = Native::program(
        &p,
        z80::backend::EmitOptions {
            call_preservation: true,
            ..Default::default()
        },
    );
    assert!(new.code <= old.code);
    for native in [&mut old, &mut new] {
        native.cpu.trace(native.labels["port"], 1);
        native.cpu.trace(native.labels["counter"], 1);
    }
    let mut expected = Vec::new();
    for x in 0..=65535u32 {
        for twice in [0u32, 1] {
            let count = (x >> 8) as u8;
            let first = (x as u8).wrapping_add(1);
            let (y, port) = if twice == 0 {
                (first, x as u8)
            } else {
                (first.wrapping_add(8), first.wrapping_add(7))
            };
            let next = count.wrapping_add(if twice == 0 { 1 } else { 2 });
            let result = ((x as u16) ^ 0x5a5a)
                .wrapping_add(u16::from(y))
                .wrapping_add(u16::from(count))
                .wrapping_add(u16::from(next));
            for native in [&mut old, &mut new] {
                assert_eq!(native.call("entry", &[x, twice]), u32::from(result));
                assert_eq!(native.data("counter", 1), [next]);
                assert_eq!(native.data("port", 1), [port]);
            }
            assert_eq!(old.cpu.accesses, new.cpu.accesses, "C public bus order");
            expected.extend_from_slice(&result.to_le_bytes());
            expected.extend_from_slice(&[next, port]);
        }
    }
    hosts(&format!("{SOURCE}\n#include <stdio.h>\nint main(void){{uint32_t x;uint8_t t;for(x=0;x<65536u;++x)for(t=0;t<2u;++t){{uint16_t r=entry((uint16_t)x,t);putchar((uint8_t)r);putchar((uint8_t)(r>>8));putchar(counter);putchar(port);}}return 0;}}"), &expected);
}

#[test]
fn register_arguments_remain_copies_of_private_cells_only_on_proven_paths() {
    let fixture = Assembly::new();
    // Isolate value numbering from register assignment. The byte argument
    // shares a frame slot with the later load, through an alternate name.
    for (transfer, kill) in [
        ("call helper", false),
        ("or a\ncall nz,helper", false),
        ("or a\ncall nz,helper", true),
        ("or a\njr z,join\ncall helper\njoin:", false),
        ("or a\njr z,join\ncall helper\njoin:", true),
    ] {
        let caller = format!("entry:\nld a,(INPUT)\nld (temp),a\nld h,a\nld a,(INPUT+1)\n\
                              {transfer}\nld b,a\nld a,(alias)\nld c,a\nld a,b\nsub c\nld (OUTPUT),a\nret\n");
        let helper = if kill {
            "helper:\nxor h\nld b,a\nld c,a\nld de,0\nld hl,0\nret\n"
        } else {
            "helper:\nxor h\nld b,a\nld c,a\nld de,0\nld l,a\nret\n"
        };
        let mut opts = options(helper, true);
        opts.spill_promotion = false;
        opts.word_promotion = false;
        opts.calls.get_mut("helper").unwrap().argument_registers = registers(&["h", "a"]);
        let selected = clean(&caller, &opts, &BTreeSet::new());
        // A missing callee summary must restore the conservative ABI even
        // when the caller's argument registers are known.
        opts.call_preserved.clear();
        let before = clean(&caller, &opts, &BTreeSet::new());
        let (mut raw, _) = fixture.build("raw", &caller, helper);
        let (mut old, old_bytes) = fixture.build("old", &before, helper);
        let (mut new, new_bytes) = fixture.build("new", &selected, helper);
        if kill {
            assert_eq!(before, selected);
        } else {
            assert_eq!(old_bytes - new_bytes, 6, "{before}\n---\n{selected}");
        }
        for input in 0..=u16::MAX {
            run(&mut raw, input);
            run(&mut old, input);
            run(&mut new, input);
            equal(&raw, &old);
            equal(&raw, &new);
            assert_eq!(old.cycles - new.cycles, if kill { 0 } else { 26 });
        }
    }
}

#[test]
fn a_profiled_filter_keeps_the_byte_result_outside_the_scan() {
    use eightbit_c::profile::Profile;
    const FILTER: &str = r#"
#include <stdint.h>
uint8_t values[256];
uint8_t last, low, high;
static uint8_t inside(uint8_t index) {
    uint8_t value = values[index];
    if (value < low) return 0;
    return value < high;
}
uint8_t count(uint8_t sample) {
    uint8_t total = 0;
    for (uint8_t i = 0; i < 32; ++i) {
        if (inside(i)) ++total;
    }
    last = inside(sample);
    return total;
}
"#;
    let p = c99::compile(FILTER, &[], &["count".into()], true).unwrap();
    let options = z80::backend::EmitOptions {
        outline: true,
        ..Default::default()
    };
    let profile = Profile::train([("inside", 100)]);
    let mut plain = Native::program(&p, options);
    let mut hot = Native::with_profile(&p, options, &profile);
    let values: [u8; 256] = std::array::from_fn(|i| (i * 53) as u8);
    for native in [&mut plain, &mut hot] {
        native.region("values", 256).copy_from_slice(&values);
        for (name, size) in [("values", 256), ("last", 1), ("low", 1), ("high", 1)] {
            native.cpu.trace(native.labels[name], size);
        }
    }
    for (low, high) in [(0, 0), (0, 255), (7, 193), (96, 97), (240, 16), (255, 255)] {
        let accepted = |v| low <= v && v < high;
        let count = values[..32].iter().filter(|&&v| accepted(v)).count() as u32;
        for (sample, &value) in values.iter().enumerate() {
            for native in [&mut plain, &mut hot] {
                native.region("low", 1)[0] = low;
                native.region("high", 1)[0] = high;
                assert_eq!(native.call("count", &[sample as u32]), count);
                assert_eq!(native.data("last", 1), [u8::from(accepted(value))]);
            }
            assert_eq!(plain.cpu.accesses, hot.cpu.accesses);
            assert!(hot.cpu.cycles < plain.cpu.cycles);
        }
    }
    assert!(hot.code <= plain.code + 2 * 31 / 4);
}
