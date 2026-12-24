//! Compare adjacent word operations with one 16-bit accumulator interval.
use super::{Image, Routine};

const SOURCE: &str = r#"
#include <stdint.h>
#include <cc8b.h>

typedef struct { uint16_t low, high; } pair_t;

pair_t add_sub(uint16_t a, uint16_t b) {
    pair_t p; p.low = a + b; p.high = a - b; return p;
}
pair_t sub_add(uint16_t a, uint16_t b) {
    pair_t p; p.low = a - b; p.high = a + b; return p;
}
pair_t move_add(uint16_t a, uint16_t b) {
    pair_t p; p.low = a; p.high = a + b; return p;
}
pair_t sub_move(uint16_t a, uint16_t b) {
    pair_t p; p.low = a - b; p.high = b; return p;
}

/* Keep a separate word live across the add, increment and copy. */
pair_t add_increment(uint16_t a, uint16_t b) {
    pair_t p;
    uint16_t changed = a ^ b;
    p.low = a + b;
    p.high = b + 1u;
    if (changed) p.low = changed;
    return p;
}

uint16_t next_sum(uint16_t a, uint16_t b) { return a + b + 1u; }
uint16_t offset_sum(uint16_t a, uint16_t b) { return a + b - 4u; }
uint16_t mix_words(uint16_t a, uint16_t b) { return (a + b) ^ (a - b); }
"#;

const EDGES: &[u16] = &[
    0, 1, 2, 3, 4, 0x7f, 0x80, 0xfe, 0xff, 0x100, 0x101, 0x7ffe, 0x7fff, 0x8000, 0x8001, 0x55aa,
    0xaa55, 0xff00, 0xfffe, 0xffff,
];

fn pair(low: u16, high: u16) -> u32 {
    u32::from(low) | (u32::from(high) << 16)
}

