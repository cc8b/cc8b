//! Independent execution tests for pure-expression reuse in native Z80 code.
#[path = "z80_ir_support/mod.rs"]
mod support;
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99, z80};
use support::{hosts, put, scalar, scalar_mask, IrBuilder, Native};
use z80_support::Access;
fn options(reuse: bool) -> z80::backend::EmitOptions {
    z80::backend::EmitOptions {
        expression_reuse: reuse,
        aggregate_isolation: false,
        spill_promotion: false,
        ..Default::default()
    }
}

#[test]
fn reusing_an_initializer_must_preserve_profitable_record_walks() {
    let source = r#"
        #include <stdint.h>
        typedef struct { uint8_t ready, samples[12]; } reading_t;
        reading_t readings[8];
        static uint16_t sum_ready(void) {
            uint16_t sum = 0;
            for (uint8_t i = 0; i < 8; ++i) {
                const reading_t *r = &readings[i];
                if (!r->ready) continue;
                sum += r->samples[1] + r->samples[6] + r->samples[11];
            }
            return sum;
        }
        uint16_t total(void) { return sum_ready(); }
    "#;
    let p = c99::compile(source, &[], &["total".into()], true).unwrap();
    for outline in [false, true] {
        let options = z80::backend::EmitOptions {
            outline,
            ..Default::default()
        };
        let baseline = Native::program(
            &p,
            z80::backend::EmitOptions {
                private_locals: false,
                ..options
            },
        );
        let mut selected = Native::program(&p, options);
        assert!(selected.code <= baseline.code);
        assert!(selected.bss <= baseline.bss);
        for mask in 0..=255u8 {
            let mut sum = 0u32;
            let data = selected.region("readings", 8 * 13);
            for (i, record) in data.chunks_exact_mut(13).enumerate() {
                record[0] = (mask >> i) & 1;
                for (j, byte) in record[1..].iter_mut().enumerate() {
                    *byte = mask.wrapping_add((i * 27 + j) as u8);
                }
                if record[0] != 0 {
                    sum += u32::from(record[2]) + u32::from(record[7]) + u32::from(record[12]);
                }
            }
            assert_eq!(selected.call("total", &[]), sum, "mask {mask}");
        }
    }
}

