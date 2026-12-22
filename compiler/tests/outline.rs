//! Explicit size-profile costs include shared leaves and their twelve-cycle tax.
mod support;
use eightbit_c::c99::{self, backend::EmitOptions};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use support::Cpu;
static NEXT: AtomicUsize = AtomicUsize::new(0);
fn source() -> String {
    let mut source = String::from("#include <stdint.h>\nvolatile uint8_t cells[4];\n");
    for n in 0..8 {
        source.push_str(&format!("uint8_t mirror{n}(uint8_t value) {{ cells[0]=value;cells[1]=value;cells[2]=value;cells[3]=value;return (uint8_t)(value^{n}u); }}\n"));
    }
    source
}
fn roots() -> Vec<String> {
    (0..8).map(|n| format!("mirror{n}")).collect()
}
fn field(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|v| v.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    code: usize,
    dir: PathBuf,
}
impl Native {
    fn new(optimized: bool, outline: bool) -> Self {
        Self::compile(
            &source(),
            &roots(),
            optimized,
            outline,
            include_str!("fixtures/outline_handwritten_6502.s"),
        )
    }
    fn compile(
        source: &str,
        roots: &[String],
        optimized: bool,
        outline: bool,
        extra: &str,
    ) -> Self {
        let p = c99::compile(source, &[], roots, optimized).unwrap();
        let original = c99::backend::emit(&p).unwrap();
        assert_eq!(
            original,
            c99::backend::emit_with_options(&p, EmitOptions::default()).unwrap()
        );
        let mut assembly = c99::backend::emit_with_options(
            &p,
            EmitOptions {
                outline,
                ..Default::default()
            },
        )
        .unwrap();
        if outline {
            assert!(
                assembly.contains("jsr __eb_outline_") || assembly.contains("Size tail calls:"),
                "{assembly}"
            );
        } else {
            assert!(!assembly.contains("jsr __eb_outline_"));
        }
        assembly.push_str(
            "\n.segment \"CODE\"\n.export generated_end,__eb_obj_cells\ngenerated_end:\n",
        );
        assembly.push_str(extra);
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/outline-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("native.bin");
        c99::link::build(&assembly, &binary, &p.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin") as u16;
        let symbols: HashMap<String, u16> = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|l| {
                let f: Vec<_> = l.split_whitespace().collect();
                (f.len() == 3 && f[0] == "al").then(|| {
                    (
                        f[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(f[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let mut cpu = Cpu::new(&fs::read(binary).unwrap(), origin);
        let end = field(&manifest, "bss_origin") + field(&manifest, "bss_bytes");
        cpu.allow_user_memory(0x200, end - 0x200).unwrap();
        cpu.memory[0x200..end].fill(0);
        Self {
            code: usize::from(symbols["generated_end"] - origin),
            cpu,
            symbols,
            dir,
        }
    }
    fn call(&mut self, target: &str, n: usize, value: u8) -> (u8, u64, Vec<support::MemoryAccess>) {
        let arg = self.symbols[&format!("mirror{n}__arg0")];
        self.cpu.memory[usize::from(arg)] = value;
        self.cpu.trace_user_memory(true);
        self.cpu.call(self.symbols[target], &[]).unwrap();
        let base = self.symbols["__eb_obj_cells"];
        assert_eq!(
            &self.cpu.memory[usize::from(base)..usize::from(base) + 4],
            &[value; 4]
        );
        let accesses = self
            .cpu
            .memory_accesses()
            .iter()
            .copied()
            .filter(|a| match a {
                support::MemoryAccess::Read { address, .. }
                | support::MemoryAccess::Write { address, .. } => {
                    (*address >= base) && (*address < base + 4)
                }
            })
            .collect();
        (
            self.cpu.memory[usize::from(self.symbols[&format!("mirror{n}__result")])],
            self.cpu.last_cycles(),
            accesses,
        )
    }
}

#[test]
fn tail_calls_match_handwritten_call_return_flags_registers_and_accesses() {
    let mut source = String::from("#include <cc8b.h>\nvolatile uint8_t cells[4];\nuint8_t tail_flags[4];\nvoid tail_leaf(uint8_t value) {\n");
    // Keep a real call boundary and exercise every byte, including all flags
    // produced by the arithmetic. The independent wrapper keeps JSR/RTS.
    for i in 0..48 {
        source.push_str(&format!(
            "cells[{}]=(uint8_t)(value ^ {}u);\n",
            i % 4,
            i * 5
        ));
    }
    source.push_str(
        "tail_flags[0]=value;\n}\nvoid tail_entry(uint8_t value) { tail_leaf(value); }\n",
    );
    let hand = r#"
.segment "CODE"
.export hand_tail_entry,hand_tail_entry_end,test_tail,test_hand_tail
hand_tail_entry:
    lda tail_entry__arg0
    sta tail_leaf__arg0
    jsr __eb_fn_tail_leaf
    rts
hand_tail_entry_end:
test_tail:
    lda __eb_obj_tail_flags+3
    and #$f7
    pha
    plp
    ldx #$55
    ldy #$aa
    jsr __eb_fn_tail_entry
    jmp tail_capture_state
test_hand_tail:
    lda __eb_obj_tail_flags+3
    and #$f7
    pha
    plp
    ldx #$55
    ldy #$aa
    jsr hand_tail_entry
tail_capture_state:
    sta __eb_obj_tail_flags
    stx __eb_obj_tail_flags+1
    sty __eb_obj_tail_flags+2
    php
    pla
    sta __eb_obj_tail_flags+3
    rts
"#;
    let mut native = Native::compile(
        &source,
        &["tail_entry".into(), "tail_leaf".into()],
        true,
        true,
        hand,
    );
    let assembly = fs::read_to_string(native.dir.join("native.asm")).unwrap();
    assert!(
        assembly.contains("    jmp __eb_fn_tail_leaf\n"),
        "{assembly}"
    );
    let argument = usize::from(native.symbols["tail_entry__arg0"]);
    let flags = usize::from(native.symbols["tail_flags"]);
    let cells = usize::from(native.symbols["__eb_obj_cells"]);
    for value in 0..=255u8 {
        for status in 0..=255u8 {
            let mut outcomes = Vec::new();
            for entry in ["test_tail", "test_hand_tail"] {
                native.cpu.memory[argument] = value;
                native.cpu.memory[flags + 3] = status;
                native.cpu.trace_user_memory(true);
                native.cpu.call(native.symbols[entry], &[]).unwrap();
                let accesses: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|access| {
                        let address = match access {
                            support::MemoryAccess::Read { address, .. }
                            | support::MemoryAccess::Write { address, .. } => usize::from(*address),
                        };
                        (cells..cells + 4).contains(&address)
                    })
                    .collect();
                outcomes.push((
                    native.cpu.memory[flags..flags + 4].to_vec(),
                    accesses,
                    native.cpu.last_cycles(),
                ));
            }
            assert_eq!(outcomes[0].0, outcomes[1].0, "A/X/Y/P for {value}");
            assert_eq!(
                outcomes[0].1, outcomes[1].1,
                "volatile accesses for {value}"
            );
            // The generated test thunk has one extra JMP (three cycles), leaving
            // a six-cycle net difference from the nine-cycle terminal-call gain.
            assert_eq!(outcomes[0].2 + 6, outcomes[1].2);
        }
    }
}
#[test]
fn a_checked_entry_keeps_shared_leaves_and_traps_before_the_store() {
    let mut source = source();
    source.push_str("void guarded(uint8_t i) { /*@ assert(i < 4u); @*/ cells[i] = 77u; }");
    let mut entries = roots();
    entries.push("guarded".into());
    let base = Native::compile(&source, &entries, true, false, "");
    let mut size = Native::compile(&source, &entries, true, true, "");
    assert!(size.code < base.code);
    let entry = size.symbols["guarded"];
    let argument = usize::from(size.symbols["guarded__arg0"]);
    let cells = usize::from(size.symbols["__eb_obj_cells"]);
    let site = usize::from(size.symbols["__eb_contract_site"]);
    for i in 0..4 {
        size.cpu.memory[argument] = i;
        size.cpu.call(entry, &[]).unwrap();
        assert_eq!(size.cpu.memory[cells + usize::from(i)], 77);
    }
    size.cpu.memory[argument] = 4;
    let error = size.cpu.call(entry, &[]).unwrap_err();
    assert!(error.contains("unsupported opcode $00"), "{error}");
    assert_eq!(&size.cpu.memory[site..site + 2], &[1, 0]);
    assert_eq!(&size.cpu.memory[cells..cells + 4], &[77; 4]);
}

#[test]
fn same_abi_costs_include_all_helpers_and_execute_every_byte() {
    let mut csv = String::from("mode,profile,code_bytes,cycles_per_call_min,cycles_per_call_max\n");
    for optimized in [false, true] {
        let mut base = Native::new(optimized, false);
        let mut size = Native::new(optimized, true);
        let hand_bytes = usize::from(size.symbols["hand_end"] - size.symbols["hand_begin"]);
        let mut ranges = [(u64::MAX, 0u64); 3];
        for n in 0..8 {
            for value in 0..=255u8 {
                let b = base.call(&format!("mirror{n}"), n, value);
                let s = size.call(&format!("mirror{n}"), n, value);
                let h = size.call(&format!("hand{n}"), n, value);
                assert_eq!(b.0, value ^ (n as u8));
                assert_eq!(s.0, b.0);
                assert_eq!(h.0, b.0);
                assert_eq!(s.2, b.2);
                assert_eq!(h.2, b.2);
                for (range, cycles) in ranges.iter_mut().zip([b.1, s.1, h.1]) {
                    range.0 = range.0.min(cycles);
                    range.1 = range.1.max(cycles);
                }
            }
        }
        assert!(size.code < base.code);
        if optimized {
            // Retaining the private argument in A removes four reloads per
            // routine. All volatile writes above still match the hand trace.
            // The first site falls through to the shared terminal store.
            // The other seven sites each pay for a three-cycle JMP.
            assert_eq!(base.code, 166);
            assert_eq!(size.code, 79);
            assert_eq!(hand_bytes, 86);
            assert_eq!(ranges, [(30, 32), (42, 47), (42, 44)]);
        }
        for (profile, bytes, range) in [
            ("default", base.code, ranges[0]),
            ("outline", size.code, ranges[1]),
            ("hand", hand_bytes, ranges[2]),
        ] {
            csv.push_str(&format!(
                "{}, {profile},{bytes},{},{}\n",
                if optimized { "optimized" } else { "raw" },
                range.0,
                range.1
            ));
        }
        fs::write(size.dir.join("costs.csv"), &csv).unwrap();
    }
    println!("{csv}12,288 native calls across raw/optimized/default/outlined/hand");
}

// Independent binary-add/half-carry and Z80 post-add decimal correction. This
// preserves the public all-byte contract, not just valid decimal digits.
fn bcd_reference(a: u32, b: u32) -> u32 {
    let mut carry = 0u16;
    let mut result = 0u32;
    for byte in 0..4 {
        let x = ((a >> (8 * byte)) & 255) as u16;
        let y = ((b >> (8 * byte)) & 255) as u16;
        let sum = x + y + carry;
        let raw = sum & 255;
        let low = ((x ^ y ^ raw) & 16) != 0 || (raw & 15) > 9;
        let high = sum > 255 || raw > 0x99;
        let correction = if low { 6 } else { 0 } | if high { 0x60 } else { 0 };
        result |= u32::from((raw + correction) & 255) << (8 * byte);
        carry = u16::from(high);
    }
    result
}
#[test]
fn outlined_arithmetic_preserves_live_carry_and_runtime_saved_status() {
    let mut source = String::from("#include <cc8b.h>\nvolatile uint8_t cells[4];\n");
    let mut roots = Vec::new();
    for n in 0..8 {
        roots.push(format!("sum{n}"));
        roots.push(format!("decimal{n}"));
        source.push_str(&format!("uint32_t sum{n}(uint32_t a,uint32_t b){{uint32_t r=a+b;cells[0]=(uint8_t)r;return r^{n}u;}}\nuint32_t decimal{n}(uint32_t a,uint32_t b){{uint32_t r=eb_bcd_add32(a,b);cells[0]=(uint8_t)r;return r^{n}u;}}\n"));
    }
    let mut calls = 0u64;
    for optimized in [false, true] {
        for outlined in [false, true] {
            let mut native = Native::compile(&source, &roots, optimized, outlined, "");
            let assembly = fs::read_to_string(native.dir.join("native.asm")).unwrap();
            assert!(assembly.contains("__eb_bcd_add_byte:\n"));
            if outlined {
                assert!(assembly.contains("Stack bound including entry"));
                assert!(!assembly.contains("outlining declined"));
            }
            for case in 0..=65535u32 {
                let a = ((case & 255) << 8) | 0x99;
                let b = ((case >> 8) << 8) | 1;
                let arithmetic_a = case.wrapping_mul(0x10001);
                let arithmetic_b = case.wrapping_mul(0x1ffff).wrapping_add(0x7fffffff);
                for (kind, a, b, expected) in [
                    ("decimal", a, b, bcd_reference(a, b)),
                    (
                        "sum",
                        arithmetic_a,
                        arithmetic_b,
                        arithmetic_a.wrapping_add(arithmetic_b),
                    ),
                ] {
                    let n = (case & 7) as usize;
                    let name = format!("{kind}{n}");
                    for (arg, value) in [a, b].into_iter().enumerate() {
                        let at = usize::from(native.symbols[&format!("{name}__arg{arg}")]);
                        native.cpu.memory[at..at + 4].copy_from_slice(&value.to_le_bytes());
                    }
                    native.cpu.call(native.symbols[&name], &[]).unwrap();
                    let at = usize::from(native.symbols[&format!("{name}__result")]);
                    let actual =
                        u32::from_le_bytes(native.cpu.memory[at..at + 4].try_into().unwrap());
                    assert_eq!(
                        actual,
                        expected ^ (n as u32),
                        "{optimized}/{outlined}/{name}/{a:08x}/{b:08x}"
                    );
                    calls += 1;
                }
            }
            let mut state = 0x12345678u32;
            for _ in 0..4096 {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let a = state;
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let b = state;
                let name = "decimal0";
                for (arg, value) in [a, b].into_iter().enumerate() {
                    let at = usize::from(native.symbols[&format!("{name}__arg{arg}")]);
                    native.cpu.memory[at..at + 4].copy_from_slice(&value.to_le_bytes());
                }
                native.cpu.call(native.symbols[name], &[]).unwrap();
                let at = usize::from(native.symbols["decimal0__result"]);
                assert_eq!(
                    u32::from_le_bytes(native.cpu.memory[at..at + 4].try_into().unwrap()),
                    bcd_reference(a, b)
                );
                calls += 1;
            }
        }
    }
    assert_eq!(calls, 540672);
    println!("{calls} arithmetic/BCD native calls, exhaustive incoming-carry byte pairs plus full-width randoms");
}

#[test]
fn extra_jsr_preserves_all_registers_and_status_bits() {
    let mut normal = Native::new(true, false);
    let mut outlined = Native::new(true, true);
    for value in 0..=255u8 {
        for status in 0..=255u8 {
            let expected = [
                value,
                0x55,
                0xaa,
                (status & 0x4d) | 0x30 | (value & 0x80) | if value == 0 { 2 } else { 0 },
            ];
            for (native, entry) in [
                (&mut normal, "flags_generated"),
                (&mut outlined, "flags_generated"),
            ] {
                let at = usize::from(native.symbols["__eb_obj_cells"]);
                let arg = usize::from(native.symbols["mirror0__arg0"]);
                native.cpu.memory[at + 1] = status;
                native.cpu.memory[arg] = value;
                native.cpu.call(native.symbols[entry], &[]).unwrap();
                assert_eq!(
                    &native.cpu.memory[at..at + 4],
                    &expected,
                    "{value:02x}/{status:02x}"
                );
            }
            let at = usize::from(outlined.symbols["__eb_obj_cells"]);
            let arg = usize::from(outlined.symbols["mirror0__arg0"]);
            outlined.cpu.memory[at + 1] = status;
            outlined.cpu.memory[arg] = value;
            outlined
                .cpu
                .call(outlined.symbols["flags_hand"], &[])
                .unwrap();
            assert_eq!(&outlined.cpu.memory[at..at + 4], &expected);
        }
    }
    println!("196608 native calls: every A byte and status byte, generated/default/outlined/hand");
}
