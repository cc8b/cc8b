//! Small private struct results retain every byte through calls and tail calls.
#[path = "z80_ir_support/mod.rs"]
mod support;
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99, z80};
use std::fmt::Write;
use support::{hosts, Native};

fn source() -> (String, Vec<String>) {
    let mut source = String::from("#include <cc8b.h>\nuint8_t output[64];\n");
    let mut roots = Vec::new();
    for n in 2..=8 {
        writeln!(
            source,
            "typedef struct {{uint8_t v[{n}];}} Packet{n};\nPacket{n} bank{n}[2];"
        )
        .unwrap();
        writeln!(source, "Packet{n} make{n}(uint8_t x) {{ Packet{n} p=bank{n}[0]; p.v[0]=(uint8_t)(p.v[0]+x); p.v[{}]=(uint8_t)(p.v[{}]^x); return p; }}", n-1,n-1).unwrap();
        writeln!(source, "Packet{n} tail{n}(uint8_t x) {{return make{n}(x);}}\nPacket{n} public{n}(uint8_t x) {{return tail{n}(x);}}").unwrap();
        writeln!(source, "void probe{n}(uint8_t x) {{Packet{n} first=tail{n}(x); Packet{n} second=make{n}((uint8_t)(x+1u)); Packet{n} third=public{n}((uint8_t)(x^15u)); bank{n}[1]=second;").unwrap();
        for i in 0..n {
            writeln!(
                source,
                "output[{i}]=first.v[{i}]; output[{}]=third.v[{i}];",
                n + i
            )
            .unwrap();
        }
        source.push_str("}\n");
        roots.extend([format!("probe{n}"), format!("public{n}")]);
    }
    (source, roots)
}

fn options(registers: bool) -> z80::backend::EmitOptions {
    z80::backend::EmitOptions {
        aggregate_returns: registers,
        indexed_addressing: false,
        spill_webs: false,
        ..Default::default()
    }
}

#[test]
fn private_public_and_tail_struct_returns_match_both_host_compilers_at_every_width() {
    let (source, roots) = source();
    let mut expected = Vec::new();
    for frontend in [false, true] {
        let program = c99::compile(&source, &[], &roots, frontend).unwrap();
        let mut control = Native::program(&program, options(false));
        let mut candidate = Native::program(&program, options(true));
        for seed in 0..=255u8 {
            for n in 2..=8usize {
                let name = format!("bank{n}");
                for native in [&mut control, &mut candidate] {
                    for (i, byte) in native.region(&name, n * 2).iter_mut().enumerate() {
                        *byte = seed.wrapping_add((i as u8).wrapping_mul(13));
                    }
                    native.region("output", 64).fill(0);
                    native.call(&format!("probe{n}"), &[u32::from(seed)]);
                }
                let capture = |native: &Native| {
                    let mut bytes = native.data("output", n * 2).to_vec();
                    bytes.extend_from_slice(&native.data(&name, n * 2)[n..]);
                    bytes
                };
                assert_eq!(
                    capture(&control),
                    capture(&candidate),
                    "width{n}, seed{seed}, frontend{frontend}"
                );
                if !frontend {
                    expected.extend(capture(&candidate));
                }
                // Exported aggregate functions still publish a complete
                // memory result, even though their private callees use regs.
                for native in [&mut control, &mut candidate] {
                    let function = format!("public{n}");
                    native.args(&function, &[u32::from(seed)]);
                    native.cpu.call(native.labels[&function]).unwrap();
                }
                assert_eq!(
                    control.data(&format!("public{n}__result"), n),
                    candidate.data(&format!("public{n}__result"), n)
                );
            }
        }
        eprintln!(
            "Small aggregate results frontend{frontend}: CODE{}->{}, BSS{}->{}",
            control.code, candidate.code, control.bss, candidate.bss
        );
    }
    let mut host = format!("{source}\n#include <stdio.h>\nint main(void) {{uint16_t seed; for(seed=0;seed<256u;++seed) {{\n");
    for n in 2..=8 {
        writeln!(host, "{{uint8_t i; for(i=0;i<{}u;++i) ((uint8_t *)bank{n})[i]=(uint8_t)(seed+i*13u); for(i=0;i<64u;++i)output[i]=0u; probe{n}((uint8_t)seed); fwrite(output,1,{},stdout); fwrite(&bank{n}[1],1,{n},stdout);}}", n*2,n*2).unwrap();
    }
    host.push_str("}return 0;}\n");
    hosts(&host, &expected);
}

