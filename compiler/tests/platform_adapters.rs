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
    run_devices(body, "copy_cell", &[0x8001, 0x8802], |m, address, _| {
        assert_eq!(m[0x8001], 42);
        assert_eq!(m[0x8802], 42);
        assert_eq!(m[address("copy_cell__result") as usize], 45);
    });
    for name in [
        "TILE_READ",
        "TILE_WRITE",
        "TILE_ADDR",
        "TILE_READ_AT",
        "TILE_WRITE_AT",
        "COLOR_READ",
        "COLOR_WRITE",
        "COLOR_ADDR",
        "COLOR_READ_AT",
        "COLOR_WRITE_AT",
    ] {
        let conflict = format!("#define EB_HW_{name} stray_binding\n{body}");
        assert!(c99::compile(&conflict, &[], &[], true)
            .unwrap_err()
            .contains("base or custom"));
    }
}

#[test]
fn stride_is_a_nonzero_word_constant_and_costs_no_runtime_check() {
    let source = r#"
#include <cc8b_hw.h>
enum { COLUMNS = 40 };
uint16_t position(uint8_t x, uint8_t y) {
    return EB_HW_TILE_OFFSET(x, y, STRIDE);
}
"#;
    for stride in ["x", "y + 1u", "0", "-1", "65536u"] {
        let bad = source.replace("STRIDE", stride);
        assert!(c99::compile(&bad, &[], &[], true).is_err(), "{stride}");
    }
    for stride in ["COLUMNS", "32u", "2u * 64u", "65535u"] {
        let good = source.replace("STRIDE", stride);
        let plain = good.replace(
            &format!("EB_HW_TILE_OFFSET(x, y, {stride})"),
            &format!("(uint16_t)((uint16_t)y * (uint16_t)({stride}) + x)"),
        );
        let compile = |body| c99::compile(body, &[], &[], true).unwrap();
        let actual = compile(&good);
        let expected = compile(&plain);
        assert_eq!(actual, expected, "stride={stride}");
    }
}

#[test]
fn adapters_select_the_smallest_fixed_pitch_for_the_requested_width() {
    let source = |platform: &str, width: &str| {
        format!(
        "{platform}\n#include <cc8b_hw.h>\nuint16_t pitch(uint8_t x) {{ return EB_HW_TILE_STRIDE({width}); }}"
    )
    };
    let x16 = "#define CC8B_VIDEO_X16 1";
    let c64 = "#define CC8B_VIDEO_C64 1";
    let custom = "#define EB_HW_SELECT_TILE_STRIDE(w) ((w) <= 48u ? 48u : 96u)";
    for (platform, width, expected) in [
        ("", 40, 40),
        (c64, 1, 40),
        (c64, 40, 40),
        (x16, 1, 32),
        (x16, 32, 32),
        (x16, 33, 64),
        (x16, 40, 64),
        (x16, 64, 64),
        (x16, 65, 128),
        (x16, 128, 128),
        (x16, 129, 256),
        (x16, 256, 256),
        ("#define COMMANDER_X16 1", 40, 64),
        ("#define COMMANDER_X16 0", 40, 40),
        (custom, 40, 48),
        (custom, 49, 96),
    ] {
        let body = source(platform, &format!("{width}u"));
        let reference =
            format!("#include <stdint.h>\nuint16_t pitch(uint8_t x) {{ return {expected}u; }}");
        let compile = |body| c99::compile(body, &[], &[], true).unwrap();
        assert_eq!(
            compile(&body),
            compile(&reference),
            "{platform} width={width}"
        );
    }
    for (platform, width) in [
        (x16, "0u"),
        (x16, "257u"),
        (x16, "x"),
        (c64, "41u"),
        (c64, "x"),
        (custom, "97u"),
        ("", "x"),
        ("", "65536u"),
        ("#define CC8B_VIDEO_C64 1\n#define CC8B_VIDEO_X16 1", "32u"),
    ] {
        assert!(
            c99::compile(&source(platform, width), &[], &[], true).is_err(),
            "accepted {platform} width={width}"
        );
    }
    // Source storage stays compact when the target map is padded.
    let body = r#"
#define CC8B_VIDEO_X16 1
#include <cc8b_hw.h>
enum { WIDTH = 40, PITCH = EB_HW_TILE_STRIDE(WIDTH) };
uint16_t last(void) {
    uint16_t packed = EB_HW_TILE_OFFSET(39u, 24u, WIDTH);
    uint16_t mapped = EB_HW_TILE_OFFSET(39u, 24u, PITCH);
    return (uint16_t)(2u * mapped - packed);
}
"#;
    run_devices(body, "last", &[], |mem, address, _| {
        let at = usize::from(address("last__result"));
        assert_eq!(u16::from_le_bytes([mem[at], mem[at + 1]]), 2 * 1575 - 999);
    });
}

