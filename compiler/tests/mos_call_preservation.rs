//! Execute real selected 6502 callers and nested callees, including outlined
//! tail jumps. The captured byte and ordered volatile accesses are observable.
mod support;
use eightbit_c::c99::{self, backend::EmitOptions};
use std::{collections::BTreeMap, fs, path::Path};
use support::{Cpu, MemoryAccess};

const SOURCE: &str = r#"
#include <stdint.h>
volatile uint8_t port, output;
static void leaf(void) { port = (uint8_t)(port ^ 0x81u); }
static void relay(void) { leaf(); }
uint8_t entry(uint8_t x) {
    uint8_t saved = (uint8_t)(x ^ 0x42u);
    relay();
    output = saved;
    return port;
}
"#;

#[test]
fn a_private_snapshot_survives_a_nested_call_and_public_memory_is_reloaded() {
    let program = c99::compile(SOURCE, &[], &["entry".into()], false).unwrap();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "target/mos-call-preservation-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    let mut sizes = [0; 2];
    for outline in [false, true] {
        for enabled in [false, true] {
            let assembly = c99::backend::emit_with_options(
                &program,
                EmitOptions {
                    outline,
                    register_allocation: enabled,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(
                assembly.contains("; call-preservation entry:"),
                enabled,
                "{assembly}"
            );
            if outline {
                assert!(assembly.contains("jmp __eb_fn_leaf"), "{assembly}");
            }
            let path = dir.join(format!("{outline}-{enabled}.bin"));
            c99::link::build(&assembly, &path, &program.roots).unwrap();
            let manifest = fs::read_to_string(path.with_extension("json")).unwrap();
            let origin = manifest
                .lines()
                .find_map(|line| {
                    line.trim()
                        .strip_prefix("\"rom_origin\": ")?
                        .trim_end_matches(',')
                        .parse::<u16>()
                        .ok()
                })
                .unwrap();
            let labels: BTreeMap<String, u16> = fs::read_to_string(path.with_extension("lbl"))
                .unwrap()
                .lines()
                .filter_map(|line| {
                    let mut parts = line.split_whitespace();
                    if parts.next()? != "al" {
                        return None;
                    }
                    let at = u16::from_str_radix(parts.next()?, 16).ok()?;
                    Some((parts.next()?.trim_start_matches('.').to_owned(), at))
                })
                .collect();
            let bytes = fs::read(path).unwrap();
            sizes[usize::from(enabled)] = bytes.len();
            let mut cpu = Cpu::new(&bytes, origin);
            cpu.allow_user_memory(0x200, usize::from(origin) - 0x200)
                .unwrap();
            cpu.trace_user_memory(true);
            let port = labels["port"];
            let output = labels["output"];
            for x in 0..=255u8 {
                for value in 0..=255u8 {
                    cpu.memory[usize::from(labels["entry__arg0"])] = x;
                    cpu.memory[usize::from(port)] = value;
                    cpu.call(labels["entry"], &[]).unwrap();
                    let saved = x ^ 0x42;
                    let updated = value ^ 0x81;
                    assert_eq!(cpu.memory[usize::from(labels["entry__result"])], updated);
                    assert_eq!(cpu.memory[usize::from(output)], saved);
                    let mut accesses = cpu.memory_accesses().iter().copied().filter(|access| {
                        let (MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. }) = access;
                        *address == port || *address == output
                    });
                    assert!(
                        accesses.by_ref().eq([
                            MemoryAccess::Read {
                                address: port,
                                value
                            },
                            MemoryAccess::Write {
                                address: port,
                                value: updated
                            },
                            MemoryAccess::Write {
                                address: output,
                                value: saved
                            },
                            MemoryAccess::Read {
                                address: port,
                                value: updated
                            },
                        ]),
                        "x={x}, port={value}"
                    );
                }
            }
        }
        assert!(sizes[1] < sizes[0], "{sizes:?}");
    }
    fs::remove_dir_all(dir).unwrap();
}