// Handwritten direct-page code uses the linked argument and result slots.
// Each arithmetic operation starts its own carry chain with CLC or SEC.
fn hand_pair(name: &str, routine: &Routine) -> Vec<u8> {
    let dp = |addr: usize| u8::try_from(addr).expect("direct-page slot");
    let (a, b) = (dp(routine.left), dp(routine.right));
    let add = [0x18, 0xa5, a, 0x65, b]; // CLC, LDA a, ADC b
    let sub = [0x38, 0xa5, a, 0xe5, b]; // SEC, LDA a, SBC b
    let (low, high): (&[u8], &[u8]) = match name {
        "add_sub" => (&add, &sub),
        "sub_add" => (&sub, &add),
        // STA low leaves the first argument in A. Reuse it for ADC.
        "move_add" if routine.result.abs_diff(routine.left) >= 2 => (&[0xa5, a], &[0x18, 0x65, b]),
        "move_add" => (&[0xa5, a], &add),
        "sub_move" => (&sub, &[0xa5, b]),
        _ => unreachable!(),
    };
    let mut code = vec![0xc2, 0x20]; // REP #$20
    code.extend(low);
    code.extend([0x85, dp(routine.result)]); // STA low
    code.extend(high);
    code.extend([0x85, dp(routine.result + 2), 0xe2, 0x20, 0x60]); // STA high, SEP #$20, RTS
    code
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn adjacent_words_match_handwritten_65816() {
    for name in ["add_sub", "sub_add", "move_add", "sub_move"] {
        let mut image = Image::compile_source("-O1", &[name], SOURCE);
        let routine = image.routine(name, 2, 4);
        let hand = hand_pair(name, &routine);
        let mut costs = Vec::new();
        for handwritten in [false, true] {
            if handwritten {
                let start = usize::from(routine.entry);
                image.code = start..start + hand.len();
                image.memory[image.code.clone()].copy_from_slice(&hand);
            }
            let mut peak = (0, 0);
            for &a in EDGES {
                for &b in EDGES {
                    let sum = a.wrapping_add(b);
                    let diff = a.wrapping_sub(b);
                    let expected = match name {
                        "add_sub" => pair(sum, diff),
                        "sub_add" => pair(diff, sum),
                        "move_add" => pair(a, sum),
                        "sub_move" => pair(diff, b),
                        _ => unreachable!(),
                    };
                    let actual = routine.run(&mut image, a.into(), b.into());
                    assert_eq!(
                        actual, expected,
                        "{name}({a:#x}, {b:#x}) hand={handwritten}"
                    );
                    peak.0 = peak.0.max(image.cost.0);
                    peak.1 = peak.1.max(image.cost.1);
                }
            }
            costs.push((image.code.len(), peak.0, peak.1));
        }
        let (compiled, reference) = (costs[0], costs[1]);
        println!("{name} (bytes, instructions, clocks) cc8b {compiled:?}, hand {reference:?}");
        assert!(compiled.0 <= reference.0 && compiled.2 <= reference.2);
    }
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn carry_and_borrow_stop_at_word_boundaries() {
    let names = ["add_increment", "next_sum", "offset_sum", "mix_words"];
    for level in ["-O0", "-O1"] {
        let mut image = Image::compile_source(level, &names, SOURCE);
        let routines =
            names.map(|name| image.routine(name, 2, if name == "add_increment" { 4 } else { 2 }));
        for &a in EDGES {
            for &b in EDGES {
                let sum = a.wrapping_add(b);
                let expected = [
                    pair(if a == b { sum } else { a ^ b }, b.wrapping_add(1)),
                    u32::from(sum.wrapping_add(1)),
                    u32::from(sum.wrapping_sub(4)),
                    u32::from(sum ^ a.wrapping_sub(b)),
                ];
                for ((routine, name), result) in routines.iter().zip(names).zip(expected) {
                    let actual = routine.run(&mut image, a.into(), b.into());
                    assert_eq!(actual, result, "{level} {name}({a:#x}, {b:#x})");
                }
            }
        }
    }
}

// (x * 4 + x) * 4. Each ASL before ADC shifts a zero into carry
// because x began as a byte. Use the return slot for the saved x.
#[rustfmt::skip]
fn hand_times_twenty(product: &Routine) -> [u8; 20] {
    let value = u8::try_from(product.left).expect("direct-page argument");
    let result = u8::try_from(product.result).expect("direct-page result");
    [
        0xa5, value,       // LDA value
        0xc2, 0x20,        // REP #$20
        0x29, 0xff, 0,     // AND #$00ff
        0x85, result,      // STA result
        0x0a, 0x0a,        // ASL twice
        0x65, result,      // ADC result
        0x0a, 0x0a,        // ASL twice
        0x85, result,      // STA result
        0xe2, 0x20, 0x60,  // SEP #$20, RTS
    ]
}

fn product_cost(image: &mut Image, product: &Routine, factor: u32) -> (usize, usize, u64) {
    let mut peak = (0, 0);
    for value in 0..=255u32 {
        // Poison the adjacent argument so widening must zero-extend value.
        for neighbor in [0x5a, 0xff] {
            let actual = product.run(image, value, neighbor);
            assert_eq!(
                actual,
                value * factor,
                "{value} * {factor}, neighbor={neighbor}"
            );
            peak.0 = peak.0.max(image.cost.0);
            peak.1 = peak.1.max(image.cost.1);
        }
    }
    (image.code.len(), peak.0, peak.1)
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn byte_times_constant_preserves_the_full_word() {
    // Every two-bit constant, plus a power of two and denser factors
    // that exercise other lowering paths. Each image includes its helpers.
    for factor in 1..=255u32 {
        if factor.count_ones() != 2 && !matches!(factor, 7 | 15 | 23 | 127 | 128 | 193 | 254 | 255)
        {
            continue;
        }
        for expr in [
            format!("(uint16_t)value * {factor}u"),
            format!("{factor}u * (uint16_t)value"),
        ] {
            let source = format!(
                r#"
#include <stdint.h>
#include <cc8b.h>
uint16_t product(uint8_t value, uint8_t unused) {{
    return {expr};
}}
"#
            );
            let mut image = Image::compile_source("-O1", &["product"], &source);
            let product = image.routine("product", 1, 2);
            let compiled = product_cost(&mut image, &product, factor);
            if factor.count_ones() == 2 {
                // The original eight-round shift loop used 28 bytes and
                // at least 156 clocks on its longest path.
                assert!(compiled.0 < 28 && compiled.2 < 156, "{expr}: {compiled:?}");
            }
            if factor == 20 {
                let hand = hand_times_twenty(&product);
                let start = usize::from(product.entry);
                image.code = start..start + hand.len();
                image.memory[image.code.clone()].copy_from_slice(&hand);
                let reference = product_cost(&mut image, &product, factor);
                println!(
                    "{expr} (bytes, instructions, clocks) cc8b {compiled:?}, hand {reference:?}"
                );
                assert!(compiled.0 <= reference.0 && compiled.2 <= reference.2);
            }
        }
    }
}

// Exercise each expression in both halves of a returned record. Changing
// the neighbor changes which bytes the allocator keeps in X and Y.
#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn adjacent_expression_matrix() {
    use std::fmt::Write;
    type Example = (&'static str, fn(u16, u16) -> u16);
    let cases: &[Example] = &[
        ("a", |a, _| a),
        ("b", |_, b| b),
        ("a+b", u16::wrapping_add),
        ("b-a", |a, b| b.wrapping_sub(a)),
        ("a-b", u16::wrapping_sub),
        ("a+1u", |a, _| a.wrapping_add(1)),
        ("b-1u", |_, b| b.wrapping_sub(1)),
        ("a^b", |a, b| a ^ b),
        ("a&b", |a, b| a & b),
        ("b|0x0308u", |_, b| b | 0x0308),
        ("(a+b)^(a-b)", |a, b| a.wrapping_add(b) ^ a.wrapping_sub(b)),
        ("(a^b)+(a|b)", |a, b| (a ^ b).wrapping_add(a | b)),
        ("a+b-4u", |a, b| a.wrapping_add(b).wrapping_sub(4)),
    ];
    let mut source = String::from(
        "#include <stdint.h>\n#include <cc8b.h>\ntypedef struct { uint16_t x,y; } pair_t;\n",
    );
    let mut names = Vec::new();
    for (i, (left, _)) in cases.iter().enumerate() {
        for (j, (right, _)) in cases.iter().enumerate() {
            let name = format!("pair_{i}_{j}");
            writeln!(source, "pair_t {name}(uint16_t a,uint16_t b) {{ pair_t p; p.x={left}; p.y={right}; return p; }}").unwrap();
            names.push(name);
        }
    }
    let entries: Vec<_> = names.iter().map(String::as_str).collect();
    let mut image = Image::compile_source("-O1", &entries, &source);
    let (mut steps, mut clocks) = (0, 0);
    for (i, name) in entries.iter().enumerate() {
        let routine = image.routine(name, 2, 4);
        let (left, low) = cases[i / cases.len()];
        let (right, high) = cases[i % cases.len()];
        for &a in EDGES {
            for &b in EDGES {
                let actual = routine.run(&mut image, a.into(), b.into());
                assert_eq!(
                    actual,
                    pair(low(a, b), high(a, b)),
                    "{left}, {right} with {a:#x}, {b:#x}"
                );
                steps += image.cost.0;
                clocks += image.cost.1;
            }
        }
    }
    println!(
        "{} pairs, {} bytes, {steps} instructions, {clocks} clocks",
        names.len(),
        image.code.len()
    );
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn zero_stores_preserve_indices_and_volatile_write_order() {
    let source = r#"
#include <cc8b.h>
CC8B_HOT uint8_t flags[16];
uint8_t cells[256];
volatile uint8_t port[2];

void clear(uint8_t input) {
    uint8_t i = input & 15u;
    flags[i] = 0;
    cells[i + 240u] = 0;
    flags[4] = 0;
    flags[i] = 0;
}

void pulse(void) {
    port[0] = 0;
    port[1] = 0;
    port[0] = 0;
}
"#;
    let mut image = Image::compile_source("-O1", &["clear", "pulse"], source);
    // Both runs fit without a load to seed the accumulator.
    assert!(image.code.len() <= 25, "{} bytes", image.code.len());
    let flags = image.symbols["flags"];
    let cells = image.symbols["cells"];
    let port = image.symbols["port"];
    for input in u8::MIN..=u8::MAX {
        let i = usize::from(input & 15);
        image.memory[flags..flags + 16].fill(0x55);
        image.memory[cells..cells + 256].fill(0xee);
        image.memory[image.symbols["clear__arg0"]] = input;
        image.execute(image.symbols["clear"] as u16, input, |cpu, bus| {
            cpu.step(bus)
        });
        let mut expected_flags = [0x55; 16];
        expected_flags[i] = 0;
        expected_flags[4] = 0;
        let mut expected_cells = [0xee; 256];
        expected_cells[240 + i] = 0;
        assert_eq!(&image.memory[flags..flags + 16], expected_flags, "{input}");
        assert_eq!(&image.memory[cells..cells + 256], expected_cells, "{input}");
    }

    image.trace = port..port + 2;
    image.execute(image.symbols["pulse"] as u16, 0xff, |cpu, bus| {
        cpu.step(bus)
    });
    assert_eq!(
        image.accesses,
        [port, port + 1, port].map(|at| ('W', at as u32, 0))
    );
}