#[test]
fn tile_offsets_are_pure_and_volatile_transactions_stay_distinct() {
    let body = r#"
#define EB_HW_TILE_BASE 0x8000u
#define EB_HW_COLOR_BASE 0x8800u
#include <cc8b_hw.h>
uint8_t update(void) {
    uint8_t x = 3u;
    uint8_t y = 2u;
    uint16_t cell = EB_HW_TILE_OFFSET(x++, y++, 40u);
    uint16_t tile = EB_HW_TILE_ADDR(cell);
    uint16_t color = EB_HW_COLOR_ADDR(cell);
    EB_HW_TILE_WRITE_AT(tile, 6u);
    uint8_t first = EB_HW_TILE_READ_AT(tile);
    uint8_t second = EB_HW_TILE_READ_AT(tile);
    EB_HW_TILE_WRITE_AT(tile, (uint8_t)(first + second));
    EB_HW_COLOR_WRITE_AT(color, EB_HW_TILE_READ_AT(tile));
    return (uint8_t)(x + y);
}
"#;
    run_devices(
        body,
        "update",
        &[0x8053, 0x8853],
        |memory, address, events| {
            assert_eq!(memory[address("update__result") as usize], 4 + 3);
            assert_eq!(
                events,
                &[
                    (true, 0x8053, 6),
                    (false, 0x8053, 6),
                    (false, 0x8053, 6),
                    (true, 0x8053, 12),
                    (false, 0x8053, 12),
                    (true, 0x8853, 12),
                ]
            );
        },
    );
}

#[test]
fn addressed_and_cell_based_adapters_can_share_a_core() {
    let body = r#"
#include <stdint.h>
volatile uint8_t tiles[8];
volatile uint8_t colors[8];
volatile uint8_t calls;
/* Count translations in this test only. A production mapping is pure. */
static uint16_t map_tile(uint16_t cell) {
    ++calls;
    return (uint16_t)(7u - cell);
}
#define EB_HW_TILE_ADDR(cell) map_tile(cell)
#define EB_HW_TILE_READ_AT(addr) tiles[(addr)]
#define EB_HW_TILE_WRITE_AT(addr, tile) (tiles[(addr)] = (tile))
#include <cc8b_hw.h>
/* An existing adapter may bind an ordinary cell writer after the include. */
#define EB_HW_COLOR_WRITE(cell, color) (colors[(cell)] = (color))
#ifdef EB_HW_COLOR_READ
#error A write-only plane has no readback
#endif
void paint(void) {
    calls = 0u;
    uint16_t cell = EB_HW_TILE_OFFSET(1u, 1u, 4u);
    uint16_t tile = EB_HW_TILE_ADDR(cell);
    EB_HW_TILE_WRITE_AT(tile, 41u);
    uint8_t value = EB_HW_TILE_READ_AT(tile);
    EB_HW_TILE_WRITE_AT(tile, (uint8_t)(value + 1u));
    EB_HW_COLOR_WRITE_AT(EB_HW_COLOR_ADDR(cell), EB_HW_TILE_READ_AT(tile));
    EB_HW_TILE_WRITE(6u, 7u);
}
"#;
    run_devices(body, "paint", &[], |memory, address, _| {
        assert_eq!(memory[address("calls") as usize], 2);
        assert_eq!(memory[address("tiles") as usize + 2], 42);
        assert_eq!(memory[address("tiles") as usize + 1], 7);
        assert_eq!(memory[address("colors") as usize + 5], 42);
    });
}

