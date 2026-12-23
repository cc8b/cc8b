//! Native differential tests for private-byte hardware register allocation.
#[path = "../src/targets/z80/backend/machine.rs"]
mod machine;
#[path = "z80_ir_support/mod.rs"]
mod support;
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

fn search_images(source: &str) -> (support::Native, support::Native) {
    use eightbit_c::{c99, z80::backend::EmitOptions};
    use support::Native;
    let program = c99::compile(source, &[], &["run".into()], true).unwrap();
    let build = |block_search| {
        Native::program(
            &program,
            EmitOptions {
                block_search,
                ..Default::default()
            },
        )
    };
    let (scalar, block) = (build(false), build(true));
    assert_eq!(scalar.bss, block.bss);
    assert_eq!(cpir_count(&scalar), 0);
    (scalar, block)
}

fn cpir_count(image: &support::Native) -> usize {
    fs::read_to_string(image.dir.join("program.asm"))
        .unwrap()
        .lines()
        .filter(|line| line.trim() == "cpir")
        .count()
}

#[path = "support/buffer_cursor.rs"]
mod buffer_cursor;

#[test]
fn buffer_cursor_preserves_low_byte_tests_across_pages_and_variable_steps() {
    use eightbit_c::{c99, z80::backend::EmitOptions};
    let mut clocks = Vec::new();
    for (padding, roots) in buffer_cursor::LAYOUTS {
        let names: Vec<_> = roots.iter().map(|s| s.to_string()).collect();
        let program = c99::compile(buffer_cursor::SOURCE, &[], &names, true).unwrap();
        let mut image = support::Native::program(&program, EmitOptions::default());
        let base = image.labels["buffer"];
        assert_eq!(base & 255, padding);
        image.cpu.trace(base, 1024);
        let cost = buffer_cursor::exercise(|start, value, writes| {
            image.call(
                "cursor_run",
                &[start.into(), buffer_cursor::COUNT.into(), value.into()],
            );
            assert_eq!(image.cpu.accesses.len(), writes.len());
            for (&access, &(offset, value)) in image.cpu.accesses.iter().zip(writes) {
                assert_eq!(
                    access,
                    z80_support::Access::Write {
                        address: base + offset,
                        value
                    }
                );
            }
            image.cpu.cycles
        });
        // A fresh address add at each write costs over 6.6M clocks here.
        assert!(cost < 4_000_000, "cursor at {base:#x}: {cost} clocks");
        clocks.push(cost);
        eprintln!("buffer at {base:#x}: {} bytes, {cost} clocks", image.code);
    }
    assert!(clocks[0] < clocks[1], "{clocks:?}");
}

#[test]
fn search_retains_the_key_across_misses_and_matched_records() {
    let source = include_str!("fixtures/parallel_search.c");
    let (mut scalar, mut block) = search_images(source);
    assert_eq!(cpir_count(&block), 1);
    for image in [&mut scalar, &mut block] {
        image.cpu.trace(image.labels["data"], 63);
        let data = image.region("data", 63);
        for i in 0..21 {
            data[i] = i as u8 % 13;
            data[21 + i] = i as u8 * 7;
            data[42 + i] = 255 - i as u8 * 7;
        }
    }
    // Duplicate keys exercise the secondary predicate and its retry.
    let mut cycles = [0u64; 2];
    let mut peak = 0;
    for key in 0u8..=255 {
        for value in 0u8..=255 {
            let expected = (0u8..21)
                .find(|&i| i % 13 == key && (i * 7 == value || 255 - i * 7 == value))
                .unwrap_or(21);
            for (index, image) in [&mut scalar, &mut block].into_iter().enumerate() {
                image.call("run", &[key.into(), value.into()]);
                assert_eq!(image.data("result", 1)[0], expected, "{key}, {value}");
                cycles[index] += image.cpu.cycles;
            }
            assert_eq!(block.cpu.accesses, scalar.cpu.accesses, "{key}, {value}");
            peak = peak.max(scalar.cpu.cycles);
        }
    }
    // A temporary for the indirect comparison used to force a key reload.
    assert!(scalar.code <= 62, "{} bytes", scalar.code);
    assert!(peak <= 1800, "{peak} cycles");
    // Most keys here are absent. Charge setup to the full sweep, including
    // the first-byte hits that cost more, and require at least a 50% saving.
    assert!(block.code <= scalar.code + 16, "{} bytes", block.code);
    assert!(cycles[1] * 2 <= cycles[0], "{cycles:?}");
}