const SOURCE: &str = r#"
#include <cc8b.h>
uint8_t output[64];
volatile uint8_t devices[4];
const uint8_t table[48]={3,20,37,54,71,88,105,122,139,156,173,190,207,224,241,2,19,36,53,70,87,104,121,138,155,172,189,206,223,240,1,18,35,52,69,86,103,120,137,154,171,188,205,222,239,0,17,34};
void read_record(uint8_t level) {
    uint8_t index=level<16u?level:15u;
    output[0]=table[(uint16_t)index*3u];
    output[1]=table[(uint16_t)index*3u+1u];
    output[2]=table[(uint16_t)index*3u+2u];
}
uint16_t repeated(uint8_t x,uint8_t y) {
    uint16_t first=(uint16_t)((uint16_t)x*y);
    output[3]=(uint8_t)first;
    uint16_t second=(uint16_t)((uint16_t)y*x);
    return (uint16_t)(first+second);
}
uint32_t wide_expr(uint32_t x,uint8_t shift) {
    uint8_t n=(uint8_t)(shift&7u);
    uint32_t first=(x<<n)+(x*17u);
    output[4]=(uint8_t)first;
    return first^((x<<n)+(17u*x));
}
uint16_t signed_expr(int8_t x,int8_t y) {
    int16_t first=(int16_t)((int16_t)x+(int16_t)y);
    output[5]=(uint8_t)first;
    return (uint16_t)((first*3)+(3*((int16_t)y+(int16_t)x)));
}
void alias_case(uint8_t index,uint8_t value) {
    uint8_t a=output[(uint8_t)(index&15u)];
    uint8_t b=output[(uint8_t)((index+1u)&15u)];
    uint16_t first=(uint16_t)((uint16_t)a*b);
    output[(uint8_t)((index+2u)&15u)]=value;
    uint16_t second=(uint16_t)((uint16_t)a*b);
    output[32]=(uint8_t)first;output[33]=(uint8_t)second;
    output[34]=(uint8_t)((uint16_t)output[(uint8_t)(index&15u)]*output[(uint8_t)((index+2u)&15u)]);
}
void escaped(uint8_t value) {
    uint8_t x=7u;uint16_t first=(uint16_t)((uint16_t)x*13u);
    uint8_t *pointer=&x;*pointer=value;
    uint16_t second=(uint16_t)((uint16_t)x*13u);
    output[0]=(uint8_t)first;output[1]=(uint8_t)second;
}
void poke(uint8_t value) {output[0]=(uint8_t)(value+1u);}
uint16_t call_case(uint8_t x) {
    uint16_t first=(uint16_t)((uint16_t)x*9u);
    output[0]=x;poke(x);
    return (uint16_t)(first+(uint16_t)x*9u+output[0]);
}
uint16_t volatile_expr(uint8_t x) {
    uint8_t a=devices[0],b=devices[0];
    uint16_t first=(uint16_t)((uint16_t)(a+x)*(uint16_t)(b+x));
    devices[0]=x;
    return (uint16_t)(first+(uint16_t)(devices[0]+x)*(uint16_t)(devices[0]+x));
}
uint16_t loop_case(uint8_t count,uint8_t x) {
    uint16_t sum=0u;
    while(count!=0u) {
        uint16_t a=(uint16_t)((uint16_t)x*7u);
        uint16_t b=(uint16_t)(7u*(uint16_t)x);
        sum=(uint16_t)(sum+a+b);++x;--count;
    }
    return sum;
}
"#;
const ROOTS: [&str; 10] = [
    "read_record",
    "repeated",
    "wide_expr",
    "signed_expr",
    "alias_case",
    "escaped",
    "poke",
    "call_case",
    "volatile_expr",
    "loop_case",
];
fn native(frontend: bool, reuse: bool) -> Native {
    let p = c99::compile(SOURCE, &[], &ROOTS.map(str::to_owned), frontend).unwrap();
    Native::program(&p, options(reuse))
}
fn initialize(n: &mut Native, seed: u8) {
    for (i, b) in n.region("output", 64).iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(19).wrapping_add(seed);
    }
    n.region("devices", 4).copy_from_slice(&[1, 7, 33, 255]);
}
fn captured(n: &Native, result: u32) -> Vec<u8> {
    let mut out = n.data("output", 64).to_vec();
    out.extend_from_slice(n.data("devices", 4));
    out.extend_from_slice(&result.to_le_bytes());
    out
}
fn writes(n: &Native) -> Vec<Access> {
    n.cpu
        .accesses
        .iter()
        .copied()
        .filter(|a| matches!(a, Access::Write { .. }))
        .collect()
}
#[test]
fn repeated_record_address_products_match_handwritten_code_and_all_host_inputs() {
    let mut old = native(true, false);
    let mut new = native(true, true);
    let hand=format!("org 0xD800\nld a,({})\ncp 16\njr c,small\nld a,15\nsmall:\nld c,a\nadd a,a\nadd a,c\nld hl,{}\nld e,a\nld d,0\nadd hl,de\nld a,(hl)\nld ({}),a\ninc hl\nld a,(hl)\nld ({}),a\ninc hl\nld a,(hl)\nld ({}),a\nret\n",new.labels["read_record__arg0"],new.labels["table"],new.labels["output"],new.labels["output"]+1,new.labels["output"]+2);
    let hand_size = new.hand(&hand, 0xD800);
    let mut cycles = [0u64; 3];
    let mut expected = vec![];
    for n in [&mut old, &mut new] {
        n.cpu.trace(n.labels["output"], 64);
        n.cpu.trace(n.labels["table"], 48);
    }
    for level in 0..=255u8 {
        let index = level.min(15);
        let value = [
            index.wrapping_mul(51).wrapping_add(3),
            index.wrapping_mul(51).wrapping_add(20),
            index.wrapping_mul(51).wrapping_add(37),
        ];
        for (i, n) in [&mut old, &mut new].into_iter().enumerate() {
            initialize(n, level);
            n.call("read_record", &[level.into()]);
            assert_eq!(n.data("output", 3), value);
            cycles[i] += n.cpu.cycles;
            assert_eq!(
                writes(n),
                value
                    .iter()
                    .enumerate()
                    .map(|(i, &value)| Access::Write {
                        address: n.labels["output"] + i as u16,
                        value
                    })
                    .collect::<Vec<_>>()
            );
            let reads=n.cpu.accesses.iter().filter(|a|matches!(a,Access::Read{address,..}if*address>=n.labels["table"]&&*address<n.labels["table"]+48)).count();
            assert_eq!(reads, 3, "CSE must preserve all three source loads");
        }
        expected.extend_from_slice(&value);
        initialize(&mut new, level);
        new.args("read_record", &[level.into()]);
        new.cpu.call(0xD800).unwrap();
        assert_eq!(new.data("output", 3), value);
        cycles[2] += new.cpu.cycles;
    }
    assert!(new.size("read_record") < old.size("read_record"));
    assert!(cycles[1] < cycles[0]);
    assert!(new.code <= old.code);
    assert!(new.bss <= old.bss);
    eprintln!(
        "record address reuse {} -> {} CODE; hand{hand_size}B; all 256 inputs T-states{cycles:?}",
        old.size("read_record"),
        new.size("read_record")
    );
    hosts(&format!("{SOURCE}\n#include <stdio.h>\nint main(void){{for(uint16_t x=0;x<256;x++){{read_record((uint8_t)x);fwrite(output,1,3,stdout);}}return 0;}}"),&expected);
}

