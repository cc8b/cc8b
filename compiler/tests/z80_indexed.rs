//! Independent documented IX/IY opcode and generated indexed-address tests.
//! Timing/encoding reference: Zilog UM008011-0816, printed pp75-87,100-106,
//! 168-171. https://www.zilog.com/docs/z80/um0080.pdf
//! Accessible mirror used for verification:
//! https://www.homecomputermuseum.nl/wp-content/uploads/2025/02/Z80_CPU_Users_Manual_2016.pdf
include!("z80_support/optimizer.rs");
#[path = "z80_ir_support/mod.rs"]
mod support;
#[path = "z80_support/mod.rs"]
mod z80_support;
use z80_support::{Access, Cpu, C, H, N, PV, S, Z};
fn set_register(cpu: &mut Cpu, reg: u8, value: u8) {
    match reg {
        0 => cpu.b = value,
        1 => cpu.c = value,
        2 => cpu.d = value,
        3 => cpu.e = value,
        4 => cpu.h = value,
        5 => cpu.l = value,
        7 => cpu.a = value,
        _ => panic!("not an ordinary byte register"),
    }
}
fn register(cpu: &Cpu, reg: u8) -> u8 {
    match reg {
        0 => cpu.b,
        1 => cpu.c,
        2 => cpu.d,
        3 => cpu.e,
        4 => cpu.h,
        5 => cpu.l,
        7 => cpu.a,
        _ => panic!("not an ordinary byte register"),
    }
}
fn index(cpu: &mut Cpu, prefix: u8, base: u16) {
    cpu.ix = if prefix == 0xdd { base } else { 0xA55A };
    cpu.iy = if prefix == 0xfd { base } else { 0x5AA5 };
}
#[test]
fn hardcoded_index_pair_loads_flags_bus_order_and_opcode_profiling() {
    for prefix in [0xDD, 0xFD] {
        let mut cpu = Cpu::new(
            &[prefix, 0x21, 0x34, 0x92, prefix, 0x2A, 0xFF, 0x8F],
            0x4000,
        );
        cpu.memory[0x8FFF] = 0xCD;
        cpu.memory[0x9000] = 0xAB;
        cpu.trace(0x8FFF, 2);
        cpu.f = 0xFF;
        cpu.set_hl(0x1234);
        cpu.enable_profile(true);
        cpu.step().unwrap();
        assert_eq!(if prefix == 0xDD { cpu.ix } else { cpu.iy }, 0x9234);
        assert_eq!(cpu.cycles, 14);
        assert_eq!(cpu.f, 0xFF);
        assert_eq!(cpu.hl(), 0x1234);
        cpu.step().unwrap();
        assert_eq!(if prefix == 0xDD { cpu.ix } else { cpu.iy }, 0xABCD);
        assert_eq!(cpu.cycles, 34);
        assert_eq!(cpu.f, 0xFF);
        assert_eq!(cpu.hl(), 0x1234);
        assert_eq!(
            cpu.accesses,
            [
                Access::Read {
                    address: 0x8FFF,
                    value: 0xCD
                },
                Access::Read {
                    address: 0x9000,
                    value: 0xAB
                }
            ]
        );
        let profile = cpu.profile_cycles.as_ref().unwrap();
        assert_eq!(profile[0x4000], 14);
        assert_eq!(profile[0x4004], 20);
        assert!(profile[0x4001..0x4004].iter().all(|&n| n == 0));
        assert!(profile[0x4005..0x4008].iter().all(|&n| n == 0));
        let mut wrapped = Cpu::new(&[prefix, 0x2A, 0xFF, 0xFF], 0x4000);
        wrapped.memory[0xFFFF] = 0x78;
        wrapped.memory[0] = 0x56;
        wrapped.trace(0xFFFF, 1);
        wrapped.trace(0, 1);
        wrapped.step().unwrap();
        assert_eq!(
            if prefix == 0xDD {
                wrapped.ix
            } else {
                wrapped.iy
            },
            0x5678
        );
        assert_eq!(
            wrapped.accesses,
            [
                Access::Read {
                    address: 0xFFFF,
                    value: 0x78
                },
                Access::Read {
                    address: 0,
                    value: 0x56
                }
            ]
        );
    }
}
#[test]
fn hardcoded_index_load_store_forms_use_real_h_l_and_every_signed_displacement() {
    for prefix in [0xDD, 0xFD] {
        for reg in [0u8, 1, 2, 3, 4, 5, 7] {
            let mut cpu = Cpu::new(
                &[
                    prefix,
                    0x46 | (reg << 3),
                    0,
                    prefix,
                    0x70 | reg,
                    0,
                    prefix,
                    0x36,
                    0,
                    0,
                ],
                0x4000,
            );
            cpu.allow_memory(0x8F80, 256);
            cpu.trace(0x8F80, 256);
            for displacement in 0..=255u8 {
                for flags in [0, 0xD7, 0xFF] {
                    let address = 0x9000u16.wrapping_add_signed(i16::from(displacement as i8));
                    let value = displacement.wrapping_mul(13).wrapping_add(reg);
                    index(&mut cpu, prefix, 0x9000);
                    cpu.f = flags;
                    cpu.pc = 0x4000;
                    cpu.cycles = 0;
                    cpu.accesses.clear();
                    cpu.memory[0x4002] = displacement;
                    cpu.memory[address as usize] = value;
                    cpu.set_hl(0x1234);
                    cpu.step().unwrap();
                    assert_eq!(register(&cpu, reg), value);
                    assert_eq!(cpu.cycles, 19);
                    assert_eq!(cpu.f, flags);
                    assert_eq!(cpu.accesses, [Access::Read { address, value }]);
                    assert_eq!(if prefix == 0xDD { cpu.ix } else { cpu.iy }, 0x9000);
                    cpu.pc = 0x4003;
                    cpu.cycles = 0;
                    cpu.accesses.clear();
                    cpu.memory[0x4005] = displacement;
                    set_register(&mut cpu, reg, !value);
                    cpu.step().unwrap();
                    assert_eq!(cpu.memory[address as usize], !value);
                    assert_eq!(cpu.cycles, 19);
                    assert_eq!(cpu.f, flags);
                    assert_eq!(
                        cpu.accesses,
                        [Access::Write {
                            address,
                            value: !value
                        }]
                    );
                    cpu.pc = 0x4006;
                    cpu.cycles = 0;
                    cpu.accesses.clear();
                    cpu.memory[0x4008] = displacement;
                    cpu.memory[0x4009] = 0xC3;
                    cpu.step().unwrap();
                    assert_eq!(cpu.cycles, 19);
                    assert_eq!(cpu.f, flags);
                    assert_eq!(
                        cpu.accesses,
                        [Access::Write {
                            address,
                            value: 0xC3
                        }]
                    );
                }
            }
        }
    }
    for prefix in [0xDD, 0xFD] {
        let mut cpu = Cpu::new(&[prefix, 0x36, 1, 0xC3, prefix, 0x7E, 1], 0x4000);
        cpu.allow_memory(0, 1);
        cpu.trace(0, 1);
        index(&mut cpu, prefix, 0xFFFF);
        cpu.step().unwrap();
        cpu.step().unwrap();
        assert_eq!(cpu.a, 0xC3);
        assert_eq!(
            cpu.accesses,
            [
                Access::Write {
                    address: 0,
                    value: 0xC3
                },
                Access::Read {
                    address: 0,
                    value: 0xC3
                }
            ]
        );
    }
}
#[test]
fn hardcoded_index_inc_dec_preserve_carry_and_match_full_byte_flag_boundaries() {
    for prefix in [0xDD, 0xFD] {
        for decrement in [false, true] {
            let mut cpu = Cpu::new(&[prefix, if decrement { 0x35 } else { 0x34 }, 0x80], 0x4000);
            cpu.allow_memory(0x9000, 1);
            cpu.trace(0x9000, 1);
            index(&mut cpu, prefix, 0x9080);
            for old in 0..=255u8 {
                for flags in 0..=255u8 {
                    let result = if decrement {
                        old.wrapping_sub(1)
                    } else {
                        old.wrapping_add(1)
                    };
                    let expected = (flags & C)
                        | (result & (S | 0x28))
                        | if result == 0 { Z } else { 0 }
                        | if (!decrement && old & 15 == 15) || (decrement && old & 15 == 0) {
                            H
                        } else {
                            0
                        }
                        | if (!decrement && old == 127) || (decrement && old == 128) {
                            PV
                        } else {
                            0
                        }
                        | if decrement { N } else { 0 };
                    cpu.memory[0x9000] = old;
                    cpu.pc = 0x4000;
                    cpu.cycles = 0;
                    cpu.accesses.clear();
                    cpu.f = flags;
                    cpu.step().unwrap();
                    assert_eq!(cpu.f, expected);
                    assert_eq!(cpu.cycles, 23);
                    assert_eq!(
                        cpu.accesses,
                        [
                            Access::Read {
                                address: 0x9000,
                                value: old
                            },
                            Access::Write {
                                address: 0x9000,
                                value: result
                            }
                        ]
                    );
                }
            }
        }
    }
}
fn alu_reference(op: u8, left: u8, right: u8, carry: u8) -> (u8, u8) {
    if matches!(op, 4..=6) {
        let value = match op {
            4 => left & right,
            5 => left ^ right,
            _ => left | right,
        };
        let flags = (value & (S | 0x28))
            | if value == 0 { Z } else { 0 }
            | if value.count_ones() % 2 == 0 { PV } else { 0 }
            | if op == 4 { H } else { 0 };
        return (value, flags);
    }
    let incoming = if matches!(op, 1 | 3) {
        i32::from(carry)
    } else {
        0
    };
    let subtract = matches!(op, 2 | 3 | 7);
    let raw = if subtract {
        i32::from(left) - i32::from(right) - incoming
    } else {
        i32::from(left) + i32::from(right) + incoming
    };
    let signed = if subtract {
        i32::from(left as i8) - i32::from(right as i8) - incoming
    } else {
        i32::from(left as i8) + i32::from(right as i8) + incoming
    };
    let half = if subtract {
        i32::from(left & 15) - i32::from(right & 15) - incoming
    } else {
        i32::from(left & 15) + i32::from(right & 15) + incoming
    };
    let value = raw as u8;
    let flags = (value & S)
        | (if op == 7 { right } else { value } & 0x28)
        | if value == 0 { Z } else { 0 }
        | if !(-128..=127).contains(&signed) {
            PV
        } else {
            0
        }
        | if !(0..=15).contains(&half) { H } else { 0 }
        | if !(0..=255).contains(&raw) { C } else { 0 }
        | if subtract { N } else { 0 };
    (if op == 7 { left } else { value }, flags)
}
#[test]
fn hardcoded_index_alu_exhausts_all_operands_flags_and_carries() {
    for prefix in [0xDD, 0xFD] {
        for op in 0..8u8 {
            let mut cpu = Cpu::new(&[prefix, 0x86 | (op << 3), 0xFF], 0x4000);
            index(&mut cpu, prefix, 0x9001);
            cpu.trace(0x9000, 1);
            for carry in [0u8, 1] {
                for left in 0..=255u8 {
                    for right in 0..=255u8 {
                        cpu.a = left;
                        cpu.f = 0xD6 | carry;
                        cpu.memory[0x9000] = right;
                        cpu.pc = 0x4000;
                        cpu.cycles = 0;
                        cpu.accesses.clear();
                        cpu.step().unwrap();
                        let (expected, flags) = alu_reference(op, left, right, carry);
                        assert_eq!(
                            (cpu.a, cpu.f),
                            (expected, flags),
                            "prefix{prefix:X} op{op} {left} {right} C{carry}"
                        );
                        assert_eq!(cpu.cycles, 19);
                        assert_eq!(
                            cpu.accesses,
                            [Access::Read {
                                address: 0x9000,
                                value: right
                            }]
                        );
                    }
                }
            }
        }
    }
}
#[test]
fn indexed_executor_keeps_index_bases_across_ldir_and_rejects_unknown_forms() {
    let mut cpu = Cpu::new(
        &[
            0xDD, 0x21, 0x34, 0x12, 0xFD, 0x21, 0x78, 0x56, 0x21, 0, 0x90, 0x11, 0, 0x91, 0x01, 2,
            0, 0xED, 0xB0, 0xC9,
        ],
        0x4000,
    );
    cpu.allow_memory(0x9000, 0x200);
    cpu.memory[0x9000..0x9002].copy_from_slice(&[0x37, 0xA6]);
    cpu.call(0x4000).unwrap();
    assert_eq!((cpu.ix, cpu.iy), (0x1234, 0x5678));
    assert_eq!(&cpu.memory[0x9100..0x9102], &[0x37, 0xA6]);
    assert_eq!(cpu.cycles, 105);
    for prefix in [0xDD, 0xFD] {
        for opcode in [0x00, 0x23, 0x24, 0x44, 0x76, 0xCB, 0xE5] {
            let mut bad = Cpu::new(&[prefix, opcode, 0, 0], 0x4000);
            assert!(bad.step().unwrap_err().contains("unsupported"));
        }
        let mut bad = Cpu::new(&[prefix, 0x36, 0, 0x99], 0x4000);
        index(&mut bad, prefix, 0x4000);
        assert!(bad
            .step()
            .unwrap_err()
            .contains("write outside allowed RAM"));
        assert_eq!(bad.memory[0x4000], prefix);
        let mut short = Cpu::new(&[prefix, 0x7E], 0x4000);
        assert!(short.step().unwrap_err().contains("fetch outside code"));
    }
}

