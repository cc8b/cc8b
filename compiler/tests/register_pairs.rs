//! Compare independent packed byte arithmetic with allocation disabled,
//! a handwritten 6502 routine, and a wrapping Rust reference.
mod support;
use eightbit_c::c99::{self, backend::EmitOptions};
use std::collections::BTreeMap;
use std::fs;
use support::{Cpu, MemoryAccess};

const FIXTURE: &str = r#"
#include <stdint.h>
typedef struct {uint8_t x; uint8_t y;} pair_t;
typedef struct {pair_t left; pair_t right; pair_t out;} state_t;
state_t s;
static pair_t sum(pair_t a, pair_t b) {
    pair_t result;
    result.x = (uint8_t)(a.x + b.x);
    result.y = (uint8_t)(a.y + b.y);
    return result;
}
static pair_t difference(pair_t a, pair_t b) {
    pair_t result;
    result.x = (uint8_t)(a.x - b.x);
    result.y = (uint8_t)(a.y - b.y);
    return result;
}
static pair_t transform(pair_t a) {
    pair_t result;
    result.x = (uint8_t)((a.x >> 3) + 32u);
    result.y = (uint8_t)((a.y >> 3) + 30u);
    return result;
}
static pair_t logical(pair_t a, pair_t b) {
    pair_t result;
    result.x = (uint8_t)((a.x ^ b.x) & 0x5fu);
    result.y = (uint8_t)(a.y | b.y);
    return result;
}
void add_pair(void) { s.left = sum(s.left, s.right); }
void subtract_pair(void) { s.right = difference(s.left, s.right); }
void transform_pair(void) { s.out = transform(s.left); }
void logical_pair(void) { s.out = logical(s.left, s.right); }
void add_twice(void) {
    s.left = sum(s.left, s.right);
    s.out = sum(s.out, s.left);
}
"#;

const HAND: &str = r#"
.segment "CODE"
.export hand, hand_end
hand:
    lda __eb_obj_s
    ldx __eb_obj_s+1
    clc
    adc __eb_obj_s+2
    tay
    txa
    clc
    adc __eb_obj_s+3
    sty __eb_obj_s
    sta __eb_obj_s+1
    rts
hand_end:
"#;
const ROOTS: [&str; 5] = [
    "add_pair",
    "subtract_pair",
    "transform_pair",
    "logical_pair",
    "add_twice",
];

struct Native {
    cpu: Cpu,
    symbols: BTreeMap<String, u16>,
}

impl Native {
    fn new(allocate: bool) -> Self {
        let roots: Vec<_> = ROOTS.iter().map(|&s| s.to_string()).collect();
        let program = c99::compile(FIXTURE, &[], &roots, true).unwrap();
        let mut asm = c99::backend::emit_with_options(
            &program,
            EmitOptions {
                register_allocation: allocate,
                ..EmitOptions::default()
            },
        )
        .unwrap();
        asm.push_str(HAND);
        for name in ROOTS {
            assert_eq!(asm.contains(&format!("; register-pairs {name}:")), allocate);
            // Expose N/Z/C/V at the end of each straight-line routine without
            // modifying compiler or CPU test internals. Keep the original RTS
            // copy for the hand-assembly size, instruction and cycle checks.
            let body = asm
                .split_once(&format!("__eb_fn_{name}:\n"))
                .unwrap()
                .1
                .split_once("    rts")
                .unwrap()
                .0;
            let probe =
                format!("\n.export flags_{name}\nflags_{name}:\n{body}    php\n    pla\n    rts\n");
            asm.push_str(&probe);
        }

        let dir =
            std::env::temp_dir().join(format!("cc8b-pairs-{}-{allocate}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let bin = dir.join("pairs.bin");
        c99::link::build(&asm, &bin, &program.roots).unwrap();
        let meta = fs::read_to_string(bin.with_extension("json")).unwrap();
        let origin: u16 = meta
            .lines()
            .find_map(|l| l.trim().strip_prefix("\"rom_origin\": "))
            .unwrap()
            .trim_end_matches(',')
            .parse()
            .unwrap();
        let symbols = fs::read_to_string(bin.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                (fields.next()? == "al").then_some(())?;
                let address = u16::from_str_radix(fields.next()?, 16).ok()?;
                Some((fields.next()?.trim_start_matches('.').to_owned(), address))
            })
            .collect();
        let mut cpu = Cpu::new(&fs::read(&bin).unwrap(), origin);
        cpu.allow_user_memory(0x200, usize::from(origin - 0x200))
            .unwrap();
        cpu.trace_user_memory(true);
        fs::remove_dir_all(dir).unwrap();
        Self { cpu, symbols }
    }

    fn run(&mut self, name: &str, bytes: [u8; 6], expected: [u8; 6]) -> (u8, Vec<MemoryAccess>) {
        let s = usize::from(self.symbols["s"]);
        self.cpu.memory[s..s + 6].copy_from_slice(&bytes);
        let (result, _) = self.cpu.call(self.symbols[name], &[]).unwrap();
        assert_eq!(&self.cpu.memory[s..s + 6], &expected, "{name} {bytes:?}");
        let trace =
            self.cpu
                .memory_accesses()
                .iter()
                .copied()
                .filter(|access| {
                    let address = match access {
                        MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. } => *address,
                    };
                    (s..s + 6).contains(&usize::from(address))
                })
                .collect();
        (result as u8, trace)
    }
}

#[test]
fn packed_byte_operations_match_hand_code_and_unallocated_flags_and_accesses() {
    let mut raw = Native::new(false);
    let mut packed = Native::new(true);
    let address = |name: &str| usize::from(packed.symbols[name]);
    let hand = &packed.cpu.memory[address("hand")..address("hand_end")];
    assert_eq!(hand.len(), 23);
    assert_eq!(
        &packed.cpu.memory[address("add_pair")..][..hand.len()],
        hand
    );
    for name in ["hand", "add_pair"] {
        let (_, steps) = packed.cpu.call(packed.symbols[name], &[]).unwrap();
        assert_eq!((steps, packed.cpu.last_cycles()), (11, 38));
    }
    // Exhaust every ordered byte pair in each lane. The second lane has
    // different carry/borrow boundaries, so a missing CLC or SEC is visible.
    for x in 0..=255u8 {
        for y in 0..=255u8 {
            let inputs = [x, y, y, !x, 0x5a, 0xa5];
            let a = x.wrapping_add(y);
            let b = y.wrapping_add(!x);
            let added = [a, b, y, !x, 0x5a, 0xa5];
            let (_, hand_trace) = packed.run("hand", inputs, added);
            for (name, expected, accesses) in [
                ("flags_add_pair", added, 6),
                (
                    "flags_subtract_pair",
                    [x, y, x.wrapping_sub(y), y.wrapping_sub(!x), 0x5a, 0xa5],
                    6,
                ),
                (
                    "flags_transform_pair",
                    [x, y, y, !x, (x >> 3) + 32, (y >> 3) + 30],
                    4,
                ),
                (
                    "flags_logical_pair",
                    [x, y, y, !x, (x ^ y) & 0x5f, y | !x],
                    6,
                ),
                (
                    "flags_add_twice",
                    [a, b, y, !x, a.wrapping_add(0x5a), b.wrapping_add(0xa5)],
                    12,
                ),
            ] {
                let actual = packed.run(name, inputs, expected);
                assert_eq!(actual.1.len(), accesses);
                assert_eq!(actual, raw.run(name, inputs, expected), "{name} {inputs:?}");
                if name == "flags_add_pair" {
                    assert_eq!(actual.1, hand_trace);
                }
            }
        }
    }
}