#[test]
fn bounded_searches_read_only_the_prefix_through_the_first_accepted_key() {
    use z80_support::Access::Read;
    let source = r#"
        #include <stdint.h>
        typedef uint8_t u8;
        u8 keys[COUNT], weights[COUNT];
        u8 find_key(u8 key) {
            for (u8 i = 0; i < COUNT; ++i)
                if (keys[i] == key) return i;
            return COUNT;
        }
        u8 select_key(u8 key, u8 minimum) {
            for (u8 i = 0; i < COUNT; ++i) {
                if (keys[i] != key) continue;
                if (weights[i] >= minimum) return i;
            }
            return COUNT;
        }
        u8 empty(void) {
            for (u8 i = 0; i < COUNT; ++i)
                if (!keys[i]) return i;
            return COUNT;
        }
        u8 result;
        void run(u8 key, u8 minimum, u8 mode) {
            if (mode == 1) result = find_key(key);
            else if (mode == 2) result = select_key(key, minimum);
            else result = empty();
        }
    "#;
    for len in [7usize, 8, 48, 255] {
        let (mut scalar, mut block) = search_images(&source.replace("COUNT", &len.to_string()));
        if len == 48 {
            // Runtime key, filtered key with retry, and zero sentinel.
            assert_eq!(cpir_count(&block), 3);
        }
        for image in [&mut scalar, &mut block] {
            image.cpu.trace(image.labels["keys"], len);
            image.cpu.trace(image.labels["weights"], len);
        }
        // Exercise each possible first hit and a miss. On the filtered scan,
        // every third key also matches but its weight falls below the cutoff.
        for hit in 0..=len {
            let key = (hit as u8).wrapping_mul(17);
            let minimum = (hit as u8).max(1);
            for mode in 0u8..=2 {
                let target = if mode == 0 { 0 } else { key };
                let mut keys = vec![target.wrapping_add(1); len];
                let mut weights = vec![minimum - 1; len];
                if mode == 2 {
                    for k in keys.iter_mut().step_by(3) {
                        *k = target;
                    }
                }
                keys[hit..].fill(target);
                weights[hit..].fill(minimum);
                let mut reads = Vec::new();
                let expected = (0..len)
                    .find(|&i| {
                        reads.push(Read {
                            address: scalar.labels["keys"] + i as u16,
                            value: keys[i],
                        });
                        if keys[i] != target {
                            return false;
                        }
                        if mode != 2 {
                            return true;
                        }
                        reads.push(Read {
                            address: scalar.labels["weights"] + i as u16,
                            value: weights[i],
                        });
                        weights[i] >= minimum
                    })
                    .unwrap_or(len);
                for image in [&mut scalar, &mut block] {
                    image.region("keys", len).copy_from_slice(&keys);
                    image.region("weights", len).copy_from_slice(&weights);
                    image.call("run", &[key.into(), minimum.into(), mode.into()]);
                    assert_eq!(
                        image.data("result", 1)[0],
                        expected as u8,
                        "{len}/{mode}/{hit}"
                    );
                    assert_eq!(image.cpu.accesses, reads, "{len}/{mode}/{hit}");
                }
            }
        }
    }
}

#[test]
fn task_selection_preserves_record_reads_and_early_returns() {
    use eightbit_c::{c99, z80::backend::EmitOptions};
    use support::Native;
    let source = r#"
        #include <stdint.h>
        typedef struct { uint8_t flags, a, b, c, d, payload[8]; } Task;
        Task tasks[16];
        uint8_t request, tag;

        static uint8_t valid(uint8_t a, uint8_t b, uint8_t c, uint8_t d) {
            if (a == tag || b == tag) return 1;
            if (c < request) return d > request;
            return a + d >= b;
        }
        static uint8_t select_task(void) {
            const Task *p = tasks;
            uint8_t i;
            for (i = 0; i < 16; ++p, ++i) {
                if (!(p->flags & 8)) continue;
                if (valid(p->a, p->b, p->c, p->d)) return i;
            }
            return 255;
        }
        uint8_t run(uint8_t i) { tag = i; return select_task(); }
    "#;
    let program = c99::compile(source, &[], &["run".into()], true).unwrap();
    let build = |spill_promotion| {
        Native::program(
            &program,
            EmitOptions {
                spill_promotion,
                ..Default::default()
            },
        )
    };
    let (mut baseline, mut promoted) = (build(false), build(true));
    assert!(promoted.code < baseline.code);
    assert!(promoted.bss <= baseline.bss);
    const STRIDE: usize = 13;
    const SIZE: usize = 16 * STRIDE;
    for image in [&mut baseline, &mut promoted] {
        image.cpu.trace(image.labels["tasks"], SIZE);
        image.region("request", 1)[0] = 2;
        image.region("tasks", SIZE).fill(0);
    }
    // Only record 'hit' passes valid(). A hit of 16 forces a full scan.
    let mut cycles = [0u64; 2];
    for mask in 0..=u16::MAX {
        let hit = usize::from(mask % 17);
        let expected = if u32::from(mask) & (1 << hit) != 0 {
            hit as u32
        } else {
            255
        };
        for (index, image) in [&mut baseline, &mut promoted].into_iter().enumerate() {
            for (i, task) in image
                .region("tasks", SIZE)
                .chunks_exact_mut(STRIDE)
                .enumerate()
            {
                task[0] = if mask & (1 << i) != 0 { 8 } else { 0 };
                task[1] = u8::from(i == hit);
            }
            assert_eq!(image.call("run", &[1]), expected, "mask {mask:#06x}");
            cycles[index] += image.cpu.cycles;
        }
        assert_eq!(
            promoted.cpu.accesses, baseline.cpu.accesses,
            "mask {mask:#06x}"
        );
    }
    assert!(cycles[1] < cycles[0], "{cycles:?}");
}

