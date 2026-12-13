//! Compile both example layouts on both CPUs and observe the actual bus
//! transactions. A repeated sound trigger must not disappear into a final value.
mod support;
mod z80_support;
use eightbit_c::{c99, z80};
use std::{collections::HashMap, fs};
const SOURCE: &str = include_str!("fixtures/portable_io.c");
type Event = (bool, u16, u8);

#[test]
fn device_layout_is_independent_of_cpu_and_preserves_edges() {
    let directory = std::env::temp_dir().join(format!("cc8b-devices-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    for packed in [false, true] {
        let defines = if packed {
            vec![("PACKED_DISPLAY".to_string(), "1".to_string())]
        } else {
            vec![]
        };
        let p = c99::compile(SOURCE, &defines, &["port_tick".into()], true).unwrap();
        assert_eq!(
            p.functions.len(),
            1,
            "tiny adapter operations should inline"
        );
        assert_eq!(p.functions[0].name, "port_tick");
        for mos in [false, true] {
            let path = directory.join(format!("layout-{packed}-{mos}.bin"));
            if mos {
                let asm = c99::backend::emit_flat_with_profile(
                    &p,
                    Default::default(),
                    &Default::default(),
                )
                .unwrap();
                c99::link::build(&asm, &path, &p.roots).unwrap();
            } else {
                z80::link::build(&z80::backend::emit(&p).unwrap(), &path, &p.roots).unwrap();
            }
            let labels: HashMap<String, u16> = fs::read_to_string(path.with_extension("lbl"))
                .unwrap()
                .lines()
                .filter_map(|line| {
                    let mut parts = line.split_whitespace();
                    if parts.next()? != "al" {
                        return None;
                    }
                    let address = u16::from_str_radix(parts.next()?, 16).ok()?;
                    Some((parts.next()?.trim_start_matches('.').to_string(), address))
                })
                .collect();
            let meta = fs::read_to_string(path.with_extension("json")).unwrap();
            let origin: u16 = meta
                .lines()
                .find_map(|l| l.trim().strip_prefix("\"rom_origin\": "))
                .unwrap()
                .trim_end_matches(',')
                .parse()
                .unwrap();
            let image = fs::read(&path).unwrap();
            let (input, entry) = (labels["input_sample"], labels["port_tick"]);
            let (sprites, count, tile, tone) = if packed {
                assert!(!labels.contains_key("sprite_x"));
                (
                    labels["sprite_records"],
                    8,
                    labels["tile_command"],
                    labels["sound_command"],
                )
            } else {
                assert!(!labels.contains_key("sprite_records"));
                (
                    labels["sprite_x"],
                    2,
                    labels["marker_tile"],
                    labels["tone_gate"],
                )
            };
            let is_io = |addr: u16| {
                addr == input
                    || addr == tile
                    || addr == tone
                    || (sprites..sprites + count).contains(&addr)
            };
            let len = usize::from(origin) - 512;
            let mut run: Box<dyn FnMut(u8) -> Vec<Event> + '_> = if mos {
                let mut cpu = support::Cpu::new(&image, origin);
                cpu.allow_user_memory(512, len).unwrap();
                cpu.memory[512..usize::from(origin)].fill(0);
                cpu.clear_zero_page_bss(&labels);
                cpu.trace_user_memory(true);
                Box::new(move |raw| {
                    cpu.memory[input as usize] = raw;
                    cpu.call(entry, &[]).unwrap();
                    cpu.memory_accesses()
                        .iter()
                        .map(|&a| match a {
                            support::MemoryAccess::Read { address, value } => {
                                (false, address, value)
                            }
                            support::MemoryAccess::Write { address, value } => {
                                (true, address, value)
                            }
                        })
                        .filter(|a| is_io(a.1))
                        .collect()
                })
            } else {
                let mut cpu = z80_support::Cpu::new(&image, origin);
                cpu.allow_memory(512, len);
                cpu.memory[512..usize::from(origin)].fill(0);
                cpu.trace(512, len);
                Box::new(move |raw| {
                    cpu.memory[input as usize] = raw;
                    cpu.call(entry).unwrap();
                    cpu.accesses
                        .iter()
                        .map(|&a| match a {
                            z80_support::Access::Read { address, value } => (false, address, value),
                            z80_support::Access::Write { address, value } => (true, address, value),
                        })
                        .filter(|a| is_io(a.1))
                        .collect()
                })
            };
            let mut x = 0u8;
            let mut held = false;
            // Every pair of input bytes in order, including held buttons,
            // unrelated keys, consecutive triggers and coordinate wrapping.
            for first in 0..=255u8 {
                for second in 0..=255u8 {
                    for raw in [first, second] {
                        let (right, pressed) = if packed {
                            (raw & 8 == 0, raw & 16 == 0)
                        } else {
                            (raw & 1 != 0, raw & 2 != 0)
                        };
                        x = x.wrapping_add(u8::from(right));
                        let mut expected = vec![
                            (false, input, raw),
                            (true, sprites + if packed { 4 } else { 1 }, x),
                        ];
                        if pressed && !held {
                            expected.push((true, tile, if packed { 0x31 } else { 6 }));
                            if !packed {
                                expected.push((true, tone, 0));
                            }
                            expected.push((true, tone, if packed { 7 } else { 1 }));
                        }
                        held = pressed;
                        assert_eq!(run(raw), expected, "packed={packed} mos={mos} raw={raw}");
                    }
                }
            }
        }
    }
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn mapped_planes_keep_single_evaluation_and_reject_conflicting_bindings() {
    let body = r#"
#define EB_HW_TILE_BASE 0x8000u
#define EB_HW_COLOR_BASE 0x8800u
#include <cc8b_hw.h>
#include <cc8b_hw.h>
uint8_t copy_cell(void) {
    uint16_t cell = 1u;
    EB_HW_TILE_WRITE(cell++, 42u);
    EB_HW_COLOR_WRITE(cell++, EB_HW_TILE_READ(1u));
    return (uint8_t)(cell + EB_HW_COLOR_READ(2u));
}
"#;
    run_devices(body, "copy_cell", &[0x8001, 0x8802], |m, address| {
        assert_eq!(m[0x8001], 42);
        assert_eq!(m[0x8802], 42);
        assert_eq!(m[address("copy_cell__result") as usize], 45);
    });
    for name in ["TILE_READ", "TILE_WRITE", "COLOR_READ", "COLOR_WRITE"] {
        let conflict = format!("#define EB_HW_{name} stray_binding\n{body}");
        assert!(c99::compile(&conflict, &[], &[], true)
            .unwrap_err()
            .contains("base or custom"));
    }
}

// Keep independent X/Y expansion, a full palette byte and bit 8 of X.
// Latches are consumed once even when two rules use the resulting value.
#[test]
fn sprite_presentation_preserves_geometry_palette_and_latches() {
    let body = r#"
#include <stdint.h>
#include <cc8b_hw.h>
volatile uint8_t output[20];
volatile uint8_t samples;
static inline uint8_t latch(uint8_t value) {
    ++samples;
    return value;
}
static inline void sprite(uint8_t slot, uint16_t x, uint8_t y, uint8_t image, uint8_t palette) {
    output[slot] = (uint8_t)x;
    output[4u + slot] = (uint8_t)(x >> 8);
    output[8u + slot] = palette;
    output[12u + slot] = (uint8_t)(image + y);
}
#define EB_HW_SPRITE_WRITE sprite
#define EB_HW_SPRITE_FLAGS(slot, flags) (output[16u + (slot)] = (flags))
#define EB_HW_SPRITE_OVERLAP(group) latch((uint8_t)(3u << (group)))
#define EB_HW_KEY() latch(0x41u)

void present(void) {
    uint8_t slot;
    uint8_t key;
    uint8_t hits;
    samples = 0u;
    key = EB_HW_KEY();
    hits = EB_HW_SPRITE_OVERLAP(0u);
    for (slot = 0u; slot < 4u; ++slot) {
        uint8_t flags = EB_SPRITE_VISIBLE;
        if (slot & 1u) flags |= EB_SPRITE_DOUBLE_X;
        if (slot & 2u) flags |= EB_SPRITE_DOUBLE_Y;
        if (key != EB_KEY_NONE) flags |= EB_SPRITE_FLIP_X;
        EB_HW_SPRITE_WRITE(slot, (uint16_t)(255u + slot), hits, key, 0xadu);
        EB_HW_SPRITE_FLAGS(slot, flags);
    }
}
"#;
    run_devices(body, "present", &[], |memory, address| {
        let start = usize::from(address("output"));
        assert_eq!(
            &memory[start..start + 20],
            &[
                255, 0, 1, 2, 0, 1, 1, 1, 0xad, 0xad, 0xad, 0xad, 0x44, 0x44, 0x44, 0x44, 3, 11,
                19, 27,
            ]
        );
        assert_eq!(memory[usize::from(address("samples"))], 2);
    });
}

fn run_devices(body: &str, root: &str, ports: &[u16], check: impl Fn(&[u8], &dyn Fn(&str) -> u16)) {
    let program = c99::compile(body, &[], &[root.into()], true).unwrap();
    for mos in [true, false] {
        let dir =
            std::env::temp_dir().join(format!("cc8b-planes-{root}-{}-{mos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cells.bin");
        if mos {
            let asm = c99::backend::emit(&program).unwrap();
            c99::link::build(&asm, &path, &program.roots).unwrap();
        } else {
            z80::link::build(
                &z80::backend::emit(&program).unwrap(),
                &path,
                &program.roots,
            )
            .unwrap();
        }
        let labels = fs::read_to_string(path.with_extension("lbl")).unwrap();
        let address = |sym: &str| {
            labels
                .lines()
                .find_map(|line| {
                    let mut parts = line.split_whitespace();
                    if parts.next()? != "al" {
                        return None;
                    }
                    let value = parts.next()?;
                    (parts.next()?.trim_start_matches('.') == sym)
                        .then(|| u16::from_str_radix(value, 16).unwrap())
                })
                .unwrap()
        };
        let meta = fs::read_to_string(path.with_extension("json")).unwrap();
        let origin: u16 = meta
            .lines()
            .find_map(|l| l.trim().strip_prefix("\"rom_origin\": "))
            .unwrap()
            .trim_end_matches(',')
            .parse()
            .unwrap();
        let image = fs::read(&path).unwrap();
        if mos {
            let mut cpu = support::Cpu::new(&image, origin);
            cpu.allow_user_memory(512, usize::from(origin) - 512)
                .unwrap();
            for &port in ports {
                cpu.allow_user_memory(port, 1).unwrap();
            }
            cpu.call(address(root), &[]).unwrap();
            check(&cpu.memory, &address);
        } else {
            let mut cpu = z80_support::Cpu::new(&image, origin);
            cpu.allow_memory(512, usize::from(origin) - 512);
            for &port in ports {
                cpu.allow_memory(port, 1);
            }
            cpu.call(address(root)).unwrap();
            check(&cpu.memory, &address);
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