use eightbit_c::{c99, z80};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
use support::{hosts, Native};
fn options(indexed: bool) -> z80::backend::EmitOptions {
    z80::backend::EmitOptions {
        indexed_addressing: indexed,
        spill_webs: false,
        ..Default::default()
    }
}

#[test]
fn guarded_array_pointer_survives_a_conditional_call_without_changing_other_records() {
    let source = r#"
        #include <stdint.h>
        typedef struct {uint8_t field[17];} Record;
        Record records[9];
        static void update(Record *p) {
            p->field[7] += p->field[3];
            if (p->field[5] & 1u) ++p->field[14];
            p->field[16] = p->field[7] ^ p->field[14];
        }
        void run(uint8_t index) {
            if (index >= 9u) return;
            Record *selected = &records[index];
            if (selected->field[0]) update(selected);
        }
    "#;
    let program = c99::compile(source, &[], &["run".into()], true).unwrap();
    let mut native = Native::program(&program, options(true));
    let asm = fs::read_to_string(native.dir.join("program.asm")).unwrap();
    // The base can arrive through LD IX,(nn) or a saved pair via POP IX.
    // Check the indexed field access itself, independent of that choice.
    assert!(asm.contains("(ix+16)"), "{asm}");
    for index in 0..=255u8 {
        for seed in [0u8, 1, 2, 127, 254, 255] {
            let mut expected = [0; 9 * 17];
            for (i, byte) in expected.iter_mut().enumerate() {
                *byte = seed.wrapping_add((i as u8).wrapping_mul(19));
            }
            native
                .region("records", expected.len())
                .copy_from_slice(&expected);
            native.call("run", &[index.into()]);
            if let Some(p) = expected.chunks_exact_mut(17).nth(usize::from(index)) {
                if p[0] != 0 {
                    p[7] = p[7].wrapping_add(p[3]);
                    p[14] = p[14].wrapping_add(p[5] & 1);
                    p[16] = p[7] ^ p[14];
                }
            }
            assert_eq!(
                native.data("records", expected.len()),
                expected,
                "index {index}, seed {seed}"
            );
        }
    }
}

