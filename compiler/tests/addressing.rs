//! Bounded fixed-base indexing: host/native snapshots, ordered volatile accesses,
//! full target-width arithmetic and independent same-ABI assembly kernels.
mod support;
use eightbit_c::c99::{self, ir::*};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const SOURCE: &str = r#"
#include <stdint.h>
uint8_t data[512];
volatile uint8_t device[256];
static const uint8_t small[4]={3,5,7,11};
static void mutate(uint8_t i,uint8_t v){data[i]^=v;}
uint16_t probe(uint8_t op,uint8_t index,uint8_t value){
    uint8_t a,b,j,*p;
    uint8_t local[4];
    switch(op){
    case 0:return data[index];
    case 1:data[index]=value;return value;
    case 2:a=data[index];data[index]=value;return (uint16_t)((uint16_t)a+data[index]);
    case 3:p=&data[index];mutate(index,value);return *p;
    case 4:p=&data[index];++index;return (uint16_t)((uint16_t)*p+index);
    case 5:a=device[index];device[index]=value;b=device[index];return (uint16_t)((uint16_t)a+b);
    case 6:for(j=0u;j<8u;++j)data[(uint8_t)(index+j)]^=value;return data[index];
    case 7:a=data[index];data[0]=(uint8_t)(data[0]+3u);return (uint16_t)((uint16_t)a+data[index]);
    case 8:return data[(int16_t)(int8_t)index+128];
    case 9:return small[index&3u];
    case 10:p=&data[data[0]];data[0]=value;return *p;
    case 11:if((value&1u)!=0u)++index;return data[index];
    case 12:local[0]=value;local[1]=index;local[2]=(uint8_t)(value^index);local[3]=(uint8_t)(value+index);return local[index&3u];
    }
    return 0u;
}
"#;
fn directory(tag: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "target/addressing-{}-{}-{tag}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&directory).unwrap();
    directory
}
fn execute(command: &mut Command) -> Vec<u8> {
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{command:?}: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}
fn field(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|v| v.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    program: Program,
    code: usize,
    assembly: String,
    directory: PathBuf,
}
impl Native {
    fn source(source: &str, optimized: bool, hand: &str) -> Self {
        let program = c99::compile(source, &[], &[], optimized).unwrap();
        Self::program(program, hand)
    }
    fn program(program: Program, hand: &str) -> Self {
        let directory = directory("native");
        let mut assembly = c99::backend::emit(&program).unwrap();
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(hand);
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let symbols: HashMap<_, _> = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let p: Vec<_> = line.split_whitespace().collect();
                (p.len() == 3 && p[0] == "al").then(|| {
                    (
                        p[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(p[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let mut cpu = Cpu::new(&fs::read(&binary).unwrap(), origin as u16);
        cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        cpu.memory[0x200..origin].fill(0);
        let initial = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + initial.len()].copy_from_slice(&initial);
        let code = usize::from(symbols["generated_end"]) - origin;
        Self {
            cpu,
            symbols,
            program,
            code,
            assembly,
            directory,
        }
    }
    fn call(&mut self, entry: &str, function: &str, args: &[u32]) -> u32 {
        let function_ir = self
            .program
            .functions
            .iter()
            .find(|f| f.name == function)
            .unwrap();
        assert_eq!(function_ir.params.len(), args.len());
        for (i, (&local, &value)) in function_ir.params.iter().zip(args).enumerate() {
            let address = usize::from(self.symbols[&format!("{function}__arg{i}")]);
            let size = usize::from(function_ir.locals[local].size);
            self.cpu.memory[address..address + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.symbols[entry], &[])
            .unwrap_or_else(|e| panic!("{entry}: {e}; {}", self.directory.display()));
        let size = function_ir.return_type.map_or(0, |t| usize::from(t.size));
        let address = usize::from(self.symbols[&format!("{function}__result")]);
        let mut result = [0u8; 4];
        result[..size].copy_from_slice(&self.cpu.memory[address..address + size]);
        u32::from_le_bytes(result)
    }
}
fn initialize(seed: u8) -> (Vec<u8>, Vec<u8>) {
    (
        (0..512)
            .map(|i| (i as u8).wrapping_mul(37).wrapping_add(seed))
            .collect(),
        (0..256)
            .map(|i| (i as u8).wrapping_mul(13).wrapping_add(seed))
            .collect(),
    )
}
fn expected(op: u8, index: u8, value: u8, seed: u8) -> (Vec<u8>, Vec<u8>, u16) {
    let (mut data, mut device) = initialize(seed);
    let i = usize::from(index);
    let result = match op {
        0 => u16::from(data[i]),
        1 => {
            data[i] = value;
            u16::from(value)
        }
        2 => {
            let a = data[i];
            data[i] = value;
            u16::from(a) + u16::from(value)
        }
        3 => {
            data[i] ^= value;
            u16::from(data[i])
        }
        4 => u16::from(data[i]) + u16::from(index.wrapping_add(1)),
        5 => {
            let a = device[i];
            device[i] = value;
            u16::from(a) + u16::from(value)
        }
        6 => {
            for j in 0..8u8 {
                data[usize::from(index.wrapping_add(j))] ^= value;
            }
            u16::from(data[i])
        }
        7 => {
            let a = data[i];
            data[0] = data[0].wrapping_add(3);
            u16::from(a) + u16::from(data[i])
        }
        8 => u16::from(data[(i16::from(index as i8) + 128) as usize]),
        9 => [3, 5, 7, 11][i & 3],
        10 => {
            let p = usize::from(data[0]);
            data[0] = value;
            u16::from(data[p])
        }
        11 => u16::from(data[usize::from(index.wrapping_add(value & 1))]),
        12 => u16::from([value, index, value ^ index, value.wrapping_add(index)][i & 3]),
        _ => unreachable!(),
    };
    (data, device, result)
}
fn cases() -> Vec<(u8, u8, u8, u8)> {
    let mut cases = vec![];
    for op in 0..13 {
        for index in 0..=255u8 {
            for seed in [0, 1, 128, 255] {
                cases.push((op, index, seed ^ index, seed));
            }
        }
    }
    cases
}
#[test]
fn indexed_c_preserves_snapshots_joins_loops_calls_aliases_and_volatile_order() {
    for optimized in [false, true] {
        let mut native = Native::source(SOURCE, optimized, "");
        let data = usize::from(native.symbols["data"]);
        let device = usize::from(native.symbols["device"]);
        for (op, index, value, seed) in cases() {
            let (a, b) = initialize(seed);
            native.cpu.memory[data..data + 512].copy_from_slice(&a);
            native.cpu.memory[device..device + 256].copy_from_slice(&b);
            native.cpu.trace_user_memory(op == 5);
            let result = native.call("probe", "probe", &[op.into(), index.into(), value.into()]);
            let (want_data, want_device, want_result) = expected(op, index, value, seed);
            assert_eq!(
                result,
                u32::from(want_result),
                "op{op} index{index} seed{seed} optimized{optimized}"
            );
            assert_eq!(&native.cpu.memory[data..data + 512], want_data);
            assert_eq!(&native.cpu.memory[device..device + 256], want_device);
            if op == 5 {
                let address = (device + usize::from(index)) as u16;
                let trace: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|access| match access {
                        MemoryAccess::Read { address: a, .. }
                        | MemoryAccess::Write { address: a, .. } => *a == address,
                    })
                    .collect();
                assert_eq!(
                    trace,
                    vec![
                        MemoryAccess::Read {
                            address,
                            value: b[usize::from(index)]
                        },
                        MemoryAccess::Write { address, value },
                        MemoryAccess::Read { address, value }
                    ]
                );
            }
        }
    }
}
#[test]
fn clang_and_gcc_match_independent_indexed_memory_expectations() {
    let directory = directory("host");
    let source = format!(
        r#"{SOURCE}
#include <stdio.h>
int main(void){{unsigned op,index,s,i;const uint8_t seeds[4]={{0,1,128,255}};
for(op=0;op<13u;++op){{
for(index=0;index<256u;++index){{
for(s=0;s<4u;++s){{uint16_t result;
for(i=0;i<512u;++i){{data[i]=(uint8_t)(i*37u+seeds[s]);}}
for(i=0;i<256u;++i){{device[i]=(uint8_t)(i*13u+seeds[s]);}}
result=probe((uint8_t)op,(uint8_t)index,(uint8_t)(seeds[s]^index));putchar(result&255u);putchar(result>>8);
for(i=0;i<512u;++i)putchar(data[i]);
for(i=0;i<256u;++i)putchar(device[i]);
}}
}}
}}
return ferror(stdout)!=0;}}
"#
    );
    let file = directory.join("source.c");
    fs::write(&file, source).unwrap();
    let mut wanted = vec![];
    for (op, index, value, seed) in cases() {
        let (a, b, r) = expected(op, index, value, seed);
        wanted.extend(r.to_le_bytes());
        wanted.extend(a);
        wanted.extend(b);
    }
    let gcc = ["gcc-16", "gcc-15", "gcc-14", "gcc"]
        .into_iter()
        .find(|cc| {
            Command::new(cc).arg("--version").output().is_ok_and(|r| {
                r.status.success() && !String::from_utf8_lossy(&r.stdout).contains("clang")
            })
        })
        .expect("GNU GCC required");
    for cc in ["clang", gcc] {
        for opt in ["-O0", "-O2"] {
            let executable = directory.join(format!("{cc}{opt}"));
            execute(
                Command::new(cc)
                    .args(["-std=c99", opt, "-Wall", "-Wextra", "-Werror"])
                    .arg(&file)
                    .arg("-o")
                    .arg(&executable),
            );
            assert_eq!(execute(&mut Command::new(executable)), wanted, "{cc} {opt}");
        }
    }
}
#[test]
fn byte_index_load_is_compared_with_handwritten_absolute_indexed_abi() {
    let source="#include <stdint.h>\nuint8_t data[256];\nuint8_t read_index(uint8_t index){return data[index];}\n";
    let hand="\n.export hand,hand_end\nhand:\n ldy read_index__arg0\n lda data,y\n sta read_index__result\n rts\nhand_end:\n";
    let mut program = c99::compile(source, &[], &[], true).unwrap();
    program.objects.insert(
        0,
        Object {
            placement: Default::default(),
            name: "padding".into(),
            data: vec![0; 7],
            relocations: vec![],
            read_only: false,
            alignment: 1,
        },
    );
    let mut native = Native::program(program, hand);
    let base = usize::from(native.symbols["data"]);
    assert!(native.assembly.contains("lda __eb_obj_data+0+0,y"));
    // The register pass can now feed Y directly from the argument slot.
    // Compare the actual encodings, including the resolved alias addresses.
    let hand_size = usize::from(native.symbols["hand_end"] - native.symbols["hand"]);
    assert_eq!(hand_size, 10);
    assert_eq!(native.code, hand_size);
    let generated_start = usize::from(native.symbols["read_index"]);
    let hand_start = usize::from(native.symbols["hand"]);
    assert_eq!(
        &native.cpu.memory[generated_start..generated_start + native.code],
        &native.cpu.memory[hand_start..hand_start + hand_size]
    );
    for index in 0..=255u32 {
        native.cpu.memory[base + index as usize] = (index as u8).wrapping_mul(37);
        let wanted = u32::from(native.cpu.memory[base + index as usize]);
        assert_eq!(native.call("read_index", "read_index", &[index]), wanted);
        let generated = native.cpu.last_cycles();
        assert_eq!(native.call("hand", "read_index", &[index]), wanted);
        assert_eq!(
            native.cpu.last_cycles(),
            18 + u64::from((base & 255) + index as usize > 255)
        );
        assert_eq!(generated, native.cpu.last_cycles());
    }
    println!(
        "indexed byte read: generated{}B, handwritten{}B; {}",
        native.code,
        hand_size,
        native.directory.display()
    );
}

fn indexed_ir(width: u16, store: bool, mutation: u8, numeric: bool) -> Program {
    let word = ValueType::WORD;
    let byte = ValueType::BYTE;
    let data_type = ValueType {
        size: width,
        signed: false,
    };
    let mut instructions = vec![
        Inst::Address {
            dst: 0,
            address: Address::Local(0),
        },
        Inst::Load {
            dst: 1,
            address: 0,
            volatile: false,
        },
        Inst::Cast {
            dst: 2,
            src: 1,
            boolean: false,
        },
        if numeric {
            Inst::Const {
                dst: 3,
                value: 0xff00,
            }
        } else {
            Inst::Address {
                dst: 3,
                address: Address::Global("window".into()),
            }
        },
        Inst::Binary {
            dst: 4,
            op: Binary::Add,
            lhs: 3,
            rhs: 2,
        },
    ];
    match mutation {
        1 => instructions.push(Inst::Const { dst: 2, value: 511 }),
        2 => instructions.push(Inst::Label(9)),
        3 => instructions.extend([
            Inst::Address {
                dst: 8,
                address: Address::Value(2),
            },
            Inst::Const { dst: 9, value: 511 },
            Inst::Store {
                address: 8,
                src: 9,
                volatile: false,
            },
        ]),
        4 => instructions.push(Inst::Const { dst: 1, value: 17 }),
        _ => {}
    }
    if store {
        instructions.extend([
            Inst::Address {
                dst: 5,
                address: Address::Local(1),
            },
            Inst::Load {
                dst: 6,
                address: 5,
                volatile: false,
            },
            Inst::Store {
                address: 4,
                src: 6,
                volatile: false,
            },
            Inst::Return(None),
        ]);
    } else {
        instructions.extend([
            Inst::Load {
                dst: 6,
                address: 4,
                volatile: false,
            },
            Inst::Return(Some(6)),
        ]);
    }
    let function = Function {
        name: "indexed".into(),
        params: if store { vec![0, 1] } else { vec![0] },
        return_type: if store { None } else { Some(data_type) },
        locals: vec![
            Local {
                name: "index".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            },
            Local {
                name: "value".into(),
                size: width,
                alignment: 1,
                volatile: false,
            },
        ],
        values: vec![
            word, byte, word, word, word, word, data_type, word, word, word,
        ],
        instructions,
    };
    Program {
        objects: vec![Object {
            placement: Default::default(),
            name: "window".into(),
            data: vec![0; 512],
            relocations: vec![],
            read_only: false,
            alignment: 1,
        }],
        functions: vec![function],
        roots: vec!["indexed".into()],
    }
}
#[test]
fn indexed_word_and_long_accesses_keep_full_carry_and_mutable_snapshot_semantics() {
    for optimized in [false, true] {
        for width in [1, 2, 4u16] {
            for store in [false, true] {
                for mutation in 0..5 {
                    let mut program = indexed_ir(width, store, mutation, false);
                    c99::verify::verify(&program).unwrap();
                    if optimized {
                        c99::opt::optimize(&mut program).unwrap();
                    }
                    let mut native = Native::program(program, "");
                    let base = usize::from(native.symbols["window"]);
                    // Case 2 inserts only a fallthrough label. It has no
                    // other predecessor and cannot change the saved index.
                    if matches!(mutation, 0 | 2) {
                        assert!(native.assembly.contains("__eb_obj_window+0+0,y"));
                    }
                    if !optimized && matches!(mutation, 1 | 3) {
                        assert!(!native.assembly.contains("__eb_obj_window+0+0,y"));
                    }
                    for index in 0..=255u32 {
                        for value in [0u32, 1, 0x80fffe7f, u32::MAX] {
                            let (initial, _) = initialize(value as u8);
                            native.cpu.memory[base..base + 512].copy_from_slice(&initial);
                            native.cpu.trace_user_memory(true);
                            let args = [index, value];
                            let result = native.call(
                                "indexed",
                                "indexed",
                                &args[..if store { 2 } else { 1 }],
                            );
                            let start = base + index as usize;
                            let size = usize::from(width);
                            let mut expected = initial.clone();
                            let mut trace = vec![];
                            if store {
                                expected[index as usize..index as usize + size]
                                    .copy_from_slice(&value.to_le_bytes()[..size]);
                                for (byte, &value) in value.to_le_bytes()[..size].iter().enumerate()
                                {
                                    trace.push(MemoryAccess::Write {
                                        address: (start + byte) as u16,
                                        value,
                                    });
                                }
                            } else {
                                let mut bytes = [0; 4];
                                bytes[..size].copy_from_slice(
                                    &initial[index as usize..index as usize + size],
                                );
                                assert_eq!(result, u32::from_le_bytes(bytes));
                                for (byte, &value) in bytes[..size].iter().enumerate() {
                                    trace.push(MemoryAccess::Read {
                                        address: (start + byte) as u16,
                                        value,
                                    });
                                }
                            }
                            assert_eq!(&native.cpu.memory[base..base + 512], expected);
                            let actual: Vec<_> = native
                                .cpu
                                .memory_accesses()
                                .iter()
                                .copied()
                                .filter(|access| {
                                    let address = match access {
                                        MemoryAccess::Read { address, .. }
                                        | MemoryAccess::Write { address, .. } => {
                                            usize::from(*address)
                                        }
                                    };
                                    (base..base + 512).contains(&address)
                                })
                                .collect();
                            assert_eq!(actual,trace,"width{width} mutation{mutation} index{index} store{store} optimized{optimized}");
                        }
                    }
                }
            }
        }
    }
}
#[test]
fn arbitrary_numeric_addresses_keep_wrapping_indirect_fallback() {
    for optimized in [false, true] {
        for width in [2, 4u16] {
            for store in [false, true] {
                let mut program = indexed_ir(width, store, 0, true);
                if optimized {
                    c99::opt::optimize(&mut program).unwrap();
                }
                let mut native = Native::program(program, "");
                assert!(!native.assembly.contains("$ff00,y"));
                native.cpu.allow_user_memory(0xff00, 256).unwrap();
                native.cpu.allow_user_memory(0, 4).unwrap();
                for index in [0u32, 1, 127, 254, 255] {
                    for value in [0u32, 0x89abcdef, u32::MAX] {
                        let start = 0xff00u16.wrapping_add(index as u16);
                        for byte in 0..width {
                            native.cpu.memory[usize::from(start.wrapping_add(byte))] =
                                value.to_le_bytes()[usize::from(byte)];
                        }
                        let args = [index, !value];
                        let result =
                            native.call("indexed", "indexed", &args[..if store { 2 } else { 1 }]);
                        if store {
                            for byte in 0..width {
                                assert_eq!(
                                    native.cpu.memory[usize::from(start.wrapping_add(byte))],
                                    (!value).to_le_bytes()[usize::from(byte)]
                                );
                            }
                        } else {
                            assert_eq!(result, value & if width == 2 { 0xffff } else { u32::MAX });
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn indexed_store_preserves_overlapping_source_object_and_rejects_readonly_writes() {
    for optimized in [false, true] {
        for width in [2u16, 4] {
            let mut program = indexed_ir(width, true, 0, false);
            program.functions[0].params = vec![0];
            let instruction = &mut program.functions[0].instructions;
            let position = instruction
                .iter()
                .position(|i| matches!(i, Inst::Address { dst: 5, .. }))
                .unwrap();
            instruction[position] = Inst::Address {
                dst: 5,
                address: Address::Global("window".into()),
            };
            if optimized {
                c99::opt::optimize(&mut program).unwrap();
            }
            let mut native = Native::program(program.clone(), "");
            let base = usize::from(native.symbols["window"]);
            for index in 0..=255u32 {
                let (mut wanted, _) = initialize(index as u8);
                native.cpu.memory[base..base + 512].copy_from_slice(&wanted);
                let saved = wanted[..usize::from(width)].to_vec();
                wanted[index as usize..index as usize + usize::from(width)].copy_from_slice(&saved);
                native.call("indexed", "indexed", &[index]);
                assert_eq!(&native.cpu.memory[base..base + 512], wanted);
            }
            program.objects[0].read_only = true;
            let assembly = c99::backend::emit(&program).unwrap();
            assert!(!assembly.contains("sta __eb_obj_window+0+0,y"));
        }
    }
}

#[test]
fn one_deferred_address_keeps_index_live_through_two_loads_and_its_final_store() {
    for optimized in [false, true] {
        let mut program = indexed_ir(1, false, 0, false);
        let f = &mut program.functions[0];
        f.values[7] = ValueType::BYTE;
        f.values.push(ValueType::BYTE);
        f.instructions.pop();
        f.instructions.extend([
            Inst::Load {
                dst: 7,
                address: 4,
                volatile: false,
            },
            Inst::Binary {
                dst: 10,
                op: Binary::Add,
                lhs: 6,
                rhs: 7,
            },
            Inst::Store {
                address: 4,
                src: 10,
                volatile: false,
            },
            Inst::Return(Some(10)),
        ]);
        c99::verify::verify(&program).unwrap();
        if optimized {
            c99::opt::optimize(&mut program).unwrap();
        }
        let mut native = Native::program(program, "");
        let base = usize::from(native.symbols["window"]);
        assert!(native.assembly.contains("__eb_obj_window+0+0,y"));
        for index in 0..=255u32 {
            let (mut wanted, _) = initialize(index as u8);
            native.cpu.memory[base..base + 512].copy_from_slice(&wanted);
            let value = wanted[index as usize].wrapping_mul(2);
            wanted[index as usize] = value;
            assert_eq!(
                native.call("indexed", "indexed", &[index]),
                u32::from(value)
            );
            assert_eq!(&native.cpu.memory[base..base + 512], wanted);
        }
    }
}
