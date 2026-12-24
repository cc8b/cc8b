//! Demanded low-byte shifts checked against numeric oracles, strict host C,
//! raw/optimized native execution, volatile traces, and same-ABI hand code.
mod support;
use eightbit_c::c99::{
    self,
    ir::{Address, Binary, Function, Inst, Local, Program, ValueType},
};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
const BASE: usize = 0x8000;
const EXTENT: usize = 8;
const MEASURE: &str =
    "#include <stdint.h>\nuint8_t byte_promoted(uint8_t value){return (uint8_t)(value<<1);}\n";
fn names() -> Vec<String> {
    (0..16)
        .map(|n| format!("word_byte_{n}"))
        .chain(["byte_promoted".into()])
        .chain((0..32).map(|n| format!("long_byte_{n}")))
        .chain((0..32).map(|n| format!("long_word_{n}")))
        .chain(
            [
                "word_high",
                "long_high",
                "word_variable",
                "word_right",
                "long_right",
                "signed_word",
                "signed_long",
                "volatile_word",
                "volatile_long",
                "call_zero",
                "call_shift",
            ]
            .map(str::to_owned),
        )
        .collect()
}
fn source() -> String {
    let mut source = String::from("#include <stdint.h>\n");
    for n in 0..16 {
        source.push_str(&format!(
            "uint8_t word_byte_{n}(uint16_t value){{return (uint8_t)(value<<{n});}}\n"
        ));
    }
    source.push_str(MEASURE);
    for n in 0..32 {
        source.push_str(&format!(
            "uint8_t long_byte_{n}(uint32_t value){{return (uint8_t)(value<<{n});}}\n"
        ));
    }
    for n in 0..32 {
        source.push_str(&format!(
            "uint16_t long_word_{n}(uint32_t value){{return (uint16_t)(value<<{n});}}\n"
        ));
    }
    source.push_str(r#"
uint8_t word_high(uint16_t value){uint16_t wide=(uint16_t)(value<<1);return (uint8_t)((wide>>8)^(uint8_t)wide);}
uint16_t long_high(uint32_t value){uint32_t wide=value<<1;return (uint16_t)((wide>>16)^(uint16_t)wide);}
uint8_t word_variable(uint16_t value,uint8_t count){return (uint8_t)(value<<count);}
uint8_t word_right(uint16_t value,uint8_t count){return (uint8_t)(value>>count);}
uint16_t long_right(uint32_t value,uint8_t count){return (uint16_t)(value>>count);}
uint8_t signed_word(int16_t value){return (uint8_t)(value<<3);}
uint16_t signed_long(int32_t value){return (uint16_t)(value<<7);}
uint8_t volatile_word(volatile uint16_t *p){return (uint8_t)(*p<<7);}
uint16_t volatile_long(volatile uint32_t *p){return (uint16_t)(*p<<20);}
static uint16_t tick(volatile uint8_t *p){uint8_t old,lo,hi;old=p[0];p[0]=(uint8_t)(old+1u);lo=p[1];hi=p[2];return (uint16_t)((uint16_t)lo|((uint16_t)hi<<8));}
uint8_t call_zero(volatile uint8_t *p){return (uint8_t)(tick(p)<<12);}
uint8_t call_shift(volatile uint8_t *p){return (uint8_t)(tick(p)<<1);}
"#);
    source
}

#[derive(Clone, Copy, Debug)]
struct Case {
    op: u8,
    value: u32,
    count: u8,
    data: [u8; EXTENT],
}
fn cases() -> Vec<Case> {
    let mut all = Vec::new();
    let mut add = |op: u8, value: u32, count: u8| {
        all.push(Case {
            op,
            value,
            count,
            data: [
                value as u8,
                (value >> 8) as u8,
                0xa5,
                0x5a,
                0xff,
                0,
                0x80,
                0x7f,
            ],
        })
    };
    for n in 0..16 {
        for value in 0..=65535 {
            add(n, value, 0);
        }
    }
    for value in 0..=255 {
        add(16, value, 0);
    }
    for n in 0..32 {
        for high in [0, 0x100, 0x12340000, 0xffffff00] {
            for low in 0..=255 {
                add(17 + n, high | low, 0);
            }
        }
    }
    for n in [0, 1, 7, 15, 16, 31] {
        for low in 0..=65535 {
            add(49 + n, ((low ^ 0xa55a) << 16) | low, 0);
        }
    }
    let bounds = [
        0, 1, 0x7f, 0x80, 0xff, 0x100, 0x7fff, 0x8000, 0xffff, 0x10000, 0x7fffffff, 0x80000000,
        0xfffffffe, 0xffffffff,
    ];
    for n in 0..32 {
        for value in bounds {
            add(49 + n, value, 0);
            add(85, value, n);
        }
    }
    for value in 0..=65535 {
        add(81, value, 0);
        add(82, ((value ^ 0xa55a) << 16) | value, 0);
    }
    for n in 0..16 {
        for high in [0, 0x100, 0x8000, 0xff00] {
            for low in 0..=255 {
                add(83, high | low, n);
                add(84, high | low, n);
            }
        }
    }
    for n in 0..32 {
        for high in [0, 0x10000, 0x80000000, 0xffffff00] {
            for low in 0..=255 {
                add(85, high | low, n);
            }
        }
    }
    // These signed left-shift inputs are nonnegative and fit the signed result
    // before conversion on both the 16-bit target and the hosted C compiler.
    for value in 0..=4095 {
        add(86, value, 0);
    }
    for value in 0..=65535 {
        add(87, value, 0);
    }
    for op in 88..=91 {
        for value in 0..=255 {
            add(op, value | (value ^ 0xa5) << 8, 0);
        }
    }
    all
}
fn expected(case: Case) -> (u32, [u8; EXTENT], Vec<MemoryAccess>) {
    let mut data = case.data;
    let mut trace = Vec::new();
    let result = match case.op {
        0..=15 => (case.value.wrapping_shl(u32::from(case.op))) & 255,
        16 => (case.value << 1) & 255,
        17..=48 => case.value.wrapping_shl(u32::from(case.op - 17)) & 255,
        49..=80 => case.value.wrapping_shl(u32::from(case.op - 49)) & 65535,
        81 => {
            let wide = (case.value as u16).wrapping_shl(1);
            u32::from((wide >> 8) ^ (wide & 255))
        }
        82 => {
            let wide = case.value.wrapping_shl(1);
            ((wide >> 16) ^ wide) & 65535
        }
        83 => case.value.wrapping_shl(u32::from(case.count)) & 255,
        84 => (case.value >> case.count) & 255,
        85 => (case.value >> case.count) & 65535,
        86 => (case.value << 3) & 255,
        87 => (case.value << 7) & 65535,
        88 | 89 => {
            let width = if case.op == 88 { 2 } else { 4 };
            for (index, &value) in data[..width].iter().enumerate() {
                trace.push(MemoryAccess::Read {
                    address: (BASE + index) as u16,
                    value,
                });
            }
            if case.op == 88 {
                u32::from(data[0] << 7)
            } else {
                0
            }
        }
        90 | 91 => {
            trace.push(MemoryAccess::Read {
                address: BASE as u16,
                value: data[0],
            });
            data[0] = data[0].wrapping_add(1);
            trace.push(MemoryAccess::Write {
                address: BASE as u16,
                value: data[0],
            });
            for index in [1, 2] {
                trace.push(MemoryAccess::Read {
                    address: (BASE + index) as u16,
                    value: data[index],
                });
            }
            if case.op == 90 {
                0
            } else {
                u32::from(data[1].wrapping_shl(1))
            }
        }
        _ => unreachable!(),
    };
    (result, data, trace)
}

#[test]
fn raw_and_optimized_shifts_match_exhaustive_numeric_oracles_and_effects() {
    let cases = cases();
    let source = source();
    let roots = names();
    for optimized in [false, true] {
        let mut native = Native::new(&source, &roots, optimized, "");
        for &case in &cases {
            let (result, data, trace) = expected(case);
            native.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&case.data);
            native.cpu.trace_user_memory(case.op >= 88);
            let args = match case.op {
                83..=85 => vec![case.value, u32::from(case.count)],
                88..=91 => vec![BASE as u32],
                _ => vec![case.value],
            };
            let name = &roots[usize::from(case.op)];
            assert_eq!(
                native.call(name, name, &args),
                result,
                "opt={optimized}, {case:?}"
            );
            assert_eq!(
                &native.cpu.memory[BASE..BASE + EXTENT],
                data,
                "opt={optimized}, {case:?}"
            );
            if case.op >= 88 {
                let actual: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|event| {
                        let address = match event {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => usize::from(*address),
                        };
                        (BASE..BASE + EXTENT).contains(&address)
                    })
                    .collect();
                assert_eq!(actual, trace, "opt={optimized}, {case:?}");
            }
        }
        eprintln!(
            "Shifts optimized={optimized}: {} cases; {}",
            cases.len(),
            native.directory.display()
        );
    }
}