// The helper can clobber all registers. The loop body also has a second
// path to the latch, and the combine pass must preserve both exits.
const WALK: &str = "entry:
    ld hl,INPUT
    ld (cursor),hl
    xor a
__eb_label_walk:
    ld (counter),a
    cp 5
    jr nc,__eb_label_done
    ld a,(hl)
    rrca
    jr nc,__eb_label_next
    call use_item
    or a
    jr z,__eb_label_next
    ld a,(counter)
    ld (OUTPUT+1),a
__eb_label_next:
    ld hl,(cursor)
    ld de,3
    add hl,de
    ld (cursor),hl
    ld a,(counter)
    inc a
    jr __eb_label_walk
__eb_label_done:
    ld (OUTPUT+2),hl
    ld (OUTPUT+4),a
    ret
";
const HELPER: &str = "use_item:
    inc hl
    ld a,(hl)
    ld (OUTPUT),a
    ld hl,65535
    ld de,0
    ret
";

fn walk_options() -> machine::MachineOptions {
    let mut abi = options(true);
    abi.calls.insert(
        "use_item".into(),
        machine::CallAbi {
            argument_registers: BTreeSet::from(["hl".into()]),
        },
    );
    abi
}

// This loop starts one stride before the first record and returns its final
// index to the caller. A second branch reaches the same latch
// after the helper has clobbered the cursor and the scratch registers.
const PRE_INCREMENT: &str = "entry:
    xor a
    ld (counter),a
    ld hl,INPUT-3
    ld (cursor),hl
__eb_label_scan:
    cp 5
    ret nc
    ld hl,(cursor)
    ld de,3
    add hl,de
    ld (cursor),hl
    ld a,(hl)
    dec a
    jr nz,__eb_label_latch
    call use_item
    or a
    jr z,__eb_label_latch
    ld a,(counter)
    ld (OUTPUT+1),a
    ld hl,(cursor)
    ld (OUTPUT+2),hl
__eb_label_latch:
    ld a,(counter)
    inc a
    ld (counter),a
    jr __eb_label_scan
";

#[test]
fn pre_increment_walk_preserves_calls_order_and_final_index() {
    let fixture = Fixture::new();
    let storage = slots(&[("cursor", 0x1000, 2), ("counter", 0x1002, 1)]);
    let mut abi = walk_options();
    abi.return_registers.insert("a".into());
    let helper = HELPER.replace("ld de,0", "ld bc,65535\nld de,0");
    for (id, (test, skip, active)) in [
        ("dec a", "nz", 1),
        ("or a", "z", 255),
        ("rrca", "nc", 1),
        ("rlca", "nc", 128),
        ("and 16", "z", 16),
    ]
    .into_iter()
    .enumerate()
    {
        let body = PRE_INCREMENT.replace("dec a\n    jr nz", &format!("{test}\n    jr {skip}"));
        // A fallthrough consumer can read both the final counter and CP's
        // flags. A direct RET has no observable flag result.
        for (kind, source) in [
            ("ret", body.clone()),
            ("branch", body.replace("ret nc", "jr nc,__eb_label_done")
                + "__eb_label_done:\n    jr nz,__eb_label_bad\n    ret\n__eb_label_bad:\n    xor a\n    ret\n"),
        ] {
        let code = machine::finish_transfers(&source, &storage, &BTreeSet::new(), &abi).unwrap();
        assert!(code.contains("jr c,__eb_label_scan"), "{code}");
        let (mut raw, old) = fixture.assemble(&format!("pre-{kind}-{id}"), &(source + &helper), &storage);
        let (mut opt, new) = fixture.assemble(&format!("rotate-{kind}-{id}"), &(code + &helper), &storage);
        assert!(new < old);
        for mask in 0..1024 {
            let mut input = [0u8; 15];
            for (i, record) in input.chunks_exact_mut(3).enumerate() {
                record[0] = if mask & (1 << i) != 0 { active } else { 0 };
                record[1] = u8::from(mask & (32 << i) != 0);
            }
            run(&mut raw, &input);
            run(&mut opt, &input);
            equal(&raw, &opt);
            assert_eq!(opt.a, 5);
            assert!(opt.cycles < raw.cycles, "mask {mask}, {test}");
        }
        }
    }
}

