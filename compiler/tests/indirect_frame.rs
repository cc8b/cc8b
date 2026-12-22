//! Native 6502 direct frame pointers must retain the original source and
//! destination snapshots, including when Y crosses a page boundary.
mod support;
use eightbit_c::c99::{self, backend};
use std::{collections::HashMap, fs};
use support::{Cpu, MemoryAccess};

const BYTE: &str = r#"
#include <stdint.h>
uint8_t read_byte(volatile uint8_t *p) { return p[5]; }
void write_byte(volatile uint8_t *p, uint8_t value) { p[5] = value; }
"#;

const WORD: &str = r#"
#include <stdint.h>
void move_word(volatile uint16_t *to, volatile uint16_t *from) { *to = *from; }
uint8_t stream(uint8_t *from, uint8_t *to, uint8_t count) {
    uint8_t sum = 0;
    while (count != 0u) {
        uint8_t v = *from++;
        *to++ = v;
        sum += v;
        --count;
    }
    return sum;
}
"#;

struct Native {
    cpu: Cpu,
    labels: HashMap<String, u16>,
    bytes: usize,
}

impl Native {
    fn build(source: &str, roots: &[&str], allocate: bool) -> Self {
        let roots = roots.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let p = c99::compile(source, &[], &roots, true).unwrap();
        let asm = backend::emit_flat_with_profile(
            &p,
            backend::EmitOptions {
                register_allocation: allocate,
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
        assert_eq!(asm.contains("(__eb_frames+"), allocate);
        let dir = std::env::temp_dir().join(format!(
            "cc8b-frame-{}-{}-{allocate}",
            std::process::id(),
            roots[0]
        ));
        let path = dir.join("core.bin");
        let (_, bytes) = c99::link::build_with_size(&asm, &path, &roots).unwrap();
        let labels = fs::read_to_string(path.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                if parts.next()? != "al" {
                    return None;
                }
                let address = u16::from_str_radix(parts.next()?, 16).ok()?;
                Some((parts.next()?.trim_start_matches('.').to_owned(), address))
            })
            .collect();
        let image = fs::read(path).unwrap();
        fs::remove_dir_all(dir).unwrap();
        // All parameters and temporaries fit in zero page. There is no BSS.
        let mut cpu = Cpu::new(&image, 0x200);
        cpu.allow_user_memory(0x6800, 0x400).unwrap();
        Self { cpu, labels, bytes }
    }
    fn pointer(&mut self, name: &str, value: u16) {
        let pos = usize::from(self.labels[name]);
        self.cpu.memory[pos..pos + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn call(&mut self, name: &str) -> u64 {
        self.cpu.call(self.labels[name], &[]).unwrap();
        self.cpu.last_cycles()
    }
}

#[test]
fn direct_byte_access_avoids_four_instructions_without_changing_bus_effects() {
    let roots = ["read_byte", "write_byte"];
    let mut old = Native::build(BYTE, &roots, false);
    let mut new = Native::build(BYTE, &roots, true);
    assert_eq!(old.bytes - new.bytes, 16);
    for i in 0..=255u16 {
        let base = 0x6800 + i;
        let address = base + 5;
        let value = i as u8 ^ 0xa5;
        let mut costs = [[0; 2]; 2];
        for (run, native) in [&mut old, &mut new].into_iter().enumerate() {
            native.cpu.trace_user_memory(true);
            native.pointer("read_byte__arg0", base);
            native.cpu.memory[usize::from(address)] = value;
            costs[run][0] = native.call("read_byte");
            assert_eq!(
                native.cpu.memory[usize::from(native.labels["read_byte__result"])],
                value
            );
            assert_eq!(
                native.cpu.memory_accesses(),
                &[MemoryAccess::Read { address, value }]
            );
            native.pointer("write_byte__arg0", base);
            native.cpu.memory[usize::from(native.labels["write_byte__arg1"])] = !value;
            costs[run][1] = native.call("write_byte");
            assert_eq!(
                native.cpu.memory_accesses(),
                &[MemoryAccess::Write {
                    address,
                    value: !value
                }]
            );
        }
        for (before, after) in costs[0].into_iter().zip(costs[1]) {
            assert_eq!(before - after, 12);
        }
    }
}

#[test]
fn overlapping_words_and_postincrement_reuse_frame_slots_safely() {
    let mut native = Native::build(WORD, &["move_word", "stream"], true);
    native.cpu.trace_user_memory(true);
    for source in 0x68fdu16..=0x6901 {
        for dest in source - 1..=source + 1 {
            native.pointer("move_word__arg0", dest);
            native.pointer("move_word__arg1", source);
            native.cpu.memory[usize::from(source)] = 0x2a;
            native.cpu.memory[usize::from(source + 1)] = 0xbc;
            native.call("move_word");
            assert_eq!(
                native.cpu.memory_accesses(),
                &[
                    MemoryAccess::Read {
                        address: source,
                        value: 0x2a
                    },
                    MemoryAccess::Read {
                        address: source + 1,
                        value: 0xbc
                    },
                    MemoryAccess::Write {
                        address: dest,
                        value: 0x2a
                    },
                    MemoryAccess::Write {
                        address: dest + 1,
                        value: 0xbc
                    },
                ]
            );
        }
    }
    native.cpu.trace_user_memory(false);
    for count in 0..=255u8 {
        native.pointer("stream__arg0", 0x68f8);
        native.pointer("stream__arg1", 0x6af8);
        native.cpu.memory[usize::from(native.labels["stream__arg2"])] = count;
        let mut sum = 0u8;
        for i in 0..usize::from(count) {
            let value = (i as u8).wrapping_mul(37);
            native.cpu.memory[0x68f8 + i] = value;
            native.cpu.memory[0x6af8 + i] = !value;
            sum = sum.wrapping_add(value);
        }
        native.call("stream");
        let len = usize::from(count);
        assert_eq!(
            native.cpu.memory[usize::from(native.labels["stream__result"])],
            sum
        );
        assert_eq!(
            native.cpu.memory[0x68f8..0x68f8 + len],
            native.cpu.memory[0x6af8..0x6af8 + len]
        );
    }
}

#[test]
fn scratch_pointer_is_retained_for_fallback_layouts() {
    let source = r#"
        #include <cc8b.h>
        CC8B_HOT uint8_t large[155];
        void put(volatile uint8_t *p) { large[0] = p[5]; }
    "#;
    let p = c99::compile(source, &[], &["put".into()], true).unwrap();
    for flat in [false, true] {
        let asm = if !flat {
            backend::emit(&p).unwrap()
        } else {
            backend::emit_flat_with_profile(&p, Default::default(), &Default::default()).unwrap()
        };
        assert!(asm.contains("lda (__eb_src),y"), "{asm}");
        assert!(!asm.contains("(__eb_frames+"));
    }
}
