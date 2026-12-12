//! Native/host coverage for isolating scalar spills from aggregate snapshots.
#[path = "z80_ir_support/mod.rs"]
mod support;
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99, z80};
use support::{hosts, put, IrBuilder, Native};
use z80_support::Access;
fn options(isolate: bool) -> z80::backend::EmitOptions {
    z80::backend::EmitOptions {
        aggregate_isolation: isolate,
        expression_reuse: false,
        spill_promotion: false,
        ..Default::default()
    }
}
const SOURCE: &str = r#"
#include <cc8b.h>
typedef struct {uint8_t bytes[7];} Packet;
Packet banks[3];
uint8_t output[64];
volatile uint8_t io;
Packet pick(uint8_t index) {return banks[(uint8_t)(index&1u)];}
Packet alter(Packet p,uint8_t delta) {
    p.bytes[0]=(uint8_t)(p.bytes[0]+delta);
    p.bytes[6]=(uint8_t)(p.bytes[6]^delta);
    return p;
}
Packet leaf(Packet p,uint8_t value) {p.bytes[2]=(uint8_t)(p.bytes[0]+value);return p;}
Packet middle(Packet p,uint8_t value) {
    Packet changed=leaf(p,value);
    p.bytes[0]=(uint8_t)(p.bytes[0]+changed.bytes[2]);
    return p;
}
Packet chain(Packet p,uint8_t value) {
    Packet changed=middle(p,value);
    changed.bytes[6]=(uint8_t)(changed.bytes[6]+p.bytes[6]);
    return changed;
}
uint16_t run(uint8_t index,uint8_t delta) {
    Packet first=pick(index);
    Packet second=alter(first,delta);
    Packet third=pick((uint8_t)(index^1u));
    banks[0]=second;banks[1]=first;banks[2]=third;
    uint16_t sum=(uint16_t)((uint16_t)first.bytes[0]*first.bytes[6]);
    output[0]=first.bytes[0];output[1]=second.bytes[0];output[2]=third.bytes[0];
    return (uint16_t)(sum+(uint16_t)second.bytes[0]*second.bytes[6]);
}
void overlap(uint8_t choose) {
    Packet captured=banks[0];
    Packet *destination=choose!=0u?&banks[1]:&banks[0];
    *destination=captured;
    ++banks[0].bytes[0];
    output[0]=captured.bytes[0];output[1]=captured.bytes[6];
}
void poke_byte(uint8_t *pointer,uint8_t value) {*pointer=value;io=(uint8_t)(io+1u);}
uint16_t pointer_escape(uint8_t value) {
    Packet p=banks[0];uint8_t *pointer=&p.bytes[3];
    poke_byte(pointer,value);Packet captured=p;
    poke_byte(pointer,(uint8_t)(value+1u));
    return (uint16_t)(((uint16_t)captured.bytes[3]<<8)|p.bytes[3]);
}
uint16_t deep(uint8_t value) {
    Packet before=pick(0u);Packet after=chain(before,value);
    banks[0]=after;banks[1]=before;
    return (uint16_t)(((uint16_t)before.bytes[0]<<8)|after.bytes[0]);
}
Packet public_packet(uint8_t index,uint8_t value) {
    Packet p=pick(index);Packet q=alter(p,value);
    return q;
}
"#;
const ROOTS: [&str; 5] = ["run", "overlap", "pointer_escape", "deep", "public_packet"];
fn native(frontend: bool, isolate: bool) -> Native {
    let program = c99::compile(SOURCE, &[], &ROOTS.map(str::to_owned), frontend).unwrap();
    Native::program(&program, options(isolate))
}
fn initialize(n: &mut Native, seed: u8) {
    for (i, b) in n.region("banks", 21).iter_mut().enumerate() {
        *b = seed.wrapping_add((i as u8).wrapping_mul(13));
    }
    for (i, b) in n.region("output", 64).iter_mut().enumerate() {
        *b = seed ^ (i as u8);
    }
    n.region("io", 1)[0] = 3;
}
fn capture(n: &Native, result: u32) -> Vec<u8> {
    let mut bytes = n.data("banks", 21).to_vec();
    bytes.extend_from_slice(n.data("output", 64));
    bytes.extend_from_slice(n.data("io", 1));
    bytes.extend_from_slice(&(result as u16).to_le_bytes());
    bytes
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
fn aggregate_calls_aliases_and_caller_local_pointers_match_gcc_and_clang() {
    let mut expected = vec![];
    for frontend in [false, true] {
        let mut old = native(frontend, false);
        let mut new = native(frontend, true);
        assert!(new.code <= old.code);
        assert!(new.bss <= old.bss);
        eprintln!(
            "aggregate corpus frontend{frontend}: CODE {}->{}, BSS {}->{}",
            old.code, new.code, old.bss, new.bss
        );
        let mut stream = vec![];
        for n in [&mut old, &mut new] {
            n.cpu.trace(n.labels["banks"], 21);
            n.cpu.trace(n.labels["output"], 64);
            n.cpu.trace(n.labels["io"], 1);
        }
        for seed in [0u8, 1, 127, 128, 255] {
            for value in 0..=255u8 {
                let mut cases = vec![
                    ("pointer_escape", vec![value.into()]),
                    ("deep", vec![value.into()]),
                ];
                for index in [0u32, 1, 255] {
                    cases.push(("run", vec![index, value.into()]));
                }
                for choose in [0u32, 1] {
                    cases.push(("overlap", vec![choose]));
                }
                for (name, args) in cases {
                    initialize(&mut old, seed);
                    initialize(&mut new, seed);
                    let a = old.call(name, &args);
                    let b = new.call(name, &args);
                    assert_eq!(
                        capture(&old, a),
                        capture(&new, b),
                        "{name}{args:?} seed{seed} frontend{frontend}"
                    );
                    assert_eq!(
                        writes(&old),
                        writes(&new),
                        "public write sequence {name}{args:?}"
                    );
                    if name == "pointer_escape" {
                        assert_eq!(
                            b,
                            (u32::from(value) << 8) | u32::from(value.wrapping_add(1))
                        );
                        assert_eq!(new.data("io", 1), [5]);
                    }
                    stream.extend(capture(&new, b));
                }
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
static void init(uint8_t seed){for(uint8_t i=0;i<21;i++)((uint8_t*)banks)[i]=(uint8_t)(seed+i*13u);for(uint8_t i=0;i<64;i++)output[i]=(uint8_t)(seed^i);io=3;}
static void emit(uint16_t value){fwrite(banks,1,21,stdout);fwrite(output,1,64,stdout);putchar(io);putchar((uint8_t)value);putchar((uint8_t)(value>>8));}
int main(void){const uint8_t seeds[]={0,1,127,128,255},indices[]={0,1,255};for(uint8_t s=0;s<5;s++)for(uint16_t v=0;v<256;v++){uint8_t seed=seeds[s],value=(uint8_t)v;init(seed);emit(pointer_escape(value));init(seed);emit(deep(value));for(uint8_t i=0;i<3;i++){init(seed);emit(run(indices[i],value));}for(uint8_t c=0;c<2;c++){init(seed);overlap(c);emit(0);}}return 0;}
"#;
    hosts(&format!("{SOURCE}{driver}"), &expected);
}
#[test]
fn public_aggregate_returns_keep_every_byte_and_prior_results_are_captured() {
    for frontend in [false, true] {
        let mut old = native(frontend, false);
        let mut new = native(frontend, true);
        for seed in [0u8, 127, 255] {
            for index in [0u32, 1, 255] {
                for value in 0..=255u8 {
                    for n in [&mut old, &mut new] {
                        initialize(n, seed);
                        let start = (index as usize & 1) * 7;
                        let mut expected = n.data("banks", 21)[start..start + 7].to_vec();
                        expected[0] = expected[0].wrapping_add(value);
                        expected[6] ^= value;
                        n.args("public_packet", &[index, value.into()]);
                        n.cpu.call(n.labels["public_packet"]).unwrap();
                        assert_eq!(n.data("public_packet__result", 7), expected);
                    }
                }
            }
        }
    }
}
#[test]
fn escaped_aggregate_storage_never_overlaps_live_scalar_snapshots() {
    use c99::ir::*;
    let aggregate = ValueType {
        size: 7,
        signed: false,
    };
    let mut ir = IrBuilder::new(&[]);
    let g = ir.global("g");
    let bulk = ir.load(aggregate, g);
    let escaped = ir.address(Address::Value(bulk));
    let offset = ir.constant(ValueType::WORD, 3);
    let pointer = ir.binary(ValueType::WORD, Binary::Add, escaped, offset);
    let h = ir.global("h");
    let scalar = ir.load(ValueType::BYTE, h);
    let value = ir.constant(ValueType::BYTE, 0xC3);
    ir.store(pointer, value);
    let after = ir.load(ValueType::BYTE, pointer);
    let out = ir.global("out");
    ir.store(out, bulk);
    let high = ir.value(ValueType::WORD, |dst| Inst::Cast {
        dst,
        src: scalar,
        boolean: false,
    });
    let eight = ir.constant(ValueType::BYTE, 8);
    let shifted = ir.binary(ValueType::WORD, Binary::Shl, high, eight);
    let low = ir.value(ValueType::WORD, |dst| Inst::Cast {
        dst,
        src: after,
        boolean: false,
    });
    let result = ir.binary(ValueType::WORD, Binary::Or, shifted, low);
    let program = ir.program(result);
    for isolate in [false, true] {
        let mut n = Native::program(&program, options(isolate));
        for seed in 0..=255u8 {
            for (i, b) in n.region("g", 8).iter_mut().enumerate() {
                *b = seed.wrapping_add(i as u8);
            }
            put(&mut n, "h", u32::from(seed), 1);
            assert_eq!(n.call("probe", &[]), (u32::from(seed) << 8) | 0xC3);
            let mut expected = (0..7).map(|i| seed.wrapping_add(i)).collect::<Vec<_>>();
            expected[3] = 0xC3;
            assert_eq!(n.data("out", 7), expected);
            let bulk_addr = n.labels[&format!("__eb_value_probe_{bulk}")];
            let scalar_addr = n.labels[&format!("__eb_value_probe_{scalar}")];
            assert!(scalar_addr < bulk_addr || scalar_addr >= bulk_addr + 7);
        }
    }
}

#[test]
fn isolation_is_declined_when_the_single_activation_has_no_spare_ram() {
    use c99::ir::*;
    let mut ir = IrBuilder::new(&[]);
    let g = ir.global("g");
    let bulk = ir.load(
        ValueType {
            size: 7,
            signed: false,
        },
        g,
    );
    let out = ir.global("out");
    ir.store(out, bulk);
    let h = ir.global("h");
    let byte = ir.load(ValueType::BYTE, h);
    let one = ir.constant(ValueType::BYTE, 1);
    let result = ir.binary(ValueType::BYTE, Binary::Add, byte, one);
    let program = ir.program(result);
    let mut old = Native::program(&program, options(false));
    let mut new = Native::program(&program, options(true));
    let bulk_addr = old.labels[&format!("__eb_value_probe_{bulk}")];
    let scalar_addr = old.labels[&format!("__eb_value_probe_{byte}")];
    assert!(
        scalar_addr >= bulk_addr && scalar_addr < bulk_addr + 7,
        "fixture must place sequential lifetimes in shared bytes"
    );
    assert_eq!(new.bss, old.bss);
    assert_eq!(new.code, old.code);
    for seed in 0..=255u8 {
        for n in [&mut old, &mut new] {
            for (i, b) in n.region("g", 8).iter_mut().enumerate() {
                *b = seed.wrapping_add(i as u8);
            }
            put(n, "h", seed.into(), 1);
            assert_eq!(n.call("probe", &[]), u32::from(seed.wrapping_add(1)));
            let expected = (0..7).map(|i| seed.wrapping_add(i)).collect::<Vec<_>>();
            assert_eq!(n.data("out", 7), expected);
        }
    }
}