#[test]
fn pre_increment_requires_nonempty_scan_free_scratch_and_private_slots() {
    let storage = slots(&[
        ("cursor", 0x1000, 2),
        ("counter", 0x1002, 1),
        ("high_byte", 0x1001, 1),
    ]);
    let reject = |source: &str, abi: &machine::MachineOptions, pinned| {
        let result = machine::finish_transfers(source, &storage, &pinned, abi);
        assert!(result.is_none(), "{source}\n{result:?}");
    };
    let abi = walk_options();
    let branch = PRE_INCREMENT.replace("ret nc", "jp nc,__eb_label_done");
    for exit in [
        "__eb_label_done:\n    ld a,(counter)\n    ret",
        "__eb_label_done:\n    ld hl,(cursor)\n    ld a,(hl)\n    ret",
        "    ld a,7\n__eb_label_done:\n    ret",
    ] {
        reject(&(branch.clone() + exit), &abi, BTreeSet::new());
    }
    for source in [
        PRE_INCREMENT.replace("cp 5", "cp 0"),
        PRE_INCREMENT.replace("xor a", "ld a,(INPUT)"),
        PRE_INCREMENT.replace("ld hl,INPUT-3", "ld hl,(counter)"),
        PRE_INCREMENT.replace("call use_item", "ld (OUTPUT),a\ncall use_item"),
        PRE_INCREMENT.replace("call use_item", "ld (OUTPUT),bc\ncall use_item"),
        PRE_INCREMENT.replace("call use_item", "jr c,__eb_label_latch\ncall use_item"),
        PRE_INCREMENT.replace("call use_item", "ld bc,__eb_label_scan\ncall use_item"),
        PRE_INCREMENT.replace("ld de,3", "ld de,(INPUT)"),
        PRE_INCREMENT.replace("(counter)", "(high_byte)"),
    ] {
        reject(&source, &abi, BTreeSet::new());
    }
    reject(
        PRE_INCREMENT,
        &abi,
        BTreeSet::from(["high_byte".to_string()]),
    );
    for result in ["hl", "de", "bc"] {
        let mut returns_pair = abi.clone();
        returns_pair.return_registers.insert(result.into());
        reject(PRE_INCREMENT, &returns_pair, BTreeSet::new());
    }
}

#[test]
fn guarded_walk_keeps_cursor_and_count_live_only_on_the_skip_edge() {
    let fixture = Fixture::new();
    let storage = slots(&[("cursor", 0x1000, 2), ("counter", 0x1002, 1)]);
    // Vary both stride pairs. Include 255 for INC wraparound and
    // distinguish 1 from other nonzero values in the equality test.
    for (id, (test, jump, guard, stride, values)) in [
        ("rrca", "nc", "bit 0,(hl)", "de", [0, 255]),
        ("rlca", "c", "bit 7,(hl)", "de", [0, 255]),
        ("and 16", "z", "bit 4,(hl)", "de", [0, 255]),
        ("and 2", "nz", "bit 1,(hl)", "de", [0, 255]),
        ("or a", "z", "inc b", "de", [0, 255]),
        ("dec a", "nz", "dec d", "bc", [255, 1]),
    ]
    .into_iter()
    .enumerate()
    {
        let source = WALK
            .replace("ld de,3", &format!("ld {stride},3"))
            .replace("add hl,de", &format!("add hl,{stride}"))
            .replace("rrca", test)
            .replace(
                "jr nc,__eb_label_next",
                &format!("jr {jump},__eb_label_next"),
            );
        let code = machine::finish_transfers(&source, &storage, &BTreeSet::new(), &walk_options())
            .unwrap();
        assert!(code.contains(guard), "{code}");
        assert!(code.contains("jr c,__eb_label_walk"), "{code}");
        let (mut raw, old) = fixture.assemble(&format!("walk-{id}"), &(source + HELPER), &storage);
        let (mut opt, new) = fixture.assemble(&format!("split-{id}"), &(code + HELPER), &storage);
        assert!(new < old);
        // Every subset of five records, with both return paths per call.
        for mask in 0..1024 {
            let mut input = [0u8; 15];
            for (i, record) in input.chunks_exact_mut(3).enumerate() {
                record[0] = values[(mask >> i) & 1];
                record[1] = u8::from(mask & (32 << i) != 0);
            }
            run(&mut raw, &input);
            run(&mut opt, &input);
            equal(&raw, &opt);
            assert!(opt.cycles < raw.cycles, "mask {mask}, {test}");
        }
    }
}

#[test]
fn only_the_skip_edge_bypasses_a_shared_continue_block() {
    let fixture = Fixture::new();
    let storage = slots(&[("cursor", 0x1000, 2), ("counter", 0x1002, 1)]);
    let mut abi = walk_options();
    abi.return_registers.insert("a".into());
    for (name, source, target) in [
        ("pre", PRE_INCREMENT, "__eb_label_latch"),
        ("post", WALK, "__eb_label_next"),
    ] {
        let block = |jump: &str| {
            source.replace(
                &format!("{target}:"),
                &format!("{target}:\n    {jump}\n__eb_label_alias:\n__eb_label_restore:"),
            )
        };
        let optimize = |src: &str| machine::finish_transfers(src, &storage, &BTreeSet::new(), &abi);
        for other in [
            "jr z,__eb_label_restore",
            "ld (OUTPUT),a\n    jr __eb_label_restore",
            &format!("jr {target}"),
        ] {
            assert!(optimize(&block(other)).is_none(), "{name}: {other}");
        }
        let original = block("jp __eb_label_alias");
        let code = optimize(&original).unwrap();
        assert!(code.contains("_advance"), "{code}");
        let (mut raw, old) =
            fixture.assemble(&format!("skip-{name}"), &(original + HELPER), &storage);
        let (mut opt, new) = fixture.assemble(&format!("moved-{name}"), &(code + HELPER), &storage);
        assert!(new < old);
        for mask in 0..1024 {
            let mut input = [0u8; 15];
            for (i, record) in input.chunks_exact_mut(3).enumerate() {
                record[0] = u8::from(mask & (1 << i) != 0);
                record[1] = u8::from(mask & (32 << i) != 0);
            }
            run(&mut raw, &input);
            run(&mut opt, &input);
            equal(&raw, &opt);
            assert_eq!(opt.a, raw.a);
            assert!(opt.cycles < raw.cycles, "{name}, mask {mask}");
        }
    }
}