#[test]
fn clang_and_gcc_o0_o1_match_exact_shift_streams() {
    let directory = directory("host");
    let source_path = directory.join("host.c");
    let source = source();
    let roots = names();
    let mut dispatch = String::new();
    for (op, name) in roots.iter().enumerate() {
        let args = match op {
            83..=85 => "value,input[5]",
            88 => "(volatile uint16_t *)data",
            89 => "(volatile uint32_t *)data",
            90 | 91 => "data",
            _ => "value",
        };
        dispatch.push_str(&format!("case {op}u:result={name}({args});break;\n"));
    }
    fs::write(&source_path,format!(r#"{source}
#include <stdio.h>
#include <stdlib.h>
int main(void){{uint8_t input[14],out[12],i;uint8_t *data=malloc(8u);uint32_t value,result;if(data==NULL)return 3;
while(fread(input,1u,14u,stdin)==14u){{value=(uint32_t)input[1]|((uint32_t)input[2]<<8)|((uint32_t)input[3]<<16)|((uint32_t)input[4]<<24);for(i=0u;i<8u;++i){{data[i]=input[6u+i];}}switch(input[0]){{{dispatch}default:free(data);return 4;}}for(i=0u;i<4u;++i){{out[i]=(uint8_t)(result>>(8u*i));}}for(i=0u;i<8u;++i){{out[4u+i]=data[i];}}if(fwrite(out,1u,12u,stdout)!=12u){{free(data);return 2;}}}}free(data);return ferror(stdin)!=0;}}
"#)).unwrap();
    let cases = cases();
    let mut input = Vec::new();
    let mut wanted = Vec::new();
    for &case in &cases {
        input.push(case.op);
        input.extend(case.value.to_le_bytes());
        input.push(case.count);
        input.extend(case.data);
        let (result, data, _) = expected(case);
        wanted.extend(result.to_le_bytes());
        wanted.extend(data);
    }
    let input_path = directory.join("input.bin");
    fs::write(&input_path, input).unwrap();
    fs::write(directory.join("expected.bin"), &wanted).unwrap();
    for compiler in compilers() {
        for level in ["-O0", "-O1"] {
            let name = format!("{compiler}-{level}");
            let binary = directory.join(&name);
            execute(
                Command::new(&compiler)
                    .args([
                        "-std=c99",
                        level,
                        "-Wall",
                        "-Wextra",
                        "-Werror",
                        "-pedantic",
                    ])
                    .arg(&source_path)
                    .arg("-o")
                    .arg(&binary),
            );
            let actual = execute(Command::new(binary).stdin(fs::File::open(&input_path).unwrap()));
            assert_eq!(actual.len(), wanted.len());
            for (index, (a, b)) in actual
                .chunks_exact(12)
                .zip(wanted.chunks_exact(12))
                .enumerate()
            {
                assert_eq!(a, b, "{name}, {:?}", cases[index]);
            }
            fs::write(directory.join(format!("{name}.bin")), actual).unwrap();
        }
    }
    eprintln!(
        "Shifts Clang/GCC -O0/-O1: {} cases each; {}",
        cases.len(),
        directory.display()
    );
}

#[test]
fn demanded_shift_widths_preserve_upper_bit_consumers_and_variable_inputs() {
    let program = c99::compile(&source(), &[], &names(), true).unwrap();
    for function in &program.functions {
        for inst in &function.instructions {
            if let Inst::Binary {
                dst,
                lhs,
                op: Binary::Shl | Binary::Shr,
                ..
            } = inst
            {
                match function.name.as_str() {
                    "byte_promoted" => assert_eq!(function.values[*dst].size, 1),
                    "word_high" | "word_variable" | "word_right" => {
                        assert_eq!(function.values[*lhs].size, 2, "{}", function.name)
                    }
                    "long_high" | "long_right" => {
                        assert_eq!(function.values[*lhs].size, 4, "{}", function.name)
                    }
                    _ => {}
                }
            }
        }
    }
}

#[test]
fn promoted_byte_shift_matches_handwritten_abi_and_optional_b_baseline() {
    let roots = ["byte_promoted".into()];
    let mut report = String::from("variant,code_bytes,calls,min_cycles,mean_cycles,max_cycles\n");
    for optimized in [false, true] {
        let mut native = Native::new(
            MEASURE,
            &roots,
            optimized,
            include_str!("fixtures/shift_demand_handwritten_6502.s"),
        );
        let mut baseline = std::env::var_os("EIGHTBIT_SHIFT_BASELINE_COMPILER").map(|path| {
            let source = native.directory.join("baseline.c");
            let assembly = native.directory.join("baseline.s");
            fs::write(&source, MEASURE).unwrap();
            let mut command = Command::new(path);
            command.args(["--whole-program", "--entry", "byte_promoted"]);
            if !optimized {
                command.arg("--no-opt");
            }
            execute(command.arg(source).arg(&assembly));
            Native::assembly(
                c99::compile(MEASURE, &[], &roots, optimized).unwrap(),
                fs::read_to_string(assembly).unwrap(),
                "",
            )
        });
        for variant in ["current", "handwritten", "baseline"] {
            if variant == "baseline" && baseline.is_none() {
                continue;
            }
            let mut minimum = u64::MAX;
            let mut maximum = 0;
            let mut total = 0;
            for input in 0..=255u32 {
                let machine = if variant == "baseline" {
                    baseline.as_mut().unwrap()
                } else {
                    &mut native
                };
                let target = if variant == "handwritten" {
                    "hand_byte_promoted"
                } else {
                    "byte_promoted"
                };
                assert_eq!(
                    machine.call(target, "byte_promoted", &[input]),
                    (input << 1) & 255
                );
                let at = usize::from(machine.symbols["byte_promoted__arg0"]);
                assert_eq!(machine.cpu.memory[at], input as u8);
                let cycles = machine.cpu.last_cycles();
                minimum = minimum.min(cycles);
                maximum = maximum.max(cycles);
                total += cycles;
                if variant == "handwritten" {
                    assert_eq!(cycles, 16);
                }
            }
            let code = if variant == "baseline" {
                baseline.as_ref().unwrap().code
            } else if variant == "handwritten" {
                let size = usize::from(
                    native.symbols["hand_byte_promoted_end"] - native.symbols["hand_byte_promoted"],
                );
                assert_eq!(size, 8);
                size
            } else {
                native.code
            };
            report.push_str(&format!(
                "{variant}_opt{},{code},256,{minimum},{},{maximum}\n",
                u8::from(optimized),
                total / 256
            ));
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/shift-demand-costs.csv");
    fs::write(&path, &report).unwrap();
    eprintln!("{report}Costs: {}", path.display());
}

#[test]
fn mutable_ir_shift_destinations_and_counts_preserve_every_definition() {
    let word = ValueType::WORD;
    let byte = ValueType::BYTE;
    for variant in 0..4 {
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
            Inst::Address {
                dst: 3,
                address: Address::Local(1),
            },
            Inst::Load {
                dst: 2,
                address: 3,
                volatile: false,
            },
            Inst::Const { dst: 4, value: 1 },
            Inst::Const { dst: 5, value: 9 },
        ];
        if variant == 2 {
            instructions.push(Inst::Load {
                dst: 6,
                address: 0,
                volatile: false,
            });
        }
        instructions.extend([
            Inst::Branch {
                condition: 2,
                yes: 100,
                no: 101,
            },
            Inst::Label(100),
        ]);
        if variant == 3 {
            instructions.push(Inst::Const { dst: 4, value: 1 });
        } else {
            instructions.push(Inst::Binary {
                dst: 6,
                op: Binary::Shl,
                lhs: if variant == 2 { 6 } else { 1 },
                rhs: 4,
            });
        }
        instructions.extend([Inst::Jump(102), Inst::Label(101)]);
        if variant == 3 {
            instructions.push(Inst::Const { dst: 4, value: 9 });
        } else {
            instructions.push(Inst::Binary {
                dst: 6,
                op: if variant == 1 {
                    Binary::Shr
                } else {
                    Binary::Shl
                },
                lhs: if variant == 2 { 6 } else { 1 },
                rhs: if variant == 1 { 4 } else { 5 },
            });
        }
        instructions.push(Inst::Label(102));
        if variant == 3 {
            instructions.push(Inst::Binary {
                dst: 6,
                op: Binary::Shl,
                lhs: 1,
                rhs: 4,
            });
        }
        instructions.extend([
            Inst::Cast {
                dst: 7,
                src: 6,
                boolean: false,
            },
            Inst::Return(Some(7)),
        ]);
        let function = Function {
            name: "entry".into(),
            params: vec![0, 1],
            return_type: Some(byte),
            locals: vec![
                Local {
                    name: "input".into(),
                    size: 2,
                    alignment: 1,
                    volatile: false,
                },
                Local {
                    name: "choose_left".into(),
                    size: 1,
                    alignment: 1,
                    volatile: false,
                },
            ],
            values: vec![word, word, byte, word, word, word, word, byte],
            instructions,
        };
        for optimized in [false, true] {
            let mut program = Program {
                objects: vec![],
                functions: vec![function.clone()],
                roots: vec!["entry".into()],
            };
            c99::verify::verify(&program).unwrap();
            if optimized {
                c99::opt::optimize(&mut program).unwrap();
            }
            let ir = format!("{program:#?}");
            let assembly = c99::backend::emit(&program).unwrap();
            let mut native = Native::assembly(program, assembly, "");
            fs::write(native.directory.join("program.ir"), ir).unwrap();
            for input in 0..=65535u32 {
                for left in [0, 1] {
                    let expected = if left != 0 {
                        (input << 1) & 255
                    } else if variant == 1 {
                        (input >> 1) & 255
                    } else {
                        (input << 9) & 255
                    };
                    assert_eq!(
                        native.call("entry", "entry", &[input, left]),
                        expected,
                        "variant={variant}, opt={optimized}, input={input:04x}, left={left}"
                    );
                }
            }
        }
    }
    eprintln!(
        "Mutable shift IR: 4 variants × 65,536 words × 2 branches × 2 modes = 1,048,576 calls"
    );
}
fn directory(kind: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "shift-demand-{}-{}-{kind}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&path).unwrap();
    path
}
fn execute(command: &mut Command) -> Vec<u8> {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}
fn field(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|value| value.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
fn compilers() -> [String; 2] {
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|name| {
            Command::new(name)
                .arg("--version")
                .output()
                .is_ok_and(|out| {
                    out.status.success()
                        && !String::from_utf8_lossy(&out.stdout)
                            .to_lowercase()
                            .contains("clang")
                })
        })
        .expect("independent condition tests require GNU GCC alongside Clang");
    ["clang".into(), gcc.into()]
}
#[derive(Clone)]
struct Abi {
    args: Vec<usize>,
    result: usize,
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    abi: HashMap<String, Abi>,
    directory: PathBuf,
    code: usize,
}
impl Native {
    fn new(source: &str, roots: &[String], optimized: bool, extra: &str) -> Self {
        let program = c99::compile(source, &[], roots, optimized).unwrap();
        let assembly = c99::backend::emit(&program).unwrap();
        let native = Self::assembly(program, assembly, extra);
        fs::write(native.directory.join("source.c"), source).unwrap();
        native
    }
    fn assembly(program: Program, mut assembly: String, extra: &str) -> Self {
        let directory = directory("native");
        let abi = program
            .functions
            .iter()
            .map(|f| {
                (
                    f.name.clone(),
                    Abi {
                        args: f
                            .params
                            .iter()
                            .map(|&p| usize::from(f.locals[p].size))
                            .collect(),
                        result: f.return_type.map_or(0, |t| usize::from(t.size)),
                    },
                )
            })
            .collect();
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(extra);
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin") as u16;
        let symbols: HashMap<String, u16> = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let f: Vec<_> = line.split_whitespace().collect();
                (f.len() == 3 && f[0] == "al").then(|| {
                    (
                        f[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(f[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let image = fs::read(binary).unwrap();
        assert!(usize::from(origin) + image.len() < BASE);
        let mut cpu = Cpu::new(&image, origin);
        let ram_end = field(&manifest, "bss_origin") + field(&manifest, "bss_bytes");
        cpu.allow_user_memory(0x200, ram_end - 0x200).unwrap();
        cpu.memory[0x200..ram_end].fill(0);
        let data = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        cpu.allow_user_memory(BASE as u16, EXTENT).unwrap();
        let code = usize::from(symbols["generated_end"] - origin);
        Self {
            cpu,
            symbols,
            abi,
            directory,
            code,
        }
    }
    fn call(&mut self, target: &str, name: &str, args: &[u32]) -> u32 {
        let abi = &self.abi[name];
        assert_eq!(args.len(), abi.args.len());
        for (index, (&value, &size)) in args.iter().zip(&abi.args).enumerate() {
            let at = usize::from(self.symbols[&format!("{name}__arg{index}")]);
            self.cpu.memory[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.symbols[target], &[])
            .unwrap_or_else(|error| panic!("{target}: {error}; {}", self.directory.display()));
        let at = usize::from(self.symbols[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..abi.result].copy_from_slice(&self.cpu.memory[at..at + abi.result]);
        u32::from_le_bytes(bytes)
    }
}

#[test]
fn constant_byte_shifts_four_through_six_match_hosts_and_handwritten_costs() {
    let mut source = String::from("#include <stdint.h>\n");
    let mut names = Vec::new();
    let mut expected = Vec::new();
    for bits in 4..=6u32 {
        for left in [false, true] {
            let name = format!("byte_{}_{bits}", if left { "left" } else { "right" });
            let expression = format!("(uint8_t)(value {} {bits})", if left { "<<" } else { ">>" });
            let function = format!("uint8_t {name}(uint8_t value){{return {expression};}}\n");
            source.push_str(&function);
            names.push(name.clone());
            let opcode = if left { "asl" } else { "lsr" };
            let hand = format!("\n.export hand_shift, hand_shift_end\nhand_shift:\n    lda {name}__arg0\n{}    sta {name}__result\n    rts\nhand_shift_end:\n",format!("    {opcode} a\n").repeat(bits as usize));
            for optimized in [false, true] {
                let mut native = Native::new(
                    &format!("#include <stdint.h>\n{function}"),
                    &[],
                    optimized,
                    &hand,
                );
                let hand_bytes =
                    usize::from(native.symbols["hand_shift_end"] - native.symbols["hand_shift"]);
                assert_eq!(hand_bytes, 7 + bits as usize);
                for value in 0..=255u32 {
                    let wanted = if left {
                        (value << bits) & 255
                    } else {
                        value >> bits
                    };
                    assert_eq!(native.call(&name, &name, &[value]), wanted);
                    let generated_cycles = native.cpu.last_cycles();
                    assert_eq!(native.call("hand_shift", &name, &[value]), wanted);
                    assert_eq!(native.cpu.last_cycles(), 14 + u64::from(bits) * 2);
                    if optimized {
                        let expected = if bits == 6 {
                            22
                        } else {
                            14 + u64::from(bits) * 2
                        };
                        assert_eq!(generated_cycles, expected);
                    }
                }
                if optimized {
                    assert_eq!(native.code, hand_bytes - usize::from(bits == 6));
                    println!(
                        "{name} generated {} bytes and {} cycles against handwritten {hand_bytes} bytes and {} cycles including RTS",
                        native.code,
                        if bits == 6 { 22 } else { 14 + bits * 2 },
                        14 + bits * 2
                    );
                }
            }
            if let Some(compiler) = std::env::var_os("EIGHTBIT_SHIFT_BASELINE_COMPILER") {
                let baseline_directory = directory("constant-byte-baseline");
                let input = baseline_directory.join("source.c");
                let output = baseline_directory.join("program.s");
                let baseline_source = format!("#include <stdint.h>\n{function}");
                fs::write(&input, &baseline_source).unwrap();
                execute(
                    Command::new(compiler)
                        .arg("--whole-program")
                        .arg(&input)
                        .arg(&output),
                );
                let mut baseline = Native::assembly(
                    c99::compile(&baseline_source, &[], &[], true).unwrap(),
                    fs::read_to_string(output).unwrap(),
                    "",
                );
                let mut min = u64::MAX;
                let mut max = 0;
                for value in 0..=255u32 {
                    let wanted = if left {
                        (value << bits) & 255
                    } else {
                        value >> bits
                    };
                    assert_eq!(baseline.call(&name, &name, &[value]), wanted);
                    min = min.min(baseline.cpu.last_cycles());
                    max = max.max(baseline.cpu.last_cycles());
                }
                println!(
                    "{name}: saved compiler {} bytes, {min}..{max} cycles includingRTS",
                    baseline.code
                );
            }
            expected.extend((0..=255u32).map(|value| {
                if left {
                    (value << bits) as u8
                } else {
                    (value >> bits) as u8
                }
            }));
        }
    }
    source.push_str("int8_t signed_four(int8_t value){return (int8_t)(value>>4);}\nuint8_t word_high_four(uint16_t value){return (uint8_t)(value>>12);}\n");
    for optimized in [false, true] {
        let mut native = Native::new(&source, &[], optimized, "");
        for value in 0..=255u32 {
            assert_eq!(
                native.call("signed_four", "signed_four", &[value]),
                u32::from(((value as u8 as i8) >> 4) as u8)
            );
        }
        for value in 0..=65535u32 {
            assert_eq!(
                native.call("word_high_four", "word_high_four", &[value]),
                value >> 12
            );
        }
    }
    let host_directory = directory("constant-byte-host");
    source.push_str("#include <stdio.h>\nint main(void){unsigned value;\n");
    for name in names {
        source.push_str(&format!(
            "for(value=0;value<256u;++value)putchar({name}((uint8_t)value));\n"
        ));
    }
    source.push_str("return 0;}\n");
    let file = host_directory.join("source.c");
    fs::write(&file, source).unwrap();
    for (index, cc) in compilers().iter().enumerate() {
        let executable = host_directory.join(format!("host-{index}"));
        execute(
            Command::new(cc)
                .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
                .arg(&file)
                .arg("-o")
                .arg(&executable),
        );
        assert_eq!(execute(&mut Command::new(executable)), expected);
    }
}

#[path = "support/byte_extract.rs"]
mod byte_extract;

#[test]
fn shifted_edge_bit_can_also_supply_a_later_result() {
    let source = r#"
        #include <stdint.h>
        uint32_t saved(uint8_t x, uint8_t y) {
            uint8_t edge = x >> 7;
            x <<= 1;
            y >>= 1;
            if (edge) y ^= 0x35u;
            return ((uint32_t)edge << 16) | ((uint16_t)x << 8) | y;
        }
        uint16_t step(uint8_t x, uint8_t y) {
            uint8_t edge = x & 1u;
            x >>= 1;
            y <<= 1;
            if (!edge) y |= 1u;
            return ((uint16_t)x << 8) | y;
        }
    "#;
    let roots = ["saved", "step"].map(str::to_owned);
    let mut native = Native::new(source, &roots, true, "");
    for x in 0..=255 {
        for y in 0..=255 {
            let edge = x >> 7;
            let saved = (x << 9) | ((y >> 1) ^ (edge * 0x35));
            let step = (x >> 1) << 8 | ((y << 1) & 255) | ((x & 1) ^ 1);
            assert_eq!(native.call("saved", "saved", &[x, y]), saved);
            assert_eq!(native.call("step", "step", &[x, y]), step);
        }
    }
}

#[test]
fn shifted_byte_windows_match_every_pair_of_input_bytes() {
    let (source, cases) = byte_extract::fixture();
    let roots = cases.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    let mut native = Native::new(&source, &roots, true, "");
    let mut clocks = 0;
    for case in cases {
        let name = &case.name;
        clocks += case.exercise(|x| {
            let result = native.call(name, name, &[x]);
            (result, native.cpu.last_cycles())
        });
    }
    println!("6502 byte windows {} bytes, {clocks} clocks", native.code);
    // The full-width sequences used 978 bytes and 185,335,808 clocks.
    assert!(native.code <= 544 && clocks <= 32 * 32 * 65_536);
}

#[test]
fn shifted_bytes_preserve_all_volatile_reads_full_results_and_sign_bits() {
    let source = include_str!("fixtures/byte_extract_guards.c");
    let roots = ["sample", "observed", "sign_fill"].map(str::to_owned);
    for optimized in [false, true] {
        let mut native = Native::new(source, &roots, optimized, "");
        native.cpu.trace_user_memory(true);
        let word = 0x9483_7615u32;
        native.cpu.memory[BASE..BASE + 4].copy_from_slice(&word.to_le_bytes());
        let value = native.call("sample", "sample", &[BASE as u32, 0xa5]);
        assert_eq!(value, (word >> 11) as u8 as u32 ^ 0xa5);
        let trace: Vec<_> = native
            .cpu
            .memory_accesses()
            .iter()
            .copied()
            .filter(|op| {
                let (MemoryAccess::Read { address, .. } | MemoryAccess::Write { address, .. }) = op;
                usize::from(*address) >= BASE
            })
            .collect();
        let expected: Vec<_> = word
            .to_le_bytes()
            .into_iter()
            .enumerate()
            .map(|(i, value)| MemoryAccess::Read {
                address: (BASE + i) as u16,
                value,
            })
            .collect();
        assert_eq!(trace, expected);
        native.cpu.trace_user_memory(false);
        for x in [0, 1, 15, 16, 0x1000, 0x7fff, 0x8000, 0xffff] {
            let y = x ^ 0x1000;
            let full = x >> 4;
            assert_eq!(
                native.call("observed", "observed", &[x, y]),
                full + (full & 255) + u32::from(y >= 16)
            );
            assert_eq!(
                native.call("sign_fill", "sign_fill", &[x, y]),
                u32::from(((x as i16 >> 11) as u8) ^ y as u8)
            );
        }
    }
}