const SOURCE: &str = r#"
#include <cc8b.h>
typedef struct {uint8_t b[16];} Record;
typedef struct {uint8_t a,b;uint16_t word;uint8_t c,d;uint16_t last;} Wide;
Record records[2];Wide wide[2];volatile Record device;
static uint8_t kernel(Record *p,uint8_t x) {
    p->b[1]=(uint8_t)(p->b[1]+x);p->b[7]=(uint8_t)(p->b[3]^x);
    p->b[12]=(uint8_t)(p->b[10]+p->b[5]);--p->b[8];
    p->b[14]=(uint8_t)(p->b[2]+p->b[6]);
    return (uint8_t)(p->b[1]+p->b[12]+p->b[8]+p->b[14]);
}
static uint8_t alias_kernel(uint8_t *p,uint8_t *q,uint8_t x) {
    p[3]=x;uint8_t before=q[3];p[8]=(uint8_t)(q[7]+before);
    p[1]=(uint8_t)(p[3]^q[2]);return (uint8_t)(p[8]+q[8]+p[1]);
}
static uint8_t loop_kernel(Record *p,uint8_t count) {
    while(count!=0u){p->b[1]=(uint8_t)(p->b[1]+p->b[8]);p->b[7]=(uint8_t)(p->b[7]^count);--count;}
    return p->b[1];
}
static uint8_t touch(Record *p) {++p->b[1];++p->b[7];++p->b[12];++p->b[3];return (uint8_t)(p->b[1]+p->b[12]);}
static uint8_t callbacks(Record *p,Record *q,uint8_t x) {
    uint8_t before=(uint8_t)(p->b[1]+p->b[7]);p->b[8]=x;
    uint8_t other=touch(q);p->b[12]=(uint8_t)(p->b[3]+other);
    return (uint8_t)(before+p->b[1]+p->b[12]);
}
static uint16_t wide_kernel(Wide *p,uint16_t value) {
    uint16_t before=p->word;p->word=(uint16_t)(p->word+value);
    p->last=(uint16_t)(p->last^before);return (uint16_t)(p->word+p->last);
}
uint8_t run(uint8_t choice,uint8_t x) {if((choice&1u)!=0u)return kernel(&records[1],x);return kernel(&records[0],x);}
uint8_t aliases(uint8_t choice,uint8_t x) {if(choice==0u)return alias_kernel(records[0].b,records[0].b,x);if(choice==1u)return alias_kernel(records[0].b,records[0].b+1,x);return alias_kernel(records[1].b,records[0].b,x);}
uint8_t loops(uint8_t choice,uint8_t count) {if((choice&1u)!=0u)return loop_kernel(&records[1],count);return loop_kernel(&records[0],count);}
uint8_t calls(uint8_t choice,uint8_t x) {if((choice&1u)!=0u)return callbacks(&records[0],&records[0],x);return callbacks(&records[0],&records[1],x);}
uint16_t words(uint8_t choice,uint16_t value) {if((choice&1u)!=0u)return wide_kernel(&wide[1],value);return wide_kernel(&wide[0],value);}
uint8_t volatile_fields(uint8_t value) {uint8_t a=device.b[1],b=device.b[1];device.b[7]=value;device.b[3]=(uint8_t)(a+b);return device.b[7];}
"#;
const ROOTS: [&str; 6] = [
    "run",
    "aliases",
    "loops",
    "calls",
    "words",
    "volatile_fields",
];
fn initialize(n: &mut Native, seed: u8) {
    for (name, size) in [("records", 32), ("wide", 16), ("device", 16)] {
        for (i, b) in n.region(name, size).iter_mut().enumerate() {
            *b = seed.wrapping_add((i as u8).wrapping_mul(17));
        }
    }
}
fn capture(n: &Native, result: u32) -> Vec<u8> {
    let mut bytes = n.data("records", 32).to_vec();
    bytes.extend_from_slice(n.data("wide", 16));
    bytes.extend_from_slice(n.data("device", 16));
    bytes.extend_from_slice(&(result as u16).to_le_bytes());
    bytes
}
#[test]
fn generated_indexed_records_aliases_calls_loops_and_words_match_both_host_compilers() {
    let mut expected = vec![];
    // Also isolate indexing from ordinary-load reuse. With reuse disabled
    // every individual read and write must match, even for ordinary RAM.
    for (frontend, reuse) in [(false, false), (false, true), (true, false), (true, true)] {
        let program = c99::compile(SOURCE, &[], &ROOTS.map(str::to_owned), frontend).unwrap();
        let build = |indexed| z80::backend::EmitOptions {
            global_reuse: reuse,
            ..options(indexed)
        };
        let mut old = Native::program(&program, build(false));
        let mut new = Native::program(&program, build(true));
        let assembly = fs::read_to_string(new.dir.join("program.asm")).unwrap();
        assert!(new.code <= old.code);
        assert!(new.bss <= old.bss);
        if !frontend {
            assert!(
                assembly.contains("ld ix,"),
                "fixture must exercise indexed selection: {}",
                new.dir.display()
            );
        }
        eprintln!(
            "indexed C corpus frontend={frontend} reuse={reuse}: CODE {}->{}, BSS {}->{}",
            old.code, new.code, old.bss, new.bss
        );
        for n in [&mut old, &mut new] {
            for (name, size) in [("records", 32), ("wide", 16), ("device", 16)] {
                n.cpu.trace(n.labels[name], size);
            }
        }
        let mut stream = vec![];
        for seed in [0u8, 1, 127, 128, 255] {
            for value in 0..=255u8 {
                let mut cases = vec![("volatile_fields", vec![value.into()])];
                for choice in [0u32, 1, 2] {
                    for name in ["run", "aliases", "calls"] {
                        cases.push((name, vec![choice, value.into()]));
                    }
                    cases.push(("loops", vec![choice, u32::from(value & 31)]));
                    cases.push(("words", vec![choice, u32::from(value) * 257]));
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
                    let bus = &mut old.cpu.accesses;
                    if reuse && !frontend && name == "aliases" {
                        // With a stable IX, the store to p[8] cannot touch
                        // p[3]. The second use of p[3] and the final read of
                        // p[1] both use the value from the preceding store.
                        // Keep every q read in order, even when q == p.
                        let p = old.labels["records"] + if args[0] == 2 { 16 } else { 0 };
                        let address = p + 3;
                        assert_eq!(bus[0], Access::Write { address, value });
                        assert!(
                            matches!(bus[3], Access::Write { address, .. } if address == p + 8)
                        );
                        assert_eq!(bus.remove(4), Access::Read { address, value });
                        let address = p + 1;
                        let value = old.cpu.memory[usize::from(address)];
                        assert_eq!(bus.pop(), Some(Access::Read { address, value }));
                        assert_eq!(
                            bus.iter()
                                .rev()
                                .find(|op| matches!(op, Access::Write { .. })),
                            Some(&Access::Write { address, value })
                        );
                    }
                    assert_eq!(
                        *bus, new.cpu.accesses,
                        "bus order {name}{args:?} reuse={reuse}"
                    );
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
static void init(uint8_t seed){for(uint8_t i=0;i<32;i++)((uint8_t*)records)[i]=(uint8_t)(seed+i*17u);for(uint8_t i=0;i<16;i++){((uint8_t*)wide)[i]=(uint8_t)(seed+i*17u);device.b[i]=(uint8_t)(seed+i*17u);}}
static void emit(uint16_t result){fwrite(records,1,32,stdout);fwrite(wide,1,16,stdout);for(uint8_t i=0;i<16;i++)putchar(device.b[i]);putchar((uint8_t)result);putchar((uint8_t)(result>>8));}
int main(void){const uint8_t seeds[]={0,1,127,128,255};for(uint8_t s=0;s<5;s++)for(uint16_t v=0;v<256;v++){uint8_t seed=seeds[s],value=(uint8_t)v;init(seed);emit(volatile_fields(value));for(uint8_t c=0;c<3;c++){init(seed);emit(run(c,value));init(seed);emit(aliases(c,value));init(seed);emit(calls(c,value));init(seed);emit(loops(c,(uint8_t)(value&31u)));init(seed);emit(words(c,(uint16_t)(v*257u)));}}return 0;}
"#;
    hosts(&format!("{SOURCE}{driver}"), &expected);
}

static NEXT_RAW: AtomicUsize = AtomicUsize::new(0);
type Slots = BTreeMap<String, (usize, usize)>;
fn raw(source: &str, slots: &Slots) -> (Cpu, usize, PathBuf) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "z80-indexed-{}-{}",
            std::process::id(),
            NEXT_RAW.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&dir).unwrap();
    let mut text = String::from("INPUT EQU 0x9000\nOUTPUT EQU 0x9400\n");
    for (name, (at, _)) in slots {
        text.push_str(&format!("{name} EQU {at}\n"));
    }
    text.push_str("ORG 0x4000\n");
    text.push_str(source);
    let path = dir.join("code.asm");
    fs::write(&path, text).unwrap();
    let binary = path.with_extension("bin");
    let result = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
        .arg("--bin")
        .arg(&path)
        .arg(&binary)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let image = fs::read(binary).unwrap();
    let mut cpu = Cpu::new(&image, 0x4000);
    cpu.allow_memory(0, 0x2000);
    cpu.allow_memory(0x9000, 0x800);
    cpu.trace(0, 0x100);
    cpu.trace(0x9000, 0x800);
    (cpu, image.len(), dir)
}
fn clean(source: &str, slots: &Slots, indexed: bool) -> String {
    machine::clean_with_options(
        source,
        slots,
        &BTreeSet::new(),
        &machine::MachineOptions {
            cfg_registers: true,
            instruction_combine: true,
            address_retention: true,
            memory_updates: true,
            branch_fusion: true,
            indexed_addressing: indexed,
            isolated_frame: true,
            ..Default::default()
        },
    )
}
fn raw_init(cpu: &mut Cpu, pointer: u16, value: u8) {
    for i in 0..0x100 {
        cpu.memory[i] = (i as u8).wrapping_mul(7).wrapping_add(value);
    }
    for i in 0..0x800 {
        cpu.memory[0x9000 + i] = (i as u8)
            .wrapping_mul(13)
            .wrapping_add(((i >> 8) as u8).wrapping_mul(37))
            .wrapping_add(value);
    }
    cpu.memory[0x9000..0x9002].copy_from_slice(&pointer.to_le_bytes());
    cpu.memory[0x1000..0x1100].fill(0xA5);
}
fn equal_raw(before: &Cpu, after: &Cpu) {
    assert_eq!(
        &before.memory[0x9400..0x9420],
        &after.memory[0x9400..0x9420]
    );
    assert_eq!(before.accesses, after.accesses);
}

fn finish_fields(source: &str, options: &machine::MachineOptions) -> Option<String> {
    machine::finish_transfers(source, &Slots::new(), &BTreeSet::new(), options)
}

#[test]
fn nearby_field_reads_walk_hl_in_order_across_pages_and_wraparound() {
    let source = "ld hl,(INPUT)\nld a,(INPUT+2)\ncp 128\npush hl\npop ix\n\
                  ld b,(ix+1)\nld c,(ix-1)\nld d,(ix+0)\nld e,(ix+2)\nld a,(ix+2)\n\
                  ld (OUTPUT),bc\nld (OUTPUT+2),de\nld (OUTPUT+4),a\nret\n";
    let options = machine::MachineOptions {
        indexed_addressing: true,
        ..Default::default()
    };
    let optimized = finish_fields(source, &options).unwrap();
    assert_eq!(optimized.matches("(hl)").count(), 5, "{optimized}");
    assert!(!optimized.contains("ix"), "{optimized}");
    let (mut old, before, _) = raw(source, &Slots::new());
    let (mut new, after, _) = raw(&optimized, &Slots::new());
    assert_eq!(before - after, 7);
    for cpu in [&mut old, &mut new] {
        cpu.trace(0xfffe, 2);
    }
    for pointer in [0, 0x91ff, 0x9200, 0xffff] {
        for value in 0..=255u8 {
            for cpu in [&mut old, &mut new] {
                raw_init(cpu, pointer, value);
                cpu.memory[0xfffe] = value;
                cpu.memory[0xffff] = !value;
                cpu.call(0x4000).unwrap();
            }
            equal_raw(&old, &new);
            assert_eq!(old.f, new.f);
            assert_eq!(old.cycles - new.cycles, 49);
        }
    }
}

#[test]
fn field_walk_rejects_live_pointers_and_incomplete_dispatches() {
    let prefix = "push hl\npop ix\nld a,(ix+1)\n";
    let mut options = machine::MachineOptions {
        indexed_addressing: true,
        ..Default::default()
    };
    for rest in [
        "ld (OUTPUT),hl\nret\n",
        "jr z,again\nret\nagain:\nld (ix+2),a\nret\n",
        "ld l,(ix+2)\nld h,(ix+3)\nret\n",
        "call unknown\nret\n",
        "ld hl,target\njp (hl)\ntarget:\nret\n",
        "ld hl,target\njp (hl) ; cc8b targets: target,other\ntarget:\nret\nother:\nld b,(ix+2)\nret\n",
    ] {
        let source = format!("{prefix}{rest}");
        assert!(finish_fields(&source, &options).is_none(), "{source}");
    }
    let dispatch = format!("{prefix}ld hl,target\njp (hl) ; cc8b targets: target\ntarget:\nret\n");
    assert!(finish_fields(&dispatch, &options).is_some());
    for reg in ["ix", "hl", "l", "h"] {
        options.return_registers = BTreeSet::from([reg.to_owned()]);
        assert!(finish_fields(&format!("{prefix}ret\n"), &options).is_none());
    }
}

#[test]
fn field_walk_accepts_a_faster_size_tie_but_never_grows_the_code() {
    let options = machine::MachineOptions {
        indexed_addressing: true,
        ..Default::default()
    };
    let tie = "push hl\npop ix\nld a,(ix+5)\nret\n";
    let selected = finish_fields(tie, &options).unwrap();
    assert_eq!(
        machine::encoded_bytes(&selected),
        machine::encoded_bytes(tie)
    );
    assert!(finish_fields(tie, &Default::default()).is_none());
    for fields in ["ld a,(ix+6)", "ld b,(ix-128)\nld c,(ix+127)"] {
        let source = format!("push hl\npop ix\n{fields}\nret\n");
        assert!(finish_fields(&source, &options).is_none());
    }
}

#[test]
fn private_word_used_only_by_ld_ix_is_live_and_ldir_preserves_the_base() {
    let slots = BTreeMap::from([("base".to_owned(), (0x1000, 2))]);
    let source="entry:\nld hl,(INPUT)\nld (base),hl\nld ix,(base)\nld hl,0x9200\nld de,0x9300\nld bc,4\nldir\nld a,(ix+3)\nld (OUTPUT),a\nld h,(ix-1)\nld a,h\nld (OUTPUT+1),a\nret\n";
    let optimized = clean(source, &slots, true);
    let (mut old, _, _) = raw(source, &slots);
    let (mut new, _, path) = raw(&optimized, &slots);
    for pointer in [0x9101u16, 0x9155, 0x9201] {
        for value in 0..=255u8 {
            raw_init(&mut old, pointer, value);
            raw_init(&mut new, pointer, value);
            old.call(0x4000).unwrap();
            new.call(0x4000)
                .unwrap_or_else(|e| panic!("{e}: {}", path.display()));
            equal_raw(&old, &new);
            assert_eq!(new.ix, pointer);
        }
    }
}
#[test]
fn direct_byte_transfers_use_the_old_address_and_preserve_bus_order() {
    let source = "entry:\nld hl,(INPUT)\nld ix,(INPUT)\n\
                  ld a,(hl)\nld h,a\nld a,(ix-1)\nld l,a\n\
                  ld a,h\nld (ix+7),a\nld a,19\nld (ix+8),a\n\
                  ld a,(INPUT+2)\nld (OUTPUT),hl\nld (OUTPUT+2),a\nret\n";
    let slots = Slots::new();
    let selected = clean(source, &slots, true);
    for instruction in ["ld h,(hl)", "ld l,(ix-1)", "ld (ix+7),h", "ld (ix+8),19"] {
        assert!(selected.contains(instruction), "{selected}");
    }
    let (mut old, before, _) = raw(source, &slots);
    let (mut new, after, _) = raw(&selected, &slots);
    assert!(after + 4 <= before);
    for pointer in [0x9100, 0x91ff, 0x9201] {
        for value in 0..=255u8 {
            for cpu in [&mut old, &mut new] {
                raw_init(cpu, pointer, value);
                cpu.call(0x4000).unwrap();
            }
            equal_raw(&old, &new);
        }
    }
}

#[test]
fn byte_transfers_keep_a_for_live_paths_and_accumulator_only_addresses() {
    for source in [
        "ld a,(ix+1)\nld b,a\njr z,save\nld a,0\nsave:\nld (OUTPUT),a\nld a,b\nld (OUTPUT+1),a\nret\n",
        "ld a,(hl)\nld (ix+1),a\nret\n",
        "ld a,(de)\nld h,a\nld (OUTPUT),hl\nret\n",
        "ld a,b\nld (bc),a\nret\n",
    ] {
        let selected = clean(source, &Slots::new(), true);
        assert!(selected.contains(source.lines().next().unwrap()), "{selected}");
    }
}

#[test]
fn ix_accesses_preserve_other_registers_but_respect_frame_aliases() {
    let slots = BTreeMap::from([("tmp".to_owned(), (0x1000, 2))]);
    let source = "entry:\nld ix,(INPUT)\nld hl,(INPUT+2)\nld (tmp),hl\n\
                  ld a,h\nld (ix+3),a\nld a,(tmp)\nld (ix+4),a\n\
                  ld a,(ix+3)\nld (OUTPUT),a\nld a,(ix+3)\nld (OUTPUT+1),a\nret\n";
    for isolated_frame in [false, true] {
        let optimized = machine::clean_with_options(
            source,
            &slots,
            &BTreeSet::new(),
            &machine::MachineOptions {
                cfg_registers: true,
                instruction_combine: true,
                address_retention: true,
                isolated_frame,
                ..Default::default()
            },
        );
        assert_eq!(optimized.contains("(tmp)"), !isolated_frame, "{optimized}");
        let (mut old, _, _) = raw(source, &slots);
        let (mut new, _, _) = raw(&optimized, &slots);
        for pointer in [0x9100u16, 0x0ffd] {
            // At 0x0ffd the first write aliases tmp's low byte. This cannot
            // happen in a function with an isolated frame.
            if isolated_frame && pointer == 0x0ffd {
                continue;
            }
            for value in 0..=255u8 {
                for cpu in [&mut old, &mut new] {
                    raw_init(cpu, pointer, value);
                    cpu.call(0x4000).unwrap();
                }
                equal_raw(&old, &new);
                if !isolated_frame {
                    assert_eq!(old.memory[0x1001], new.memory[0x1001]);
                }
            }
        }
    }
}

#[test]
fn indexed_address_selection_keeps_address_add_carry_when_a_branch_observes_it() {
    let slots = BTreeMap::from([("base".to_owned(), (0x1000, 2))]);
    let source="entry:\nld hl,(INPUT)\nld (base),hl\nld hl,(base)\nld de,5\nadd hl,de\nld a,(hl)\nld (OUTPUT),a\nld hl,(base)\nld de,50\nadd hl,de\nld a,(hl)\nld (OUTPUT+1),a\nld hl,(base)\nld de,97\nadd hl,de\nld a,(hl)\nld (OUTPUT+2),a\nld hl,(base)\nld de,30\nadd hl,de\nld a,(hl)\nld (OUTPUT+3),a\nld hl,(base)\nld de,7\nadd hl,de\nld a,(hl)\nld (OUTPUT+4),a\nld a,0\njr nc,done\ninc a\ndone:\nld (OUTPUT+5),a\nret\n";
    let baseline = clean(source, &slots, false);
    let optimized = clean(source, &slots, true);
    let (mut old, old_size, _) = raw(&baseline, &slots);
    let (mut new, new_size, path) = raw(&optimized, &slots);
    assert!(new_size <= old_size);
    assert!(
        optimized.contains("ld ix,"),
        "{}: {optimized}",
        path.display()
    );
    for pointer in [0x9100u16, 0x91F0, 0xFFFC] {
        for value in 0..=255u8 {
            raw_init(&mut old, pointer, value);
            raw_init(&mut new, pointer, value);
            old.call(0x4000).unwrap();
            new.call(0x4000).unwrap();
            equal_raw(&old, &new);
            assert_eq!(new.memory[0x9405], u8::from(pointer > 65535 - 7));
        }
    }
}
#[test]
fn rewritten_pointer_slots_get_fresh_index_roots_for_numeric_aliases_and_calls() {
    let slots = BTreeMap::from([
        ("base".to_owned(), (0x1000, 2)),
        ("base_alias".to_owned(), (0x1000, 2)),
    ]);
    for mutation in [
        "ld a,64\nld (4096),a\n",
        "ld a,64\nld (4096+0),a\n",
        "ld a,146\nld (4097),a\n",
        "ld hl,0x9240\nld (base_alias),hl\n",
        "call change\n",
    ] {
        let group = |suffix: usize| {
            format!("ld hl,(base)\nld de,50\nadd hl,de\nld a,(hl)\nld (OUTPUT+{suffix}),a\nld hl,(base)\nld de,97\nadd hl,de\nld a,(hl)\nld (OUTPUT+{}),a\n",suffix+1)
        };
        let mut source = String::from("entry:\nld hl,(INPUT)\nld (base),hl\n");
        source.push_str(&group(0));
        source.push_str(mutation);
        source.push_str(&group(2));
        source.push_str("ret\nchange:\nld hl,0x9250\nld (base),hl\nret\n");
        let baseline = clean(&source, &slots, false);
        let optimized = clean(&source, &slots, true);
        let (mut old, _, _) = raw(&baseline, &slots);
        let (mut new, _, path) = raw(&optimized, &slots);
        for value in 0..=255u8 {
            raw_init(&mut old, 0x9100, value);
            raw_init(&mut new, 0x9100, value);
            old.call(0x4000).unwrap();
            new.call(0x4000)
                .unwrap_or_else(|e| panic!("{e}: {}", path.display()));
            equal_raw(&old, &new);
        }
    }
}

#[test]
fn dominant_index_offset_constants_respect_diamonds_calls_loops_and_unreachable_edges() {
    let slots = BTreeMap::from([("base".to_owned(), (0x1000, 2))]);
    let body="ld hl,(base)\nld e,50\nadd hl,de\nld a,(hl)\nld (OUTPUT),a\nld hl,(base)\nld e,97\nadd hl,de\nld a,(hl)\nld (OUTPUT+1),a\nld hl,(base)\nld e,30\nadd hl,de\nld a,(hl)\nld (OUTPUT+2),a\nld hl,(base)\nld e,7\nadd hl,de\nld a,(hl)\nld (OUTPUT+3),a\n";
    // The untaken call needs the old D. On the taken edge it changes, so
    // a fixed IX offset is unsafe even though E is reset before each read.
    let conditional = format!("entry:\nld hl,(INPUT)\nld (base),hl\nld d,0\ncall z,change\n{body}ret\nchange:\nld d,1\nret\n");
    let optimized = clean(&conditional, &slots, true);
    assert!(!optimized.contains("ld ix,"), "{optimized}");
    let cases=[
        ("diamond",format!("ld d,0\nld a,(INPUT+2)\nand 1\njr z,left\nnop\njr join\nleft:\nnop\njoin:\n{body}ret\n"),true),
        ("divergent",format!("ld d,0\nld a,(INPUT+2)\nand 1\njr z,join\nld d,1\njoin:\n{body}ret\n"),false),
        ("unreachable",format!("ld d,0\njp join\ndead:\nld d,1\njp join\njoin:\n{body}ret\n"),true),
        ("call",format!("ld d,0\ncall change\n{body}ret\nchange:\nld d,1\nret\n"),false),
        ("loop",format!("ld d,0\nld b,4\nrepeat:\n{body}dec b\njr nz,repeat\nret\n"),true),
        ("changing_loop",format!("ld d,0\nld b,4\nrepeat:\n{body}inc d\ndec b\njr nz,repeat\nret\n"),false),
    ];
    for (name, tail, should_index) in cases {
        let source = format!("entry:\nld hl,(INPUT)\nld (base),hl\n{tail}");
        let baseline = clean(&source, &slots, false);
        let optimized = clean(&source, &slots, true);
        let (mut old, old_size, _) = raw(&baseline, &slots);
        let (mut new, new_size, path) = raw(&optimized, &slots);
        assert!(new_size <= old_size);
        if should_index {
            assert!(
                optimized.contains("ld ix,"),
                "{name}: {}\n{optimized}",
                path.display()
            );
        }
        for choice in [0u8, 1] {
            for value in 0..=255u8 {
                raw_init(&mut old, 0x9100, value);
                raw_init(&mut new, 0x9100, value);
                old.memory[0x9002] = choice;
                new.memory[0x9002] = choice;
                old.call(0x4000).unwrap();
                new.call(0x4000)
                    .unwrap_or_else(|error| panic!("{name}: {error}: {}", path.display()));
                equal_raw(&old, &new);
            }
        }
    }
}

#[test]
fn record_walks_preserve_every_element_across_early_exits_and_continues() {
    let template = r#"
        #include <stdint.h>
        typedef struct {uint8_t tag, data[ROW_BYTES - 1];} Record;
        Record rows[11];
        static uint8_t scan(uint8_t stop) {
            uint8_t i, total=0u;
            for (i=0u; i<11u; ++i) {
                Record *p = &rows[i];
                if (!p->tag) continue;
                if (p->tag==stop) break;
                p->data[ROW_BYTES - 8] ^= i;
                total += p->data[ROW_BYTES - 8];
            }
            return total;
        }
        uint8_t run(uint8_t stop) {return scan(stop);}
    "#;
    for stride in [23, 16] {
        let source = format!("#define ROW_BYTES {stride}\n{template}");
        let program = c99::compile(&source, &[], &["run".into()], true).unwrap();
        let mut native = Native::program(&program, options(true));
        let mut plain = Native::program(&program, options(false));
        assert!(native.code <= plain.code);
        let asm = fs::read_to_string(native.dir.join("program.asm")).unwrap();
        assert!(asm.contains(&format!("__eb_obj_rows-{stride}")), "{asm}");
        let mut cycles = 0u64;
        for stop in 0..=255u8 {
            let mut expected = vec![0u8; 11 * stride];
            for (i, row) in expected.chunks_exact_mut(stride).enumerate() {
                row[0] = if i % 3 == 1 { 0 } else { i as u8 + 1 };
                row[stride - 7] = stop.wrapping_mul(11).wrapping_add(i as u8);
            }
            for image in [&mut native, &mut plain] {
                image
                    .region("rows", expected.len())
                    .copy_from_slice(&expected);
            }
            let mut total = 0u8;
            for (i, row) in expected.chunks_exact_mut(stride).enumerate() {
                if row[0] == 0 {
                    continue;
                }
                if row[0] == stop {
                    break;
                }
                row[stride - 7] ^= i as u8;
                total = total.wrapping_add(row[stride - 7]);
            }
            for image in [&mut native, &mut plain] {
                assert_eq!(image.call("run", &[stop.into()]), u32::from(total));
                assert_eq!(image.data("rows", expected.len()), expected, "stop {stop}");
            }
            cycles += native.cpu.cycles;
        }
        assert!(native.code <= 59 && cycles < 500_000);
        println!(
            "Z80 record walk, stride {stride}, {} bytes, {cycles} clocks",
            native.code
        );
    }
}

#[path = "support/row_walk.rs"]
mod row_walk;

#[path = "support/quantize.rs"]
mod quantize;

#[test]
fn conditional_destination_retains_bounded_index_across_the_join() {
    let p = c99::compile(quantize::SOURCE, &[], &["quantize".into()], true).unwrap();
    let mut image = Native::program(&p, options(true));
    image.cpu.trace(image.labels["samples"], quantize::SIZE);
    let clocks = quantize::exercise(|pivot, data, accesses, result| {
        check_samples(&mut image, "quantize", pivot, data, accesses, result)
    });
    println!("Z80 quantize, {} bytes, {clocks} clocks", image.code);
    assert!(image.code <= 53 && clocks <= 3_360_000);
}

#[path = "support/rounding.rs"]
mod rounding;

#[test]
fn rounded_shifts_preserve_ninth_bits_signedness_and_volatile_accesses() {
    let p = c99::compile(rounding::SOURCE, &[], &["rounding".into()], true).unwrap();
    let mut image = Native::program(&p, options(true));
    image.cpu.trace(image.labels["samples"], rounding::SIZE);
    let clocks = rounding::exercise(|x, data, accesses, result| {
        check_samples(&mut image, "rounding", x, data, accesses, result)
    });
    println!("Z80 rounding, {} bytes, {clocks} clocks", image.code);
    assert!(image.code <= 220 && clocks <= 235_000);
}

#[path = "support/limits.rs"]
mod limits;

fn check_samples(
    image: &mut Native,
    entry: &str,
    argument: u8,
    data: &[u8],
    accesses: &[(char, u16, u8)],
    expected: u8,
) -> u64 {
    let base = image.labels["samples"];
    image.region("samples", data.len()).copy_from_slice(data);
    assert_eq!(image.call(entry, &[argument.into()]), u32::from(expected));
    let events = accesses.iter().map(|&(kind, offset, value)| {
        let address = base + offset;
        match kind {
            'R' => Access::Read { address, value },
            'W' => Access::Write { address, value },
            _ => unreachable!(),
        }
    });
    assert_eq!(
        image.cpu.accesses,
        events.collect::<Vec<_>>(),
        "{entry}({argument})"
    );
    image.cpu.cycles
}

#[test]
fn selected_limits_keep_private_bounds_and_ordered_writes() {
    let p = c99::compile(limits::SOURCE, &[], &["classify".into()], true).unwrap();
    let mut image = Native::program(&p, options(true));
    image.cpu.trace(image.labels["samples"], 2);
    let clocks = limits::exercise(|key, data, accesses, expected| {
        check_samples(&mut image, "classify", key, data, accesses, expected)
    });
    println!("Z80 limits, {} bytes, {clocks} clocks", image.code);
    assert!(image.code <= 115 && clocks <= 19_100_000);
}

#[test]
fn nested_row_walk_keeps_each_access_and_early_exit_across_pages() {
    let p = c99::compile(row_walk::SOURCE, &[], &["transform".into()], true).unwrap();
    let mut image = Native::program(&p, options(true));
    let base = image.labels["samples"];
    image.cpu.trace(base, 17 * 16);
    let clocks = row_walk::exercise(|stop, data, accesses, expected| {
        check_samples(&mut image, "transform", stop, data, accesses, expected)
    });
    println!("Z80 row walk, {} bytes, {clocks} clocks", image.code);
    assert!(image.code <= 70 && clocks <= 415_000);
}

#[path = "support/field_args.rs"]
mod field_args;

#[path = "support/band_scan.rs"]
mod band_scan;

#[test]
fn guarded_search_and_count_share_a_register_counter() {
    let source = band_scan::SOURCE;
    let p = c99::compile(source, &[], &["find".into(), "count".into()], true).unwrap();
    let mut image = Native::program(
        &p,
        z80::backend::EmitOptions {
            outline: true,
            ..Default::default()
        },
    );
    let base = image.labels["bands"];
    image.cpu.trace(base, 60);
    let cycles = band_scan::exercise(|case| {
        image.region("bands", 60).copy_from_slice(case.bands);
        image.region("level", 1)[0] = case.level;
        image.region("tolerance", 1)[0] = case.tolerance;
        assert_eq!(
            image.call(case.entry, &[case.sample.into()]),
            u32::from(case.result)
        );
        let expected = case.reads.iter().map(|&(kind, offset, value)| {
            assert_eq!(kind, 'R');
            Access::Read {
                address: base + offset,
                value,
            }
        });
        assert_eq!(
            image.cpu.accesses,
            expected.collect::<Vec<_>>(),
            "{}",
            case.entry
        );
        image.cpu.cycles
    });
    println!("band selection {} bytes {cycles:?}", image.code);
    // With the counter in RAM, first-hit and full-list walks took
    // 4,303,746 and 10,341,312 clocks respectively in the same harness.
    assert!(image.code < 123);
    assert!(cycles[0] < 4_303_746 && cycles[1] < 10_341_312);
}

#[test]
fn short_circuit_arguments_read_each_required_field_once() {
    let p = c99::compile(field_args::SOURCE, &[], &["read_packet".into()], true).unwrap();
    let mut image = Native::program(&p, Default::default());
    let base = image.labels["packets"];
    image.cpu.trace(base, 512);
    let clocks = field_args::exercise(|index, data, reads, result| {
        image.region("packets", data.len()).copy_from_slice(data);
        assert_eq!(
            image.call("read_packet", &[index.into()]),
            u32::from(result)
        );
        let expected: Vec<_> = reads
            .iter()
            .map(|&(_, addr, value)| Access::Read {
                address: base + addr,
                value,
            })
            .collect();
        assert_eq!(image.cpu.accesses, expected);
        image.cpu.cycles
    });
    println!("Z80 short circuit {} bytes {clocks:?}", image.code);
    assert!(image.code < 47);
    field_args::check_cost(clocks, [155_652, 116_550, 61_455]);
}