#[test]
fn a_preserved_byte_does_not_displace_the_cursor_on_skipped_records() {
    let fixture = Fixture::new();
    let storage = slots(&[("cursor", 0x1000, 2), ("counter", 0x1002, 1)]);
    let mut abi = walk_options();
    abi.spill_webs = true;
    abi.branch_fusion = true;
    abi.call_preserved
        .insert("use_item".into(), BTreeSet::from(["c".into()]));
    // Start with the canonical loop header. Promotion must keep the
    // cursor live even if a single byte survives the call.
    let source = WALK
        .replace("ld (OUTPUT+4),a", "xor a")
        .replace("ld (OUTPUT+1),a", "add a,3\nld (OUTPUT+1),a");
    let body = machine::clean_with_options(&source, &storage, &BTreeSet::new(), &abi);
    let code = machine::finish_transfers(&body, &storage, &BTreeSet::new(), &abi).unwrap_or(body);
    assert!(code.contains("bit 0,(hl)"), "{code}");
    assert!(!code.contains("cp 5"), "{code}");
    assert!(code.contains("ld c,a"), "{code}");
    assert!(!code.contains("(counter)"), "{code}");
    let (mut raw, _) = fixture.assemble("saved", &(source + HELPER), &storage);
    let (mut opt, _) = fixture.assemble("held", &(code + HELPER), &storage);
    for mask in 0..1024 {
        let mut input = [0u8; 15];
        for (i, row) in input.chunks_exact_mut(3).enumerate() {
            row[0] = u8::from(mask & (1 << i) != 0);
            row[1] = u8::from(mask & (32 << i) != 0);
        }
        run(&mut raw, &input);
        run(&mut opt, &input);
        equal(&raw, &opt);
        assert!(opt.cycles < raw.cycles);
    }
}

#[test]
fn a_resident_cursor_still_gets_a_fast_skip_path_when_the_callee_preserves_one_byte() {
    let fixture = Fixture::new();
    let storage = slots(&[("counter", 0x1002, 1)]);
    let mut abi = walk_options();
    abi.spill_webs = true;
    abi.call_preserved.insert(
        "use_item".into(),
        BTreeSet::from(["h".into(), "l".into(), "e".into()]),
    );
    // With the pointer already in HL there are no frame transfers for the
    // pointer. The stride's low byte is free only inside the guarded body.
    let source = WALK
        .replace("    ld (cursor),hl\n", "")
        .replace("    ld hl,(cursor)\n", "")
        .replace("ld (OUTPUT+4),a", "xor a")
        .replace("ld (OUTPUT+1),a", "add a,3\nld (OUTPUT+1),a");
    let helper = "use_item:\ninc hl\nld a,(hl)\ndec hl\nld (OUTPUT),a\nld bc,0\nld d,255\nret\n";
    // Loop rotation can place the index stores on both incoming edges.
    // Their seed can also be shared with an observable initialization.
    let split = source
        .replace(
            "__eb_label_walk:\n    ld (counter),a",
            "ld (OUTPUT+7),a\n    ld (counter),a\n__eb_label_walk:",
        )
        .replace(
            "ld de,3\n    add hl,de\n    ld a,(counter)\n    inc a",
            "ld a,(counter)\n    inc a\n    ld (counter),a\n    ld de,3\n    add hl,de",
        );
    let select = |s: &str| machine::finish_transfers(s, &storage, &BTreeSet::new(), &abi);
    for unsafe_form in [
        split.replacen("ld (counter),a", "ld (OUTPUT+5),a", 1),
        split.replace("inc a\n    ld (counter),a", "inc a\n    ld (OUTPUT+6),a"),
        split.replace("ld (OUTPUT+7),a", "ld a,(INPUT+1)"),
    ] {
        assert!(
            !select(&unsafe_form).is_some_and(|s| s.contains("bit 0,(hl)")),
            "{unsafe_form}"
        );
    }
    for (id, body) in [source, split].into_iter().enumerate() {
        let code = select(&body).unwrap();
        assert!(
            code.contains("bit 0,(hl)") && code.contains("ld e,a"),
            "{code}"
        );
        assert!(
            !code.contains("(counter)") && !code.contains("cp 5"),
            "{code}"
        );
        let (mut raw, before) =
            fixture.assemble(&format!("resident-{id}"), &(body + helper), &storage);
        let (mut opt, after) = fixture.assemble(&format!("split-{id}"), &(code + helper), &storage);
        assert!(after < before);
        for mask in 0..1024 {
            let mut input = [0u8; 15];
            for (i, row) in input.chunks_exact_mut(3).enumerate() {
                row[0] = u8::from(mask & (1 << i) != 0);
                row[1] = u8::from(mask & (32 << i) != 0);
            }
            run(&mut raw, &input);
            run(&mut opt, &input);
            equal(&raw, &opt);
            assert!(opt.cycles < raw.cycles);
        }
    }
}

