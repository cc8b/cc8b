//! Proven disjoint aggregate copies versus unchanged snapshot lowering,
//! independent host C, guarded machine execution and handwritten assembly.
mod support;
use eightbit_c::c99::{self, backend::EmitOptions, ir::Program};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
const BASE: usize = 0x9000;
const EXTENT: usize = 1024;

fn directory(kind: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "aggregate-copy-{}-{}-{kind}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&p).unwrap();
    p
}
fn run(command: &mut Command) -> Vec<u8> {
    let r = command.output().unwrap();
    assert!(
        r.status.success(),
        "{command:?}: {}\n{}",
        String::from_utf8_lossy(&r.stdout),
        String::from_utf8_lossy(&r.stderr)
    );
    r.stdout
}
fn field(s: &str, key: &str) -> usize {
    s.lines()
        .find_map(|s| {
            s.trim()
                .strip_prefix(&format!("\"{key}\": "))
                .map(|s| s.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    program: Program,
    assembly: String,
    code: usize,
}
impl Native {
    fn new(program: &Program, enabled: bool, extra: &str) -> Self {
        let assembly = c99::backend::emit_with_options(
            program,
            EmitOptions {
                aggregate_copy: enabled,
                ..EmitOptions::default()
            },
        )
        .unwrap();
        let linked = format!(
            "{assembly}\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n{extra}"
        );
        let dir = directory("native");
        let binary = dir.join("program.bin");
        c99::link::build(&linked, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let symbols: HashMap<String, u16> = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|s| {
                let w: Vec<_> = s.split_whitespace().collect();
                (w.len() == 3 && w[0] == "al").then(|| {
                    (
                        w[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(w[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let image = fs::read(binary).unwrap();
        assert!(origin + image.len() < BASE);
        let mut cpu = Cpu::new(&image, origin as u16);
        let end = field(&manifest, "bss_origin") + field(&manifest, "bss_bytes");
        cpu.allow_user_memory(0x200, end - 0x200).unwrap();
        cpu.memory[0x200..end].fill(0);
        let data = fs::read(dir.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        cpu.allow_user_memory(BASE as u16, EXTENT).unwrap();
        let code = usize::from(symbols["generated_end"]) - origin;
        Self {
            cpu,
            symbols,
            program: program.clone(),
            assembly,
            code,
        }
    }
    fn call(&mut self, entry: &str, name: &str, args: &[u32]) -> u32 {
        let function = self
            .program
            .functions
            .iter()
            .find(|f| f.name == name)
            .unwrap();
        assert_eq!(function.params.len(), args.len());
        for (index, (&value, &local)) in args.iter().zip(&function.params).enumerate() {
            let at = usize::from(self.symbols[&format!("{name}__arg{index}")]);
            let size = usize::from(function.locals[local].size);
            self.cpu.memory[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
        self.cpu.call(self.symbols[entry], &[]).unwrap();
        let width = function.return_type.map_or(0, |t| usize::from(t.size));
        let at = usize::from(self.symbols[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..width].copy_from_slice(&self.cpu.memory[at..at + width]);
        u32::from_le_bytes(bytes)
    }
}
fn hosts(source: &str) -> Vec<Vec<u8>> {
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|c| {
            Command::new(c).arg("--version").output().is_ok_and(|r| {
                r.status.success()
                    && !String::from_utf8_lossy(&r.stdout)
                        .to_lowercase()
                        .contains("clang")
            })
        })
        .expect("independent aggregate tests require GNU GCC and Clang");
    let dir = directory("host");
    let c = dir.join("program.c");
    fs::write(&c, source).unwrap();
    ["clang", gcc]
        .into_iter()
        .map(|compiler| {
            let out = dir.join(compiler);
            run(Command::new(compiler)
                .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
                .arg(&c)
                .arg("-o")
                .arg(&out));
            run(&mut Command::new(out))
        })
        .collect()
}
fn contents(row: usize, byte: usize) -> u8 {
    (row as u8)
        .wrapping_mul(61)
        .wrapping_add((byte as u8).wrapping_mul(37))
        .wrapping_add(11)
}
fn source(width: usize) -> String {
    let rows = (0..7)
        .map(|r| {
            format!(
                "{{{{{}}}}}",
                (0..width)
                    .map(|i| format!("{}u", contents(r, i)))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let selectors = (0..21)
        .map(|i| format!("{{{}u,251u,250u,249u,248u,247u}}", i % 7))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"
#include <stdint.h>
typedef struct {{ uint8_t bytes[{width}]; }} block_t;
static const block_t profiles[7]={{{rows}}};
static const uint8_t selectors[21][6]={{{selectors}}};
block_t output;
void copy_fixed(void) {{ output=profiles[1]; }}
uint8_t copy_selected(uint8_t selector) {{
    uint8_t index=(uint8_t)(selector&0x7fu);
    if(index>=21u)return 0u;
    output=profiles[selectors[index][0]];
    return 1u;
}}
"#
    )
}

#[test]
fn guarded_readonly_table_copies_match_hosts_and_original_snapshots() {
    for width in [5, 7, 8, 9, 12, 14, 16, 255, 256, 257] {
        let source = source(width);
        let program = c99::compile(&source, &[], &["copy_selected".into()], true).unwrap();
        let mut native = [
            Native::new(&program, false, ""),
            Native::new(&program, true, ""),
        ];
        assert!(native[1].code < native[0].code, "width {width}");
        let mut expected = Vec::new();
        for selector in 0u32..256 {
            let index = (selector as u8 & 127) as usize;
            let valid = index < 21;
            let bytes: Vec<_> = (0..width)
                .map(|i| if valid { contents(index % 7, i) } else { 0xa5 })
                .collect();
            expected.push(u8::from(valid));
            expected.extend(&bytes);
            for n in &mut native {
                let output = usize::from(n.symbols["output"]);
                n.cpu.memory[output..output + width].fill(0xa5);
                assert_eq!(
                    n.call("copy_selected", "copy_selected", &[selector]),
                    u32::from(valid)
                );
                assert_eq!(&n.cpu.memory[output..output + width], bytes);
                let input = usize::from(n.symbols["profiles"]);
                for row in 0..7 {
                    for byte in 0..width {
                        assert_eq!(
                            n.cpu.memory[input + row * width + byte],
                            contents(row, byte)
                        );
                    }
                }
            }
        }
        for actual in hosts(&format!(
            r#"{source}
#include <stdio.h>
int main(void) {{ uint16_t selector,i; for(selector=0;selector<256u;++selector) {{
    for(i=0;i<{width}u;++i)output.bytes[i]=0xa5u;
    putchar(copy_selected((uint8_t)selector));for(i=0;i<{width}u;++i)putchar(output.bytes[i]);
}} return 0; }}
"#
        )) {
            assert_eq!(actual, expected);
        }
        eprintln!(
            "readonly aggregate width {width}: CODE {} -> {}",
            native[0].code, native[1].code
        );
    }
}

#[test]
fn bounded_mutable_records_copy_both_ways_across_a_page() {
    let source = r#"
        #include <stdint.h>
        typedef struct { uint8_t bytes[7]; } Record;
        typedef struct { Record slots[38], current; } Records;
        Records records;
        void read_slot(uint8_t slot) {
            if (slot >= 38u) return;
            records.current = records.slots[slot];
        }
        void write_slot(uint8_t slot) {
            if (slot >= 38u) return;
            records.slots[slot] = records.current;
        }
    "#;
    let program = c99::compile(
        source,
        &[],
        &["read_slot".into(), "write_slot".into()],
        true,
    )
    .unwrap();
    let mut baseline = Native::new(&program, false, "");
    let mut trial = Native::new(&program, true, "");
    assert!(trial.code < baseline.code, "{}", trial.assembly);
    for name in ["read_slot", "write_slot"] {
        for slot in 0..=255usize {
            let bytes: Vec<_> = (0..39 * 7).map(|i| (i * 37 + slot) as u8).collect();
            let mut expected = bytes.clone();
            if slot < 38 {
                let (from, to) = if name == "read_slot" {
                    (slot, 38)
                } else {
                    (38, slot)
                };
                expected.copy_within(from * 7..from * 7 + 7, to * 7);
            }
            for native in [&mut baseline, &mut trial] {
                let start = usize::from(native.symbols["records"]);
                native.cpu.memory[start..start + bytes.len()].copy_from_slice(&bytes);
                native.call(name, name, &[slot as u32]);
                assert_eq!(
                    native.cpu.memory[start..start + bytes.len()],
                    expected,
                    "{name} {slot}"
                );
            }
        }
    }
}

#[test]
fn disjoint_fixed_copy_beats_independent_pointer_copy_in_bytes_and_cycles() {
    let program = c99::compile(&source(16), &[], &["copy_fixed".into()], true).unwrap();
    let extra = include_str!("fixtures/aggregate_copy_handwritten_6502.s");
    let mut baseline = Native::new(&program, false, extra);
    let mut native = Native::new(&program, true, extra);
    let mut cycles = Vec::new();
    for (n, entry) in [(&mut baseline, "copy_fixed"), (&mut native, "copy_fixed")] {
        let at = usize::from(n.symbols["output"]);
        n.cpu.memory[at..at + 16].fill(0xa5);
        n.call(entry, "copy_fixed", &[]);
        assert_eq!(
            &n.cpu.memory[at..at + 16],
            (0..16).map(|i| contents(1, i)).collect::<Vec<_>>()
        );
        cycles.push(n.cpu.last_cycles());
    }
    native.call("hand_copy_fixed", "copy_fixed", &[]);
    cycles.push(native.cpu.last_cycles());
    assert_eq!(
        native.symbols["hand_copy_fixed_end"] - native.symbols["hand_copy_fixed"],
        22
    );
    assert_eq!(
        native.symbols["hand_copy_loop_end"] - native.symbols["hand_copy_loop"],
        22
    );
    // The direct loop needs only X. The reference uses 22 bytes of setup
    // and the 22-byte pointer helper checked above.
    assert_eq!(native.code, 12);
    assert!(!native.assembly.contains("jsr __eb_copy"));
    assert!(cycles[1] < cycles[2], "{cycles:?}");
    assert!(cycles[1] < cycles[0]);
    eprintln!(
        "fixed aggregate CODE {} -> {}; cycles [snapshot,coalesced,hand] {cycles:?}",
        baseline.code, native.code
    );
}

#[test]
fn direct_copies_handle_counter_boundaries_without_changing_neighbors() {
    for width in [5usize, 8, 9, 127, 128, 129, 255, 256, 257] {
        let input = format!(
            "#include <stdint.h>\ntypedef struct {{uint8_t a[{width}];}} item;\n\
             item buffer[4]; void move_item(void) {{ buffer[2] = buffer[1]; }}"
        );
        let p = c99::compile(&input, &[], &["move_item".into()], true).unwrap();
        let mut n = Native::new(&p, true, "");
        let at = usize::from(n.symbols["buffer"]);
        let mut expected: Vec<u8> = (0..width * 4)
            .map(|i| (i.wrapping_mul(53) ^ (i / 19)) as u8)
            .collect();
        n.cpu.memory[at..at + expected.len()].copy_from_slice(&expected);
        expected.copy_within(width..width * 2, width * 2);
        n.call("move_item", "move_item", &[]);
        assert_eq!(
            &n.cpu.memory[at..at + expected.len()],
            expected,
            "width {width}"
        );
        // A terminal transfer may fall directly through to the helper.
        assert_eq!(
            n.assembly.contains("__eb_copy:\n"),
            width > 256,
            "width {width}"
        );
        assert!(!n.assembly.contains("__eb_copy_small:"), "width {width}");
    }
}

#[test]
fn independent_record_copies_share_a_countdown_until_a_conflict_or_branch_limit() {
    let independent: Vec<_> = (0..21).map(|i| (i + 24, i)).collect();
    for (moves, barrier, loops) in [
        (independent.as_slice(), None, 2),
        (&[(1, 0), (2, 0), (3, 4)][..], None, 1),
        (&[(1, 0), (2, 1), (3, 4)][..], None, 2),
        (&[(1, 0), (0, 2), (3, 4)][..], None, 2),
        (&[(1, 0), (1, 2), (3, 4)][..], None, 2),
        (&[(1, 0), (2, 3), (4, 5)][..], Some(1), 2),
    ] {
        let mut source = String::from(
            "#include <stdint.h>\ntypedef struct {uint8_t data[13];} Record;\n\
             Record bank[46]; volatile uint8_t port; void move_all(void) {\n",
        );
        let mut expected: Vec<u8> = (0..46 * 13).map(|i| (i * 77 + i / 13 + 9) as u8).collect();
        let before = expected.clone();
        for (at, &(dst, src)) in moves.iter().enumerate() {
            if barrier == Some(at) {
                source.push_str("port=bank[1].data[0];\n");
            }
            source.push_str(&format!("bank[{dst}]=bank[{src}];\n"));
            expected.copy_within(13 * src..13 * (src + 1), 13 * dst);
        }
        source.push('}');
        let p = c99::compile(&source, &[], &["move_all".into()], true).unwrap();
        let mut native = Native::new(&p, true, "");
        let start = usize::from(native.symbols["bank"]);
        native.cpu.memory[start..start + before.len()].copy_from_slice(&before);
        native.call("move_all", "move_all", &[]);
        assert_eq!(
            &native.cpu.memory[start..start + before.len()],
            expected,
            "{source}"
        );
        if barrier.is_some() {
            assert_eq!(
                native.cpu.memory[usize::from(native.symbols["port"])],
                before[0]
            );
        }
        assert_eq!(
            native.assembly.matches("ldx #12\n").count(),
            loops,
            "{source}"
        );
    }
}

#[test]
fn aggregate_call_results_preserve_public_storage_and_volatile_store_order() {
    for width in [3, 5, 7, 8, 9, 128, 129] {
        let source = format!(
            r#"
            #include <stdint.h>
            typedef struct {{ uint8_t data[{width}]; }} record;
            record output;
            record make_record(uint8_t seed) {{
                record result;
                uint8_t i;
                for (i=0; i<{width}u; ++i) result.data[i]=(uint8_t)(seed+i);
                return result;
            }}
            void save(uint8_t seed) {{ output=make_record(seed); }}
            void observe(uint8_t seed) {{ *(volatile record *)&output=make_record(seed); }}
            "#
        );
        let program = c99::compile(&source, &[], &[], true).unwrap();
        let mut native = Native::new(&program, true, "");
        let baseline = Native::new(&program, false, "");
        let selected = native.assembly.matches("lda make_record__result,x").count();
        assert_eq!(selected, usize::from(width <= 128), "width {width}");
        if width <= 128 {
            assert!(native.code < baseline.code);
        }
        let out = usize::from(native.symbols["output"]);
        let result = usize::from(native.symbols["make_record__result"]);
        native.cpu.trace_user_memory(true);
        for seed in [0u8, 63, 255] {
            let bytes = (0..width)
                .map(|i| seed.wrapping_add(i as u8))
                .collect::<Vec<_>>();
            for entry in ["save", "observe"] {
                native.cpu.memory[out..out + width].fill(0xa5);
                native.call(entry, entry, &[u32::from(seed)]);
                assert_eq!(&native.cpu.memory[out..out + width], bytes);
                assert_eq!(&native.cpu.memory[result..result + width], bytes);
                if entry == "observe" {
                    let writes = native.cpu.memory_accesses().iter().filter_map(|a| {
                        let MemoryAccess::Write { address, .. } = a else {
                            return None;
                        };
                        let at = usize::from(*address);
                        (out..out + width).contains(&at).then_some(at)
                    });
                    assert!(writes.eq(out..out + width), "volatile width {width}");
                }
            }
        }
    }
}

#[test]
fn unknown_and_volatile_copies_keep_overlap_wrap_and_access_order() {
    let source = r#"
#include <stdint.h>
typedef struct {uint8_t bytes[12];} block_t;
void unknown(const block_t *p,block_t *q){*q=*p;}
void observed(const volatile block_t *p,volatile block_t *q){*q=*p;}
"#;
    let program = c99::compile(source, &[], &[], true).unwrap();
    let baseline = Native::new(&program, false, "");
    let mut native = Native::new(&program, true, "");
    assert_eq!(baseline.assembly, native.assembly);
    native.cpu.allow_user_memory(0xfff8, 8).unwrap();
    native.cpu.allow_user_memory(0, 4).unwrap();
    native.cpu.trace_user_memory(true);
    for (source, target) in [
        (0x9020u16, 0x9020u16),
        (0x9020, 0x9021),
        (0x9021, 0x9020),
        (0x9020, 0x902b),
        (0x902b, 0x9020),
        (0xfff8, 0x9020),
        (0x9020, 0xfff8),
    ] {
        for seed in 0u16..256 {
            for name in ["unknown", "observed"] {
                for i in 0..EXTENT {
                    native.cpu.memory[BASE + i] =
                        (i as u8).wrapping_mul(17).wrapping_add(seed as u8);
                }
                for i in 0..12u16 {
                    native.cpu.memory[usize::from(0xfff8u16.wrapping_add(i))] =
                        (i as u8).wrapping_mul(31).wrapping_add(seed as u8);
                }
                let bytes: Vec<_> = (0..12u16)
                    .map(|i| native.cpu.memory[usize::from(source.wrapping_add(i))])
                    .collect();
                let before = native.cpu.memory.clone();
                native.call(name, name, &[u32::from(source), u32::from(target)]);
                for (i, &value) in bytes.iter().enumerate() {
                    assert_eq!(
                        native.cpu.memory[usize::from(target.wrapping_add(i as u16))],
                        value
                    );
                }
                for at in (BASE..BASE + EXTENT).chain(0xfff8..0x10000).chain(0..4) {
                    let output = (0..12u16).position(|i| usize::from(target.wrapping_add(i)) == at);
                    assert_eq!(
                        native.cpu.memory[at],
                        output.map_or(before[at], |i| bytes[i])
                    );
                }
                if name == "observed" {
                    let is_region = |at: u16| {
                        (BASE..BASE + EXTENT).contains(&usize::from(at))
                            || !(4..0xfff8).contains(&at)
                    };
                    let actual: Vec<_> = native
                        .cpu
                        .memory_accesses()
                        .iter()
                        .copied()
                        .filter(|a| {
                            is_region(match a {
                                MemoryAccess::Read { address, .. }
                                | MemoryAccess::Write { address, .. } => *address,
                            })
                        })
                        .collect();
                    let expected: Vec<_> =
                        bytes
                            .iter()
                            .enumerate()
                            .map(|(i, &value)| MemoryAccess::Read {
                                address: source.wrapping_add(i as u16),
                                value,
                            })
                            .chain(bytes.iter().enumerate().map(|(i, &value)| {
                                MemoryAccess::Write {
                                    address: target.wrapping_add(i as u16),
                                    value,
                                }
                            }))
                            .collect();
                    assert_eq!(actual, expected);
                }
            }
        }
    }
}