#[test]
fn field_addresses_follow_byte_wraparound_and_index_changes_in_order() {
    let source = r#"
        #include <stdint.h>
        uint8_t left[256], right[256], output[7];
        void visit(uint8_t i) {
            output[0] = left[i];
            output[1] = left[(uint8_t)(i + 1u)];
            output[2] = right[(uint8_t)(i + 2u)];
            i &= 63u;
            output[3] = left[i + 3u];
            output[4] = left[i + 1u];
            output[5] = left[i + 2u];
            output[6] = right[i + 3u];
        }
    "#;
    for optimize in [false, true] {
        let p = c99::compile(source, &[], &["visit".into()], optimize).unwrap();
        let mut n = Native::program(&p, options(true));
        let left = n.labels["left"];
        let right = n.labels["right"];
        for (base, name, seed) in [(left, "left", 0u8), (right, "right", 101)] {
            for (i, b) in n.region(name, 256).iter_mut().enumerate() {
                *b = (i as u8).wrapping_add(seed);
            }
            n.cpu.trace(base, 256);
        }
        for i in 0..=255u8 {
            let j = i & 63;
            let indices = [
                (left, i),
                (left, i.wrapping_add(1)),
                (right, i.wrapping_add(2)),
                (left, j + 3),
                (left, j + 1),
                (left, j + 2),
                (right, j + 3),
            ];
            n.call("visit", &[i.into()]);
            let expected = indices
                .map(|(base, index)| index.wrapping_add(if base == right { 101 } else { 0 }));
            assert_eq!(n.data("output", 7), expected, "index {i}");
            let reads = n
                .cpu
                .accesses
                .iter()
                .filter_map(|access| match access {
                    Access::Read { address, .. } => Some(*address),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(reads, indices.map(|(base, index)| base + u16::from(index)));
        }
    }
}
#[test]
fn typed_arithmetic_aliases_calls_loops_and_volatile_order_match_gcc_and_clang() {
    let mut expected = vec![];
    for frontend in [false, true] {
        let mut old = native(frontend, false);
        let mut new = native(frontend, true);
        let mut stream = vec![];
        for n in [&mut old, &mut new] {
            n.cpu.trace(n.labels["output"], 64);
            n.cpu.trace(n.labels["devices"], 4);
        }
        for seed in [0u8, 1, 127, 128, 255] {
            let mut cases = vec![];
            for x in [0u32, 1, 127, 128, 255] {
                for y in [0u32, 1, 127, 128, 255] {
                    cases.push(("repeated", vec![x, y]));
                    cases.push(("signed_expr", vec![x, y]));
                }
            }
            for x in [
                0u32,
                1,
                0x7FFF,
                0x8000,
                0xFFFF,
                0x12345678,
                0x80000000,
                u32::MAX,
            ] {
                for shift in [0, 1, 3, 7, 255] {
                    cases.push(("wide_expr", vec![x, shift]));
                }
            }
            for x in [0u32, 1, 127, 128, 255] {
                for index in [0, 1, 7, 15, 255] {
                    cases.push(("alias_case", vec![index, x]));
                }
                for name in ["escaped", "call_case", "volatile_expr"] {
                    cases.push((name, vec![x]));
                }
                for count in [0, 1, 2, 7, 31, 255] {
                    cases.push(("loop_case", vec![count, x]));
                }
            }
            for (name, args) in cases {
                initialize(&mut old, seed);
                initialize(&mut new, seed);
                let a = old.call(name, &args);
                let b = new.call(name, &args);
                assert_eq!(
                    captured(&old, a),
                    captured(&new, b),
                    "{name}{args:?} seed{seed} frontend{frontend}"
                );
                assert_eq!(writes(&old), writes(&new));
                if name == "volatile_expr" {
                    let addr = new.labels["devices"];
                    let x = args[0] as u8;
                    let trace:Vec<_>=new.cpu.accesses.iter().copied().filter(|a|matches!(a,Access::Read{address,..}|Access::Write{address,..}if*address==addr)).collect();
                    assert_eq!(
                        trace,
                        [
                            Access::Read {
                                address: addr,
                                value: 1
                            },
                            Access::Read {
                                address: addr,
                                value: 1
                            },
                            Access::Write {
                                address: addr,
                                value: x
                            },
                            Access::Read {
                                address: addr,
                                value: x
                            },
                            Access::Read {
                                address: addr,
                                value: x
                            }
                        ]
                    );
                }
                stream.extend(captured(&new, b));
            }
        }
        if expected.is_empty() {
            expected = stream;
        } else {
            assert_eq!(stream, expected);
        }
    }
    let driver = r#"
#include <stdio.h>
static void init(uint8_t seed){for(uint8_t i=0;i<64;i++)output[i]=(uint8_t)(i*19u+seed);devices[0]=1;devices[1]=7;devices[2]=33;devices[3]=255;}
static void emit(uint32_t value){fwrite(output,1,64,stdout);for(uint8_t i=0;i<4;i++)putchar(devices[i]);for(uint8_t i=0;i<4;i++)putchar((uint8_t)(value>>(i*8u)));}
int main(void){const uint8_t values[]={0,1,127,128,255},indices[]={0,1,7,15,255},shifts[]={0,1,3,7,255},counts[]={0,1,2,7,31,255};const uint32_t wide[]={0u,1u,0x7FFFu,0x8000u,0xFFFFu,0x12345678u,0x80000000u,0xFFFFFFFFu};for(uint8_t s=0;s<5;s++){uint8_t seed=values[s];for(uint8_t x=0;x<5;x++)for(uint8_t y=0;y<5;y++){init(seed);emit(repeated(values[x],values[y]));init(seed);emit(signed_expr((int8_t)values[x],(int8_t)values[y]));}for(uint8_t x=0;x<8;x++)for(uint8_t n=0;n<5;n++){init(seed);emit(wide_expr(wide[x],shifts[n]));}for(uint8_t x=0;x<5;x++){for(uint8_t i=0;i<5;i++){init(seed);alias_case(indices[i],values[x]);emit(0);}init(seed);escaped(values[x]);emit(0);init(seed);emit(call_case(values[x]));init(seed);emit(volatile_expr(values[x]));for(uint8_t n=0;n<6;n++){init(seed);emit(loop_case(counts[n],values[x]));}}}return 0;}
"#;
    hosts(&format!("{SOURCE}{driver}"), &expected);
}

fn integer(value: u32, size: u16, signed: bool) -> i64 {
    let value = u64::from(value & scalar_mask(size));
    if signed {
        ((value << (64 - size * 8)) as i64) >> (64 - size * 8)
    } else {
        value as i64
    }
}
fn reference(op: c99::ir::Binary, a: u32, b: u32, size: u16, signed: bool) -> u32 {
    use c99::ir::Binary::*;
    let mask = scalar_mask(size);
    let (x, y) = (integer(a, size, signed), integer(b, size, signed));
    match op {
        Add => a.wrapping_add(b) & mask,
        Sub => a.wrapping_sub(b) & mask,
        Mul => a.wrapping_mul(b) & mask,
        Div => (x / y) as u32 & mask,
        Mod => (x % y) as u32 & mask,
        And => a & b,
        Or => a | b,
        Xor => a ^ b,
        Shl => a.wrapping_shl(b) & mask,
        Shr => ((x >> b) as u32) & mask,
        Eq => u32::from(x == y),
        Ne => u32::from(x != y),
        Lt => u32::from(x < y),
        Le => u32::from(x <= y),
        Gt => u32::from(x > y),
        Ge => u32::from(x >= y),
    }
}
#[test]
fn redefining_mutable_operands_changes_expression_identity_at_every_width() {
    use c99::ir::*;
    for size in [1, 2, 4] {
        for signed in [false, true] {
            for op in [
                Binary::Add,
                Binary::Sub,
                Binary::Mul,
                Binary::Div,
                Binary::Mod,
                Binary::And,
                Binary::Or,
                Binary::Xor,
                Binary::Shl,
                Binary::Shr,
                Binary::Eq,
                Binary::Ne,
                Binary::Lt,
                Binary::Le,
                Binary::Gt,
                Binary::Ge,
            ] {
                let ty = ValueType { size, signed };
                let result_ty = if matches!(
                    op,
                    Binary::Eq | Binary::Ne | Binary::Lt | Binary::Le | Binary::Gt | Binary::Ge
                ) {
                    ValueType::BYTE
                } else {
                    ty
                };
                let mut ir = IrBuilder::new(&[size, size]);
                let aa = ir.address(Address::Local(0));
                let a = ir.load(ty, aa);
                let bb = ir.address(Address::Local(1));
                let b = ir.load(ty, bb);
                let one = ir.constant(ty, 1);
                let first = ir.binary(result_ty, op, a, b);
                let out = ir.global("out");
                ir.store(out, first);
                ir.instructions.push(Inst::Binary {
                    dst: a,
                    op: Binary::Add,
                    lhs: a,
                    rhs: one,
                });
                let second = ir.binary(result_ty, op, a, b);
                let program = ir.program(second);
                for reuse in [false, true] {
                    let mut n = Native::program(&program, options(reuse));
                    let mask = scalar_mask(size);
                    for a in [
                        0u32,
                        1,
                        2,
                        7,
                        0x7F,
                        0x80,
                        0xFF,
                        0x7FFF,
                        0x8000,
                        0xFFFF,
                        0x7FFFFFFF,
                        0x80000000,
                        u32::MAX,
                    ] {
                        for b in [
                            0u32,
                            1,
                            2,
                            7,
                            0x7F,
                            0x80,
                            0xFF,
                            0x7FFF,
                            0x8000,
                            0xFFFF,
                            0x7FFFFFFF,
                            0x80000000,
                            u32::MAX,
                        ] {
                            let (a, mut b) = (a & mask, b & mask);
                            if matches!(op, Binary::Shl | Binary::Shr) {
                                b %= u32::from(size * 8);
                            }
                            if matches!(op, Binary::Div | Binary::Mod) && b == 0 {
                                continue;
                            }
                            let expected = reference(op, a.wrapping_add(1) & mask, b, size, signed);
                            assert_eq!(
                                n.call("probe", &[a, b]),
                                expected,
                                "{op:?} size{size} signed{signed} reuse{reuse} a{a:X} b{b:X}"
                            );
                            let before = reference(op, a, b, size, signed);
                            assert_eq!(
                                n.data("out", result_ty.size as usize),
                                &before.to_le_bytes()[..result_ty.size as usize]
                            );
                        }
                    }
                }
            }
        }
    }
}
#[test]
fn copy_aliases_survive_redefinition_and_preserve_cast_signedness() {
    use c99::ir::*;
    let mut ir = IrBuilder::new(&[1]);
    let arg = ir.address(Address::Local(0));
    let x = ir.load(ValueType::BYTE, arg);
    let sx = ir.value(
        ValueType {
            size: 1,
            signed: true,
        },
        |dst| Inst::Copy { dst, src: x },
    );
    let unsigned = ir.value(ValueType::WORD, |dst| Inst::Cast {
        dst,
        src: x,
        boolean: false,
    });
    let signed = ir.value(ValueType::WORD, |dst| Inst::Cast {
        dst,
        src: sx,
        boolean: false,
    });
    let alias = ir.value(ValueType::WORD, |dst| Inst::Copy { dst, src: unsigned });
    ir.instructions.push(Inst::Const {
        dst: unsigned,
        value: 0xBEEF,
    });
    let again_unsigned = ir.value(ValueType::WORD, |dst| Inst::Cast {
        dst,
        src: x,
        boolean: false,
    });
    let again_signed = ir.value(ValueType::WORD, |dst| Inst::Cast {
        dst,
        src: sx,
        boolean: false,
    });
    let out = ir.global("out");
    ir.store(out, alias);
    let two = ir.constant(ValueType::WORD, 2);
    let out2 = ir.binary(ValueType::WORD, Binary::Add, out, two);
    ir.store(out2, signed);
    let out4 = ir.binary(ValueType::WORD, Binary::Add, out2, two);
    ir.store(out4, again_unsigned);
    let program = ir.program(again_signed);
    for reuse in [false, true] {
        let mut n = Native::program(&program, options(reuse));
        for x in 0..=255u8 {
            let expected = (i16::from(x as i8)) as u16;
            assert_eq!(n.call("probe", &[x.into()]), u32::from(expected));
            assert_eq!(
                n.data("out", 6),
                [x, 0, x, if x & 128 != 0 { 255 } else { 0 }, x, 0]
            );
        }
    }
}
#[test]
fn escaped_and_unknown_snapshot_writes_break_expression_equalities() {
    use c99::ir::*;
    for escaped in [false, true] {
        for width in [1u16, 2, 4] {
            let mut ir = IrBuilder::new(&[2, 1]);
            let p = ir.address(Address::Local(0));
            let unknown = ir.load(ValueType::WORD, p);
            let va = ir.address(Address::Local(1));
            let value = ir.load(ValueType::BYTE, va);
            let g = ir.global("g");
            let x = ir.load(scalar(width), g);
            let seven = ir.constant(scalar(width), 7);
            let before = ir.binary(scalar(width), Binary::Mul, x, seven);
            let out = ir.global("out");
            ir.store(out, before);
            let pointer = if escaped {
                ir.address(Address::Value(x))
            } else {
                unknown
            };
            ir.store(pointer, value);
            let after = ir.binary(scalar(width), Binary::Mul, x, seven);
            let program = ir.program(after);
            for reuse in [false, true] {
                let mut n = Native::program(&program, options(reuse));
                for seed in [0u32, 1, 0x7F, 0x80, 0xFF, 0x1234, 0x80000000, u32::MAX] {
                    for value in [0u8, 1, 127, 128, 255] {
                        put(&mut n, "g", seed, width as usize);
                        let slot = n.labels[&format!("__eb_value_probe_{x}")];
                        let expected =
                            ((seed & !255) | u32::from(value)).wrapping_mul(7) & scalar_mask(width);
                        assert_eq!(n.call("probe",&[slot.into(),value.into()]),expected,"escaped{escaped} width{width} reuse{reuse} seed{seed:X} value{value}; {}",n.dir.display());
                        assert_eq!(
                            n.data("out", width as usize),
                            &seed.wrapping_mul(7).to_le_bytes()[..width as usize]
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn retaining_a_wide_conversion_cannot_increase_delivered_code_or_ram() {
    use c99::ir::*;
    let mut ir = IrBuilder::new(&[1]);
    let arg = ir.address(Address::Local(0));
    let byte = ir.load(ValueType::BYTE, arg);
    let wide = scalar(4);
    let first = ir.value(wide, |dst| Inst::Cast {
        dst,
        src: byte,
        boolean: false,
    });
    let g = ir.global("g");
    ir.store(g, first);
    let h = ir.global("h");
    let four = ir.constant(ValueType::WORD, 4);
    let h4 = ir.binary(ValueType::WORD, Binary::Add, h, four);
    let a = ir.load(wide, h);
    let b = ir.load(wide, h4);
    let sum = ir.binary(wide, Binary::Add, a, b);
    let out = ir.global("out");
    ir.store(out, sum);
    let after = ir.value(wide, |dst| Inst::Cast {
        dst,
        src: byte,
        boolean: false,
    });
    let program = ir.program(after);
    let mut forced = program.clone();
    *forced.functions[0]
        .instructions
        .iter_mut()
        .find(|i| matches!(i,Inst::Cast{dst,..}if*dst==after))
        .unwrap() = Inst::Copy {
        dst: after,
        src: first,
    };
    let mut baseline = Native::program(&program, options(false));
    let mut candidate = Native::program(&forced, options(false));
    let mut delivered = Native::program(&program, options(true));
    eprintln!(
        "wide-conversion reuse CODE {}/{}/{}, BSS {}/{}/{} baseline/candidate/delivered",
        baseline.code, candidate.code, delivered.code, baseline.bss, candidate.bss, delivered.bss
    );
    assert!(delivered.code <= baseline.code);
    assert!(delivered.bss <= baseline.bss);
    // This deliberately pressures four-byte capture lifetime. If allocation
    // improves later, semantic/non-growth assertions remain the stable contract.
    if candidate.code > baseline.code || candidate.bss > baseline.bss {
        assert_eq!(
            (delivered.code, delivered.bss),
            (baseline.code, baseline.bss)
        );
    }
    for x in 0..=255u8 {
        for n in [&mut baseline, &mut candidate, &mut delivered] {
            put(n, "h", 0x12345678, 4);
            n.region("h", 8)[4..].copy_from_slice(&0xFEDCBA98u32.to_le_bytes());
            assert_eq!(n.call("probe", &[x.into()]), u32::from(x));
            assert_eq!(n.data("g", 4), u32::from(x).to_le_bytes());
            assert_eq!(n.data("out", 4), 0x11111110u32.to_le_bytes());
        }
    }
}

#[test]
fn adjacent_fields_share_one_scaled_address_without_reordering_stores() {
    let source = r#"
        #include <stdint.h>
        typedef struct { uint8_t a, b, c, d; } record_t;
        record_t rows[256];
        static void put_row(uint8_t i, uint8_t a, uint8_t d, uint8_t b, uint8_t c) {
            rows[i].a = a;
            rows[i].d = d;
            rows[i].b = b;
            rows[i].c = c;
        }
        void update(uint8_t i) {
            put_row(i, 23, 44, 56, 78);
            put_row(i + 1, 22, 33, 44, 55);
            put_row(i + 2, 11, 33, 44, 55);
        }
    "#;
    let program = c99::compile(source, &[], &["update".into()], true).unwrap();
    let mut baseline = Native::program(
        &program,
        z80::backend::EmitOptions {
            address_retention: false,
            ..Default::default()
        },
    );
    let mut selected = Native::program(&program, Default::default());
    assert!(selected.code < baseline.code);
    assert!(selected.bss <= baseline.bss);
    let [selected_cycles, baseline_cycles] = [&mut selected, &mut baseline].map(|image| {
        let mut cycles = 0;
        let start = image.labels["rows"];
        image.cpu.trace(start, 1024);
        let mut expected = [0; 1024];
        for i in 0..=u8::MAX {
            let mut writes = vec![];
            for (j, row) in [[23, 56, 78, 44], [22, 44, 55, 33], [11, 44, 55, 33]]
                .into_iter()
                .enumerate()
            {
                let at = usize::from(i.wrapping_add(j as u8)) * 4;
                expected[at..at + 4].copy_from_slice(&row);
                for field in [0, 3, 1, 2] {
                    writes.push(Access::Write {
                        address: start + (at + field) as u16,
                        value: row[field],
                    });
                }
            }
            image.call("update", &[u32::from(i)]);
            cycles += image.cpu.cycles;
            assert_eq!(image.cpu.accesses, writes);
            assert_eq!(image.data("rows", 1024), expected);
        }
        cycles
    });
    assert!(selected_cycles < baseline_cycles);
}