#[test]
fn guarded_walk_keeps_header_test_when_rotation_is_unsafe() {
    let fixture = Fixture::new();
    let storage = slots(&[("cursor", 0x1000, 2), ("counter", 0x1002, 1)]);
    for (id, source) in [
        WALK.replace("cp 5", "cp 0"),
        WALK.replace("xor a", "ld a,5"),
        WALK.replace("xor a", "ld a,255"),
        // The first decrement wraps to 255 and must fail the header test.
        WALK.replace("inc a", "dec a"),
        // DE is an input on the first iteration, even though the latch
        // overwrites it and later iterations see a constant stride.
        WALK.replace("ld hl,INPUT", "ld de,42\nld hl,INPUT")
            .replace("call use_item", "ld (OUTPUT+5),de\ncall use_item"),
        // The old bound check jumps over this instruction.
        WALK.replace("__eb_label_done:", "ld a,77\n__eb_label_done:"),
    ]
    .into_iter()
    .enumerate()
    {
        let code = machine::finish_transfers(&source, &storage, &BTreeSet::new(), &walk_options())
            .unwrap();
        assert!(code.contains("bit 0,(hl)"), "{code}");
        assert!(code.contains("jr nc,__eb_label_done"), "{code}");
        let (mut raw, _) = fixture.assemble(&format!("before-{id}"), &(source + HELPER), &storage);
        let (mut opt, _) = fixture.assemble(&format!("after-{id}"), &(code + HELPER), &storage);
        for fill in [0, 1, 255] {
            run(&mut raw, &[fill; 15]);
            run(&mut opt, &[fill; 15]);
            equal(&raw, &opt);
        }
    }
}

#[test]
fn guarded_walk_requires_private_disjoint_slots_and_dead_test_results() {
    let storage = slots(&[
        ("cursor", 0x1000, 2),
        ("counter", 0x1002, 1),
        ("high_byte", 0x1001, 1),
        ("word_alias", 0x1001, 2),
    ]);
    let mut abi = walk_options();
    let reject = |source: &str, abi: &machine::MachineOptions, pinned| {
        let result = machine::finish_transfers(source, &storage, &pinned, abi);
        assert!(result.is_none(), "{source}\n{result:?}");
    };
    let byte_test = WALK.replace("rrca\n    jr nc", "or a\n    jr z");
    for source in [
        byte_test.replace("call use_item", "ld (OUTPUT),bc\ncall use_item"),
        byte_test.replace("call use_item", "ld (OUTPUT),a\ncall use_item"),
        byte_test.replace("call use_item", "jr c,__eb_label_next\ncall use_item"),
        byte_test.replace("jr z,__eb_label_next", "jr nc,__eb_label_next"),
        WALK.replace("call use_item", "ld (OUTPUT),a\ncall use_item"),
        WALK.replace("call use_item", "push af\ncall use_item\npop af"),
        WALK.replace("ld (OUTPUT+4),a", "ld a,(counter)\nld (OUTPUT+4),a"),
        WALK.replace("ld (OUTPUT+4),a", "ld a,(high_byte)\nld (OUTPUT+4),a"),
        WALK.replace("ld (OUTPUT+4),a", "ld bc,(word_alias)\nld (OUTPUT+4),bc"),
        WALK.replace("(counter)", "(high_byte)"),
        WALK.replace("call use_item", "jp z,__eb_label_walk\ncall use_item"),
        WALK.replace("call use_item", "ld de,__eb_label_walk\ncall use_item"),
        WALK.replace("call use_item", "ld hl,counter\ncall use_item"),
        WALK.replace("ld de,3", "ld de,(INPUT)"),
        WALK.replace("rrca", "and 3"),
    ] {
        reject(&source, &abi, BTreeSet::new());
    }
    reject(WALK, &abi, BTreeSet::from(["high_byte".to_string()]));
    abi.isolated_frame = false;
    reject(WALK, &abi, BTreeSet::new());
}

