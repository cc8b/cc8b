//! Multiplication facts must unlock the same bounded private storage proof as
//! an equivalent shift, without restricting the complete byte-index domain.
#[path = "z80_ir_support/mod.rs"]
mod support;
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99::ir::*, z80};
use support::{hosts, IrBuilder, Native};
use z80_support::{Access, Cpu};

fn program(shift: bool) -> Program {
    let mut b = IrBuilder::new(&[1, 1]);
    let base = b.global("state");
    let index_offset = b.constant(ValueType::WORD, 88);
    let index_address = b.binary(ValueType::WORD, Binary::Add, base, index_offset);
    let index = b.load(ValueType::BYTE, index_address);
    let wide = b.value(ValueType::WORD, |dst| Inst::Cast {
        dst,
        src: index,
        boolean: false,
    });
    let scale = b.constant(ValueType::WORD, if shift { 1 } else { 2 });
    let scaled = b.binary(
        ValueType::WORD,
        if shift { Binary::Shl } else { Binary::Mul },
        wide,
        scale,
    );
    let offset = b.constant(ValueType::WORD, 24);
    let start = b.binary(ValueType::WORD, Binary::Add, base, offset);
    let destination = b.binary(ValueType::WORD, Binary::Add, start, scaled);
    let command_address = b.address(Address::Local(0));
    let command = b.load(ValueType::BYTE, command_address);
    b.store(destination, command);
    let one = b.constant(ValueType::WORD, 1);
    let destination2 = b.binary(ValueType::WORD, Binary::Add, destination, one);
    let parameter_address = b.address(Address::Local(1));
    let parameter = b.load(ValueType::BYTE, parameter_address);
    b.store(destination2, parameter);
    let byte_one = b.constant(ValueType::BYTE, 1);
    let advanced = b.binary(ValueType::BYTE, Binary::Add, index, byte_one);
    let mask = b.constant(ValueType::BYTE, 31);
    let next = b.binary(ValueType::BYTE, Binary::And, advanced, mask);
    b.store(index_address, next);
    let mut p = b.program(next);
    p.functions[0].name = "queue".into();
    p.functions[0].return_type = None;
    *p.functions[0].instructions.last_mut().unwrap() = Inst::Return(None);
    p.objects = vec![Object {
        placement: Default::default(),
        name: "state".into(),
        data: vec![0; 611],
        relocations: vec![],
        read_only: false,
        alignment: 1,
    }];
    let mut e = IrBuilder::new(&[1, 1]);
    let a = e.address(Address::Local(0));
    let x = e.load(ValueType::BYTE, a);
    let a = e.address(Address::Local(1));
    let y = e.load(ValueType::BYTE, a);
    e.instructions.push(Inst::Call {
        dst: None,
        function: "queue".into(),
        args: vec![x, y],
    });
    // Two static calls select the packed L/H parameter convention. The test
    // enters the queue directly to exercise this calling convention.
    e.instructions.push(Inst::Call {
        dst: None,
        function: "queue".into(),
        args: vec![x, y],
    });
    let mut entry = e.program(x).functions.remove(0);
    entry.name = "entry".into();
    entry.return_type = None;
    *entry.instructions.last_mut().unwrap() = Inst::Return(None);
    p.functions.push(entry);
    p.roots = vec!["entry".into()];
    p
}
fn run(cpu: &mut Cpu, entry: u16, command: u8, parameter: u8) {
    cpu.a = 0xa5;
    cpu.f = 0xff;
    cpu.set_bc(0x5aa5);
    cpu.set_de(0xaa55);
    cpu.set_hl(u16::from_le_bytes([command, parameter]));
    cpu.ix = 0x3cc3;
    cpu.iy = 0xc33c;
    cpu.sp = 0xfffc;
    cpu.memory[0xfffc] = 255;
    cpu.memory[0xfffd] = 255;
    cpu.pc = entry;
    cpu.cycles = 0;
    cpu.steps = 0;
    cpu.accesses.clear();
    while cpu.pc != 0xffff {
        assert!(cpu.steps < 100);
        cpu.step().unwrap();
    }
    assert_eq!(cpu.sp, 0xfffe);
}
#[test]
fn product_and_shift_proofs_keep_the_full_index_domain_and_exact_state_write_order() {
    let mut multiply = Native::program(&program(false), z80::backend::EmitOptions::default());
    let mut shift = Native::program(&program(true), z80::backend::EmitOptions::default());
    let size = |n: &Native| n.labels["__eb_fn_entry"] - n.labels["__eb_fn_queue"];
    assert_eq!(
        size(&multiply),
        size(&shift),
        "multiply must unlock the existing shift proof"
    );
    // The current emitter reserves shared math scratch when Mul appears,
    // even when its native lowering is only ADD HL,HL. Compare the routine
    // itself: that separate reservation is not part of this range proof.
    let base = multiply.labels["state"];
    let index_address = base + 88;
    let queue_address = base + 24;
    let hand=format!("org 32768\nex de,hl\nld a,({index_address})\nld l,a\nld h,0\nadd hl,hl\nld bc,{queue_address}\nadd hl,bc\nld (hl),e\ninc hl\nld (hl),d\ninc a\nand 31\nld ({index_address}),a\nret\n");
    assert_eq!(multiply.hand(&hand, 32768), 22);
    for n in [&mut multiply, &mut shift] {
        n.cpu.trace(n.labels["state"], 611);
    }
    let mut wanted = Vec::new();
    for index in 0..=255u16 {
        let mut initial = [0u8; 611];
        for (i, b) in initial.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(17) ^ (index as u8);
        }
        initial[88] = index as u8;
        for command in 0..=255u8 {
            for parameter in [0, 1, 127, 128, 255, command, command ^ (index as u8)] {
                let offset = 24 + usize::from(index) * 2;
                let mut expected = initial;
                expected[offset] = command;
                expected[offset + 1] = parameter;
                expected[88] = ((index + 1) & 31) as u8;
                wanted.extend([expected[offset], expected[offset + 1], expected[88]]);
                let writes = [
                    Access::Write {
                        address: base + offset as u16,
                        value: command,
                    },
                    Access::Write {
                        address: base + offset as u16 + 1,
                        value: parameter,
                    },
                    Access::Write {
                        address: index_address,
                        value: expected[88],
                    },
                ];
                for n in [&mut multiply, &mut shift] {
                    assert_eq!(n.labels["state"], base);
                    n.region("state", 611).copy_from_slice(&initial);
                    run(&mut n.cpu, n.labels["__eb_fn_queue"], command, parameter);
                    assert_eq!(
                        n.data("state", 611),
                        expected,
                        "index{index} command{command} parameter{parameter}"
                    );
                    assert!(n
                        .cpu
                        .accesses
                        .iter()
                        .filter(|x| matches!(x, Access::Write { .. }))
                        .eq(writes.iter()));
                }
                multiply.region("state", 611).copy_from_slice(&initial);
                run(&mut multiply.cpu, 32768, command, parameter);
                assert_eq!(multiply.data("state", 611), expected);
                assert!(multiply
                    .cpu
                    .accesses
                    .iter()
                    .filter(|x| matches!(x, Access::Write { .. }))
                    .eq(writes.iter()));
            }
        }
    }
    println!("bounded product queue {}B; equivalent shift {}B; same-ABI hand22B/114T;458752cases perkernel",size(&multiply),size(&shift));
    hosts(
        r#"
#include <cc8b.h>
#include <stdio.h>
uint8_t state[611];
static void queue(uint8_t command,uint8_t parameter){
 uint8_t index=state[88];uint16_t at=(uint16_t)(24u+(uint16_t)index*2u);
 state[at]=command;state[(uint16_t)(at+1u)]=parameter;
 state[88]=(uint8_t)((index+1u)&31u);
}
int main(void){uint16_t index,command,i;uint8_t p;
 for(index=0u;index<256u;++index){for(command=0u;command<256u;++command){
  uint8_t parameters[7]={0u,1u,127u,128u,255u,(uint8_t)command,(uint8_t)(command^index)};
  for(p=0u;p<7u;++p){for(i=0u;i<611u;++i)state[i]=(uint8_t)((uint8_t)(i*17u)^(uint8_t)index);
   state[88]=(uint8_t)index;queue((uint8_t)command,parameters[p]);
   putchar(state[24u+index*2u]);putchar(state[25u+index*2u]);putchar(state[88]);
  }
 }}return ferror(stdout)!=0;}
"#,
        &wanted,
    );
}

#[path = "support/packed_fields.rs"]
mod packed_fields;

#[test]
fn packed_fields_keep_the_carry_on_overlapping_paths() {
    let roots = packed_fields::NAMES.map(str::to_owned);
    let program = eightbit_c::c99::compile(packed_fields::SOURCE, &[], &roots, true).unwrap();
    let mut native = Native::program(&program, Default::default());
    for name in packed_fields::NAMES {
        packed_fields::exercise(name, |a, b| native.call(name, &[a, b]));
    }
}