#[test]
fn volatile_small_aggregate_reads_and_writes_keep_exact_byte_order() {
    let source = "#include <cc8b.h>\ntypedef struct {uint8_t v[7];} Packet;\nvolatile Packet input; volatile Packet output; Packet capture(void) {return input;} void probe(void) {output=capture();}";
    let program = c99::compile(source, &[], &["probe".into()], false).unwrap();
    let mut control = Native::program(&program, options(false));
    let mut candidate = Native::program(&program, options(true));
    for seed in 0..=255u8 {
        for native in [&mut control, &mut candidate] {
            for (i, byte) in native.region("input", 7).iter_mut().enumerate() {
                *byte = seed.wrapping_add(i as u8);
            }
            native.cpu.clear_trace();
            native.cpu.trace(native.labels["input"], 7);
            native.cpu.trace(native.labels["output"], 7);
            native.call("probe", &[]);
        }
        assert_eq!(control.cpu.accesses, candidate.cpu.accesses);
        assert_eq!(control.data("output", 7), candidate.data("output", 7));
    }
}

#[test]
fn overlapping_volatile_structs_capture_all_bytes_before_publication_or_later_calls() {
    // Explicit IR byte views avoid depending on host C union/type-punning
    // rules. The public volatile trace is the oracle for overlapping storage.
    use c99::ir::*;
    use support::IrBuilder;
    let packet = ValueType {
        size: 7,
        signed: false,
    };
    let finish = |name: &str, b: IrBuilder, return_type| Function {
        name: name.into(),
        params: vec![],
        return_type,
        locals: b.parameters,
        values: b.values,
        instructions: b.instructions,
    };
    let mut b = IrBuilder::new(&[]);
    let address = b.global("backing");
    let value = b.value(packet, |dst| Inst::Load {
        dst,
        address,
        volatile: true,
    });
    b.instructions.push(Inst::Return(Some(value)));
    let capture = finish("capture", b, Some(packet));
    let mut b = IrBuilder::new(&[]);
    let address = b.global("backing");
    let value = b.value(ValueType::BYTE, |dst| Inst::Load {
        dst,
        address,
        volatile: true,
    });
    let mask = b.constant(ValueType::BYTE, 255);
    let value = b.binary(ValueType::BYTE, Binary::Xor, value, mask);
    b.instructions.push(Inst::Store {
        address,
        src: value,
        volatile: true,
    });
    let address = b.global("marker");
    let one = b.constant(ValueType::BYTE, 1);
    b.instructions.push(Inst::Store {
        address,
        src: one,
        volatile: true,
    });
    b.instructions.push(Inst::Return(None));
    let mutate = finish("mutate", b, None);
    let mut functions = vec![capture, mutate];
    for name in ["direct", "boundary"] {
        let mut b = IrBuilder::new(&[]);
        let base = b.global("backing");
        let one = b.constant(ValueType::WORD, 1);
        let address = b.binary(ValueType::WORD, Binary::Add, base, one);
        let value = b.value(packet, |dst| Inst::Call {
            dst: Some(dst),
            function: "capture".into(),
            args: vec![],
        });
        if name == "boundary" {
            b.instructions.push(Inst::Call {
                dst: None,
                function: "mutate".into(),
                args: vec![],
            });
        }
        b.instructions.push(Inst::Store {
            address,
            src: value,
            volatile: true,
        });
        b.instructions.push(Inst::Return(None));
        functions.push(finish(name, b, None));
    }
    let program = Program {
        roots: vec!["direct".into(), "boundary".into()],
        functions,
        objects: [("backing", 8), ("marker", 1)]
            .into_iter()
            .map(|(name, size)| Object {
                placement: Default::default(),
                name: name.into(),
                data: vec![0; size],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            })
            .collect(),
    };
    let mut control = Native::program(&program, options(false));
    let mut candidate = Native::program(&program, options(true));
    for seed in 0..=255u8 {
        for function in ["direct", "boundary"] {
            let initial: Vec<_> = (0..8u8)
                .map(|i| seed.wrapping_add(i.wrapping_mul(13)))
                .collect();
            for native in [&mut control, &mut candidate] {
                native.region("backing", 8).copy_from_slice(&initial);
                native.region("marker", 1)[0] = 0;
                native.cpu.clear_trace();
                native.cpu.trace(native.labels["backing"], 8);
                native.cpu.trace(native.labels["marker"], 1);
                native.call(function, &[]);
                assert_eq!(
                    &native.data("backing", 8)[1..],
                    &initial[..7],
                    "{function}, seed{seed}"
                );
            }
            assert_eq!(control.cpu.accesses, candidate.cpu.accesses);
            assert_eq!(control.data("backing", 8), candidate.data("backing", 8));
            assert_eq!(control.data("marker", 1), candidate.data("marker", 1));
        }
    }
}