#[test]
fn private_scan_counter_reaches_zero_without_changing_observable_indices() {
    let fixture = Fixture::new();
    let storage = slots(&[("cursor", 0x1000, 2), ("counter", 0x1002, 1)]);
    // Exercise both cursor conventions. The addition wraps for the last
    // two rows. Every observable load must still see the ordinary index.
    for (id, source) in [WALK, PRE_INCREMENT].into_iter().enumerate() {
        let source = source
            .replace("ld (OUTPUT+4),a", "xor a")
            .replace("ld (OUTPUT+1),a", "add a,253\nld (OUTPUT+1),a");
        let code = machine::finish_transfers(&source, &storage, &BTreeSet::new(), &walk_options())
            .unwrap();
        assert!(code.contains("ld a,251"), "{code}");
        assert!(code.contains("add a,2"), "{code}");
        assert!(!code.contains("cp 5"), "{code}");
        let (mut raw, old) = fixture.assemble(&format!("index-{id}"), &(source + HELPER), &storage);
        let (mut opt, new) = fixture.assemble(&format!("biased-{id}"), &(code + HELPER), &storage);
        assert!(new < old);
        for mask in 0..1024 {
            let mut input = [0u8; 15];
            for (i, record) in input.chunks_exact_mut(3).enumerate() {
                record[0] = u8::from(mask & (1 << i) != 0);
                record[1] = u8::from(mask & (32 << i) != 0);
            }
            run(&mut raw, &input);
            run(&mut opt, &input);
            equal(&raw, &opt);
            assert!(opt.cycles < raw.cycles, "mask {mask}");
        }
    }
}

#[test]
fn private_scan_counter_converts_only_at_an_early_return() {
    let fixture = Fixture::new();
    let storage = slots(&[("cursor", 0x1000, 2), ("counter", 0x1002, 1)]);
    let mut abi = walk_options();
    abi.return_registers.insert("a".into());
    // Start at a nonzero index and include the largest byte bound.
    let source = WALK
        .replace("xor a", "ld a,250")
        .replace("cp 5", "cp 255")
        .replace("ld (OUTPUT+1),a", "ret")
        .replace("ld (OUTPUT+4),a", "ld a,255");
    let code = machine::finish_transfers(&source, &storage, &BTreeSet::new(), &abi).unwrap();
    assert!(code.contains("ld a,251"), "{code}");
    assert!(code.contains("add a,255"), "{code}");
    let (mut raw, _) = fixture.assemble("first", &(source + HELPER), &storage);
    let (mut opt, _) = fixture.assemble("first-biased", &(code + HELPER), &storage);
    for mask in 0..1024 {
        let mut input = [0u8; 15];
        for (i, record) in input.chunks_exact_mut(3).enumerate() {
            record[0] = u8::from(mask & (1 << i) != 0);
            record[1] = u8::from(mask & (32 << i) != 0);
        }
        run(&mut raw, &input);
        run(&mut opt, &input);
        equal(&raw, &opt);
        assert_eq!(opt.a, raw.a, "mask {mask}");
    }
}

#[test]
fn private_scan_counter_requires_a_closed_body_and_dead_flags() {
    let storage = slots(&[
        ("cursor", 0x1000, 2),
        ("counter", 0x1002, 1),
        ("alias", 0x1002, 2),
        ("adjacent", 0x1001, 1),
    ]);
    let candidate = WALK
        .replace("ld (OUTPUT+4),a", "xor a")
        .replace("ld (OUTPUT+1),a", "add a,10\nld (OUTPUT+1),a");
    for source in [
        candidate.replace("add a,10", "add a,10\nadc a,0"),
        candidate.replace("add a,10", "add a,10\npush af\npop af"),
        candidate.replace(
            "ld a,(counter)\n    add",
            "ld (counter),a\nld a,(counter)\n    add",
        ),
        candidate.replace("call use_item", "ld bc,(alias)\ncall use_item"),
        candidate.replace("call use_item", "ld bc,(adjacent)\ncall use_item"),
        candidate.replace("ld (OUTPUT+2),hl", "adc a,1\nld (OUTPUT+2),hl"),
        candidate.replace("entry:", "entry:\njr z,__eb_label_next"),
        candidate.replace("entry:", "entry:\nld de,__eb_label_next"),
        candidate.replace("call use_item", "other_entry:\ncall use_item"),
        candidate.replace("call use_item", "jp z,unknown_abi\ncall use_item"),
        candidate.replace("add a,10", "jp unknown_abi"),
        // An external tail can still observe carry after a local side exit.
        candidate.replace("add a,10\nld (OUTPUT+1),a", "add a,255\njp escape")
            + "escape:\nld (OUTPUT+1),a\njp unknown_abi\n",
        candidate.replace("call use_item", "call use_item\njp z,escape")
            + "escape:\nld a,(counter)\nret\n",
    ] {
        let result =
            machine::finish_transfers(&source, &storage, &BTreeSet::new(), &walk_options())
                .unwrap_or_else(|| source.clone());
        assert!(result.contains("cp 5"), "{source}\n{result}");
    }
}

#[test]
fn biased_scan_recovers_a_tail_argument_before_passing_it_to_a_known_callee() {
    let fixture = Fixture::new();
    let storage = slots(&[("cursor", 0x1000, 2), ("counter", 0x1002, 1)]);
    let mut abi = walk_options();
    abi.calls.insert(
        "accept".into(),
        machine::CallAbi {
            argument_registers: BTreeSet::from(["a".into(), "h".into(), "l".into()]),
        },
    );
    for (id, tail) in ["jp accept", "ld l,7\nld h,3\njp accept"]
        .into_iter()
        .enumerate()
    {
        let source = WALK
            .replace("ld (OUTPUT+1),a", tail)
            .replace("ld (OUTPUT+4),a", "xor a");
        let code = machine::finish_transfers(&source, &storage, &BTreeSet::new(), &abi).unwrap();
        assert!(code.contains("add a,5"), "{code}");
        let helper = format!("{HELPER}accept:\nld (OUTPUT+1),a\nld (OUTPUT+2),hl\nret\n");
        let (mut raw, _) = fixture.assemble(&format!("accept-{id}"), &(source + &helper), &storage);
        let (mut opt, _) =
            fixture.assemble(&format!("accept-biased-{id}"), &(code + &helper), &storage);
        for hit in 0..=5 {
            let mut input = [0u8; 15];
            for (i, record) in input.chunks_exact_mut(3).enumerate() {
                record[0] = 1;
                record[1] = u8::from(i == hit);
            }
            run(&mut raw, &input);
            run(&mut opt, &input);
            equal(&raw, &opt);
        }
    }
}