#[test]
fn optional_outputs_vanish_without_masking_inputs_or_storage() {
    let header = r#"
#include <cc8b_hw_output.h>
#include <cc8b_hw_output.h>
#if defined(EB_HW_TILE_READ) || defined(EB_HW_TILE_WRITE) || defined(EB_HW_COLOR_READ) || defined(EB_HW_COLOR_WRITE)
#error A default would hide missing storage
#endif
#if defined(EB_HW_SPRITE_OVERLAP) || defined(EB_HW_ACTIONS) || defined(EB_HW_KEY) || defined(EB_HW_SYSTEM)
#error A default would hide a missing input
#endif
"#;
    let disconnected = r#"
    EB_HW_DISPLAY_VBLANK(unused());
    EB_HW_DISPLAY_LINE(unused());
    EB_HW_DISPLAY_LINE_CANCEL();
    EB_HW_SPRITE_WRITE(0u, unused(), 2u, 3u, 4u);
    EB_HW_SPRITE_FLAGS(0u, unused());
    EB_HW_SPRITES_CLEAR();
    EB_HW_SCROLL(0u, unused(), 0u);
    EB_HW_AUDIO_PLAY(unused(), unused(), EB_AUDIO_LOOP);
    EB_HW_AUDIO_COMMAND(unused(), unused());
    EB_HW_AUDIO_STOP(unused());
    EB_HW_AUDIO_VOLUME(unused());
    EB_HW_AUDIO_COMMIT();
    EB_HW_VOICE_WRITE(0u, unused(), 1u, 2u);
    EB_HW_VOICE_PATCH(unused(), unused());
    EB_HW_VOICE_MODULATION(unused(), unused(), unused());
    EB_HW_VOICE_PULSE(0u, unused());
    EB_HW_VOICE_ENVELOPE(0u, unused(), 0u, 0u, 0u);
    EB_HW_VOICE_GATE(0u, 0u);
    EB_HW_VOICE_GATE(0u, 1u);
"#;
    // Arguments to absent outputs disappear at preprocessing time, even at -O0.
    let source = |body: &str| format!("{header}\nuint8_t tick(void) {{ {body} return 7u; }}");
    let dir = std::env::temp_dir().join(format!("cc8b-outputs-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for optimize in [false, true] {
        for mos in [false, true] {
            // At -O0 the dummy (void)0 changes internal symbol numbering.
            // Neither target should emit a single extra byte for it.
            let image = |body| {
                let p = c99::compile(&source(body), &[], &["tick".into()], optimize).unwrap();
                let path = dir.join("outputs.bin");
                link_devices(&p, mos, &path);
                fs::read(path).unwrap()
            };
            assert_eq!(
                image(""),
                image(disconnected),
                "mos={mos} optimize={optimize}"
            );
        }
    }
    fs::remove_dir_all(dir).unwrap();
    let bound = format!(
        "#define EB_HW_VOICE_GATE(ch, on) (*(volatile uint8_t *)0x8400u = (on))\n{}",
        source(disconnected)
    );
    run_devices(&bound, "tick", &[0x8400], |_, _, events| {
        assert_eq!(events, &[(true, 0x8400, 0), (true, 0x8400, 1)]);
    });
}

#[test]
fn display_events_persist_and_cancel_independently_on_host_and_both_cpus() {
    let body = include_str!("fixtures/display_events.c");
    let expected = [
        1, 2, 0, 0, // frame and line zero
        1, 2, 0, 0, // both recur
        1, 2, 44, 1, // replacement line 300
        2, 44, 1, // frame disabled
        1, // frame enabled, line cancelled
    ];
    run_devices(body, "display_tick", &[], |mem, address, _| {
        let start = usize::from(address("display_events"));
        let count = usize::from(mem[usize::from(address("display_count"))]);
        assert_eq!(&mem[start..start + count], &expected);
    });
    check_host_events("display_events", &expected);
}

fn check_host_events(fixture: &str, expected: &[u8]) {
    let dir = std::env::temp_dir().join(format!("cc8b-{fixture}-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("events");
    for cc in support::host_compilers() {
        let status = std::process::Command::new(cc)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args([
                "-std=c99",
                "-O2",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-Iinclude",
            ])
            .arg(format!("tests/fixtures/{fixture}.c"))
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap();
        assert!(status.success(), "{cc}");
        let run = std::process::Command::new(&exe).output().unwrap();
        assert!(run.status.success(), "{cc}");
        assert_eq!(run.stdout, expected, "{cc}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn display_line_needs_a_matching_cancel_binding() {
    for name in ["LINE", "LINE_CANCEL"] {
        let partial = format!(
            "#define EB_HW_DISPLAY_{name} adapter\n#include <cc8b_hw_display.h>\nvoid tick(void) {{}}"
        );
        assert!(c99::compile(&partial, &[], &[], true)
            .unwrap_err()
            .contains("Bind EB_HW_DISPLAY_LINE"));
    }
}

#[test]
fn audio_cues_patches_modulation_and_gates_preserve_order_across_commits() {
    let body = include_str!("fixtures/portable_audio.c");
    let expected = [
        0x6f, 0x10, 7, 1, 0x11, 2, 0, 0x11, 2, 0, // volume and cues
        0x23, 1, 0x23, 1, 0x23, 0, // repeated and zero commands
        0x42, 0, 0x32, 4, 0xcd, 0xab, 11, 0x42, 1, 0x70, // same-tick retrigger
        0x81, 23, 0x91, 0, 255, // patch and modulation
        0x31, 16, 0x34, 0x12, 13, 0x41, 1, 0x70, // note on
        0x91, 0, 0, 0x50, 0x60, 0x70, // remove modulation without retrigger
    ];
    run_devices(body, "audio_tick", &[], |memory, address, _| {
        let start = usize::from(address("sound_events"));
        let count = usize::from(memory[usize::from(address("sound_count"))]);
        assert_eq!(&memory[start..start + count], &expected);
    });
    check_host_events("portable_audio", &expected);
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
    run_devices(body, "present", &[], |memory, address, _| {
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

fn link_devices(program: &c99::ir::Program, mos: bool, path: &std::path::Path) {
    if mos {
        let asm = c99::backend::emit(program).unwrap();
        c99::link::build(&asm, path, &program.roots).unwrap();
    } else {
        let asm = z80::backend::emit(program).unwrap();
        z80::link::build(&asm, path, &program.roots).unwrap();
    }
}

fn run_devices(
    body: &str,
    root: &str,
    ports: &[u16],
    check: impl Fn(&[u8], &dyn Fn(&str) -> u16, &[Event]),
) {
    let program = c99::compile(body, &[], &[root.into()], true).unwrap();
    for mos in [true, false] {
        let dir =
            std::env::temp_dir().join(format!("cc8b-planes-{root}-{}-{mos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cells.bin");
        link_devices(&program, mos, &path);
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
            cpu.trace_user_memory(true);
            cpu.call(address(root), &[]).unwrap();
            let events: Vec<_> = cpu
                .memory_accesses()
                .iter()
                .map(|&a| match a {
                    support::MemoryAccess::Read { address, value } => (false, address, value),
                    support::MemoryAccess::Write { address, value } => (true, address, value),
                })
                .filter(|a| ports.contains(&a.1))
                .collect();
            check(&cpu.memory, &address, &events);
        } else {
            let mut cpu = z80_support::Cpu::new(&image, origin);
            cpu.allow_memory(512, usize::from(origin) - 512);
            for &port in ports {
                cpu.allow_memory(port, 1);
                cpu.trace(port, 1);
            }
            cpu.call(address(root)).unwrap();
            let events: Vec<_> = cpu
                .accesses
                .iter()
                .map(|&a| match a {
                    z80_support::Access::Read { address, value } => (false, address, value),
                    z80_support::Access::Write { address, value } => (true, address, value),
                })
                .collect();
            check(&cpu.memory, &address, &events);
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