#[test]
fn shorter_loop_cannot_move_a_skip_target_out_of_branch_range() {
    let fixture = Fixture::new();
    let storage = slots(&[("cursor", 0x1000, 2), ("counter", 0x1002, 1)]);
    // Only the skip has a relative displacement. It fits before the two
    // stores and two reloads move between the branch and its target.
    let source = WALK
        .replace("jr nc,__eb_label_done", "jp nc,__eb_label_done")
        .replace("jr __eb_label_walk", "jp __eb_label_walk")
        .replace(
            "call use_item",
            &format!("{}call use_item", "nop\n".repeat(108)),
        );
    fixture.assemble("long-body", &(source.clone() + HELPER), &storage);
    assert!(
        machine::finish_transfers(&source, &storage, &BTreeSet::new(), &walk_options()).is_none()
    );
}

#[test]
fn paired_load_at_exit_cannot_hide_an_adjacent_live_counter() {
    let fixture = Fixture::new();
    let storage = slots(&[
        ("cursor", 0x1000, 2),
        ("low_byte", 0x1002, 1),
        ("counter", 0x1003, 1),
    ]);
    let source = WALK.replace(
        "ld (OUTPUT+4),a",
        "ld a,(low_byte)\nld e,a\nld a,(counter)\nld d,a\nld (OUTPUT+4),de",
    );
    let code = machine::finish_transfers(&source, &storage, &BTreeSet::new(), &walk_options())
        .expect("adjacent loads can still be paired");
    assert!(code.contains("ld de,(low_byte)"), "{code}");
    assert!(!code.contains("bit 0,(hl)"), "{code}");
    let (mut raw, _) = fixture.assemble("adjacent", &(source + HELPER), &storage);
    let (mut opt, _) = fixture.assemble("paired", &(code + HELPER), &storage);
    for fill in [0, 1, 255] {
        run(&mut raw, &[fill; 15]);
        run(&mut opt, &[fill; 15]);
        equal(&raw, &opt);
        assert_eq!(opt.memory[0x9015], 5);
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

#[test]
fn final_scan_cleanup_rechecks_the_cursor_store_after_promotion() {
    let fixture = Fixture::new();
    let storage = slots(&[
        ("cursor", 0x1000, 2),
        ("counter", 0x1002, 1),
        ("upper", 0x1001, 1),
    ]);
    let mut abi = walk_options();
    abi.spill_webs = true;
    abi.indexed_addressing = true;
    abi.call_preserved.insert(
        "use_item".into(),
        BTreeSet::from(["h".into(), "l".into(), "e".into()]),
    );
    let helper = "use_item:\ninc hl\nld a,(hl)\ndec hl\nld (OUTPUT),a\nld bc,0\nld d,255\nret\n";
    let source = PRE_INCREMENT
        .replace("    ld hl,(cursor)\n    ld (OUTPUT+2),hl\n", "")
        .replace("ld (OUTPUT+1),a", "add a,5\n    ld (OUTPUT+1),a");
    for (name, body) in [
        ("dead", source.clone()),
        (
            "upper",
            source.replace(
                "call use_item",
                "ld a,(upper)\n    ld (OUTPUT+4),a\n    call use_item",
            ),
        ),
    ] {
        let split = machine::finish_transfers(&body, &storage, &BTreeSet::new(), &abi).unwrap();
        let code =
            machine::hot_words::apply(&split, &storage, &BTreeSet::new(), &abi, &BTreeSet::new())
                .unwrap();
        assert!(!code.contains("ld hl,(cursor)"), "{code}");
        assert_eq!(code.contains("ld (cursor),hl"), name == "upper", "{code}");
        let (mut raw, before) = fixture.assemble(&format!("{name}-in"), &(body + helper), &storage);
        let (mut opt, after) = fixture.assemble(&format!("{name}-out"), &(code + helper), &storage);
        assert!(after < before);
        for mask in 0..1024 {
            let mut input = [0u8; 15];
            for (i, row) in input.chunks_exact_mut(3).enumerate() {
                row[0] = u8::from(mask & (1 << i) != 0);
                row[1] = u8::from(mask & (32 << i) != 0);
            }
            run(&mut raw, &input);
            run(&mut opt, &input);
            equal(&raw, &opt);
            assert!(opt.cycles < raw.cycles);
        }
    }
}
