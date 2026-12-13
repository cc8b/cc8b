//! Rotate semantics and recognition checked against independent bit arithmetic,
//! hosted C, guarded assembled 6502, and handwritten routines with the same ABI.
mod support;
use eightbit_c::c99::{
    self,
    ir::{Address, Binary, Function, Inst, Local, Object, Program, ValueType},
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
const ROTATE32: &str =
    "#include <stdint.h>\nuint32_t rotate32(uint32_t x){return (x<<1)|(x>>31);}\n";
const GLOBAL:&str="#include <stdint.h>\nuint32_t pattern;\nuint8_t rotate_global(void){uint32_t old=pattern;pattern=(old<<1)|(old>>31);return (uint8_t)(old>>31);}\n";
#[derive(Clone)]
struct Operation {
    name: String,
    width: u8,
    left: u8,
    right_form: bool,
}
fn operations() -> Vec<Operation> {
    let mut all = Vec::new();
    for width in [1, 2, 4] {
        for left in 1..width * 8 {
            for right_form in [false, true] {
                all.push(Operation {
                    name: format!(
                        "rot{}_{}_{}",
                        width * 8,
                        left,
                        if right_form { "r" } else { "l" }
                    ),
                    width,
                    left,
                    right_form,
                });
            }
        }
    }
    all
}
fn source() -> String {
    let mut source = String::from("#include <stdint.h>\n");
    for op in operations() {
        let width = op.width * 8;
        let left = op.left;
        let right = width - left;
        let expression = if op.right_form {
            format!("(x>>{left})|(x<<{right})")
        } else {
            format!("(x<<{left})|(x>>{right})")
        };
        source.push_str(&format!(
            "uint{width}_t {}(uint{width}_t x){{return (uint{width}_t)({expression});}}\n",
            op.name
        ));
    }
    source.push_str(r#"
uint32_t different(uint32_t x,uint32_t y){return (x<<1)|(y>>31);}
uint32_t xor_pattern(uint32_t x){return (x<<1)^(x>>31);}
uint16_t signed_pattern(int16_t x){return (uint16_t)((x<<1)|(x>>15));}
uint8_t narrow_byte(uint32_t x){return (uint8_t)((x<<1)|(x>>31));}
uint16_t narrow_word(uint32_t x){return (uint16_t)((x<<1)|(x>>31));}
uint32_t observed_shift(uint32_t x,uint8_t *p){uint32_t left=x<<1;p[0]=(uint8_t)left;p[1]=(uint8_t)(left>>8);p[2]=(uint8_t)(left>>16);p[3]=(uint8_t)(left>>24);return left|(x>>31);}
uint32_t volatile_once(volatile uint32_t *p){uint32_t x=*p;return (x<<1)|(x>>31);}
uint32_t volatile_twice(volatile uint32_t *p){uint32_t x,y;x=*p;y=*p;return (x<<1)|(y>>31);}
static uint32_t tick(volatile uint8_t *p){uint8_t old,a,b,c,d;old=p[0];p[0]=(uint8_t)(old+1u);a=p[1];b=p[2];c=p[3];d=p[4];return (uint32_t)a|((uint32_t)b<<8)|((uint32_t)c<<16)|((uint32_t)d<<24);}
uint32_t calls(volatile uint8_t *p){uint32_t x,y;x=tick(p);y=tick(p);return (x<<1)|(y>>31);}
uint32_t bad_complement(uint32_t x){return (x<<3)|(x>>30);}
uint32_t variable(uint32_t x,uint8_t count){return (x<<count)|(x>>(32u-count));}
"#);
    source
}
fn roots() -> Vec<String> {
    operations()
        .into_iter()
        .map(|op| op.name)
        .chain(
            [
                "different",
                "xor_pattern",
                "signed_pattern",
                "narrow_byte",
                "narrow_word",
                "observed_shift",
                "volatile_once",
                "volatile_twice",
                "calls",
                "bad_complement",
                "variable",
            ]
            .map(str::to_owned),
        )
        .collect()
}
fn mask(width: u8) -> u32 {
    if width == 4 {
        u32::MAX
    } else {
        (1u32 << (8 * width)) - 1
    }
}
fn rotate(value: u32, width: u8, left: u8) -> u32 {
    let bits = u32::from(width) * 8;
    let value = u64::from(value & mask(width));
    (((value << left) | (value >> (bits - u32::from(left)))) & u64::from(mask(width))) as u32
}
fn samples(width: u8, count: usize) -> Vec<u32> {
    let mut values = vec![
        0,
        1,
        2,
        0x7f,
        0x80,
        0xff,
        0x100,
        0x7fff,
        0x8000,
        0xffff,
        0x10000,
        0x7fffffff,
        0x80000000,
        0xaaaaaaaa,
        0x55555555,
        u32::MAX,
    ];
    for bit in 0..width * 8 {
        values.push(1u32 << bit);
        values.push(!(1u32 << bit));
    }
    let mut seed = 0x12ab89cdu32;
    for _ in 0..count {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        values.push(seed);
    }
    for value in &mut values {
        *value &= mask(width);
    }
    values.sort_unstable();
    values.dedup();
    values
}
#[derive(Clone, Copy, Debug)]
struct Case {
    op: usize,
    x: u32,
    y: u32,
    data: [u8; EXTENT],
}
fn cases() -> Vec<Case> {
    let mut all = Vec::new();
    let ops = operations();
    for (op, operation) in ops.iter().enumerate() {
        let values = if operation.width == 1 {
            (0..=255).collect()
        } else if operation.width == 2 {
            (0..=65535).collect()
        } else {
            samples(4, 256)
        };
        for x in values {
            all.push(Case {
                op,
                x,
                y: 0,
                data: [0xa5, 0x5a, 0x80, 0x7f, 0, 1, 255, 0x33],
            });
        }
    }
    for extra in 0..11 {
        let values = if extra == 2 {
            (0..=16383).collect()
        } else {
            samples(4, 1024)
        };
        for (index, x) in values.into_iter().enumerate() {
            all.push(Case {
                op: ops.len() + extra,
                x,
                y: if extra == 10 {
                    (index % 31 + 1) as u32
                } else {
                    x ^ 0x80000000
                },
                data: [
                    x as u8,
                    (x >> 8) as u8,
                    (x >> 16) as u8,
                    (x >> 24) as u8,
                    0xa5,
                    0x5a,
                    0xff,
                    0,
                ],
            });
        }
    }
    all
}
fn expected(case: Case, ops: &[Operation]) -> (u32, [u8; EXTENT], Vec<MemoryAccess>) {
    let mut data = case.data;
    let mut trace = Vec::new();
    let value = if case.op < ops.len() {
        let op = &ops[case.op];
        rotate(
            case.x,
            op.width,
            if op.right_form {
                op.width * 8 - op.left
            } else {
                op.left
            },
        )
    } else {
        match case.op - ops.len() {
            0 => (case.x << 1) | (case.y >> 31),
            1 => rotate(case.x, 4, 1),
            2 => (case.x << 1) & 65535,
            3 => rotate(case.x, 4, 1) & 255,
            4 => rotate(case.x, 4, 1) & 65535,
            5 => {
                data[..4].copy_from_slice(&(case.x << 1).to_le_bytes());
                rotate(case.x, 4, 1)
            }
            6 | 7 => {
                let times = if case.op - ops.len() == 6 { 1 } else { 2 };
                for _ in 0..times {
                    for (index, &value) in data[..4].iter().enumerate() {
                        trace.push(MemoryAccess::Read {
                            address: (BASE + index) as u16,
                            value,
                        });
                    }
                }
                rotate(u32::from_le_bytes(data[..4].try_into().unwrap()), 4, 1)
            }
            8 => {
                for _ in 0..2 {
                    trace.push(MemoryAccess::Read {
                        address: BASE as u16,
                        value: data[0],
                    });
                    data[0] = data[0].wrapping_add(1);
                    trace.push(MemoryAccess::Write {
                        address: BASE as u16,
                        value: data[0],
                    });
                    for (index, &value) in data[1..5].iter().enumerate() {
                        trace.push(MemoryAccess::Read {
                            address: (BASE + index + 1) as u16,
                            value,
                        });
                    }
                }
                rotate(u32::from_le_bytes(data[1..5].try_into().unwrap()), 4, 1)
            }
            9 => (case.x << 3) | (case.x >> 30),
            10 => rotate(case.x, 4, case.y as u8),
            _ => unreachable!(),
        }
    };
    (value, data, trace)
}

#[test]
fn source_rotates_match_host_independent_values_and_exact_native_effects() {
    let cases = cases();
    let ops = operations();
    let roots = roots();
    for optimized in [false, true] {
        let mut native = Native::new(&source(), &roots, optimized, "");
        for &case in &cases {
            let (result, data, trace) = expected(case, &ops);
            native.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&case.data);
            native.cpu.trace_user_memory(case.op >= ops.len() + 6);
            let args = if case.op < ops.len() {
                vec![case.x]
            } else {
                match case.op - ops.len() {
                    0 | 10 => vec![case.x, case.y],
                    5 => vec![case.x, BASE as u32],
                    6..=8 => vec![BASE as u32],
                    _ => vec![case.x],
                }
            };
            let name = &roots[case.op];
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
            if case.op >= ops.len() + 6 {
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
            "Rotate source optimized={optimized}: {} cases; {}",
            cases.len(),
            native.directory.display()
        );
    }
}

#[test]
fn clang_gcc_o0_o1_match_canonical_rotate_streams() {
    let directory = directory("host");
    let source_path = directory.join("host.c");
    let source = source();
    let roots = roots();
    let ops = operations();
    let mut dispatch = String::new();
    for (op, name) in roots.iter().enumerate() {
        let args = if op < ops.len() {
            "x"
        } else {
            match op - ops.len() {
                0 | 10 => "x,y",
                5 => "x,data",
                6 | 7 => "(volatile uint32_t *)data",
                8 => "data",
                _ => "x",
            }
        };
        dispatch.push_str(&format!("case {op}u:result={name}({args});break;\n"));
    }
    fs::write(&source_path,format!(r#"{source}
#include <stdio.h>
#include <stdlib.h>
int main(void){{uint8_t input[17],out[12],i;uint32_t x,y,result;uint8_t *data=malloc(8u);if(data==NULL)return 3;while(fread(input,1u,17u,stdin)==17u){{x=(uint32_t)input[1]|((uint32_t)input[2]<<8)|((uint32_t)input[3]<<16)|((uint32_t)input[4]<<24);y=(uint32_t)input[5]|((uint32_t)input[6]<<8)|((uint32_t)input[7]<<16)|((uint32_t)input[8]<<24);for(i=0u;i<8u;++i){{data[i]=input[9u+i];}}switch(input[0]){{{dispatch}default:free(data);return 4;}}for(i=0u;i<4u;++i){{out[i]=(uint8_t)(result>>(i*8u));}}for(i=0u;i<8u;++i){{out[4u+i]=data[i];}}if(fwrite(out,1u,12u,stdout)!=12u){{free(data);return 2;}}}}free(data);return ferror(stdin)!=0;}}
"#)).unwrap();
    let cases = cases();
    let mut input = Vec::new();
    let mut wanted = Vec::new();
    for &case in &cases {
        input.push(case.op as u8);
        input.extend(case.x.to_le_bytes());
        input.extend(case.y.to_le_bytes());
        input.extend(case.data);
        let (result, data, _) = expected(case, &ops);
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
        "Rotate host Clang/GCC -O0/-O1: {} cases each; {}",
        cases.len(),
        directory.display()
    );
}
fn directory(kind: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "rotate-{}-{}-{kind}",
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

fn local(name: &str, size: u16) -> Local {
    Local {
        name: name.into(),
        size,
        alignment: 1,
        volatile: false,
    }
}
fn direct(width: u8, left: u8, in_place: bool) -> Program {
    let ty = ValueType {
        size: u16::from(width),
        signed: false,
    };
    let dst = if in_place { 1 } else { 2 };
    Program {
        objects: vec![],
        roots: vec!["entry".into()],
        functions: vec![Function {
            name: "entry".into(),
            params: vec![0],
            return_type: Some(ty),
            locals: vec![local("input", ty.size)],
            values: vec![ValueType::WORD, ty, ty, ty, ty],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Local(0),
                },
                Inst::Load {
                    dst: 1,
                    address: 0,
                    volatile: false,
                },
                Inst::Rotate { dst, src: 1, left },
                Inst::Const {
                    dst: 3,
                    value: 0x5a,
                },
                Inst::Binary {
                    dst: 4,
                    op: Binary::Xor,
                    lhs: dst,
                    rhs: 3,
                },
                Inst::Return(Some(4)),
            ],
        }],
    }
}
fn from_ir(mut program: Program, optimized: bool, extra: &str) -> Native {
    c99::verify::verify(&program).unwrap();
    if optimized {
        c99::opt::optimize(&mut program).unwrap();
    }
    let ir = format!("{program:#?}");
    let assembly = c99::backend::emit(&program).unwrap();
    let native = Native::assembly(program, assembly, extra);
    fs::write(native.directory.join("program.ir"), ir).unwrap();
    native
}

#[test]
fn direct_ir_all_counts_in_place_distinct_and_narrowed_results() {
    let mut calls = 0;
    for width in [1, 2, 4] {
        for left in 1..width * 8 {
            let values = if width == 1 {
                (0..=255).collect()
            } else if width == 2 && [1, 7, 8, 15].contains(&left) {
                (0..=65535).collect()
            } else {
                samples(width, 512)
            };
            for in_place in [false, true] {
                for optimized in [false, true] {
                    let mut native = from_ir(direct(width, left, in_place), optimized, "");
                    for &value in &values {
                        assert_eq!(native.call("entry","entry",&[value]),rotate(value,width,left)^0x5a,"width={width}, left={left}, inplace={in_place}, opt={optimized}, input={value:08x}");
                        calls += 1;
                    }
                }
            }
        }
    }
    // A narrowed result still depends on high source bits moved into low bits.
    for result_width in [1, 2] {
        for left in [1, 7, 8, 15, 16, 24, 31] {
            let mut program = direct(4, left, false);
            let function = &mut program.functions[0];
            let ty = ValueType {
                size: result_width,
                signed: false,
            };
            function.values.push(ty);
            function.instructions.pop();
            function.instructions.extend([
                Inst::Cast {
                    dst: 5,
                    src: 4,
                    boolean: false,
                },
                Inst::Return(Some(5)),
            ]);
            function.return_type = Some(ty);
            for optimized in [false, true] {
                let mut native = from_ir(program.clone(), optimized, "");
                for value in samples(4, 256) {
                    assert_eq!(
                        native.call("entry", "entry", &[value]),
                        (rotate(value, 4, left) ^ 0x5a) & mask(result_width as u8)
                    );
                    calls += 1;
                }
            }
        }
    }
    eprintln!("Direct Rotate in-place/distinct/narrowed: {calls} native calls");
}

#[test]
fn rotate_verifier_rejects_invalid_width_count_and_signed_types() {
    for (width, left, signed) in [
        (1, 0, false),
        (1, 8, false),
        (2, 16, false),
        (4, 32, false),
        (4, 255, false),
        (3, 1, false),
        (2, 1, true),
    ] {
        let mut program = direct(width, left, false);
        for ty in &mut program.functions[0].values[1..] {
            ty.signed = signed;
        }
        program.functions[0].return_type.as_mut().unwrap().signed = signed;
        assert!(
            c99::verify::verify(&program).is_err(),
            "width={width}, left={left}, signed={signed}"
        );
    }
    let mut program = direct(4, 1, false);
    program.functions[0].values[2].size = 2;
    assert!(c99::verify::verify(&program).is_err());
}

#[test]
fn recognition_requires_the_original_unsigned_snapshot_and_legal_counts() {
    let program = c99::compile(&source(), &[], &roots(), true).unwrap();
    for op in operations() {
        if op.width == 1 {
            continue;
        }
        let function = program
            .functions
            .iter()
            .find(|f| f.name == op.name)
            .unwrap();
        let expected = if op.right_form {
            op.width * 8 - op.left
        } else {
            op.left
        };
        assert!(
            function
                .instructions
                .iter()
                .any(|inst| matches!(inst,Inst::Rotate{left,..}if *left==expected)),
            "missing Rotate for {}",
            op.name
        );
    }
    for name in [
        "different",
        "xor_pattern",
        "signed_pattern",
        "volatile_twice",
        "calls",
        "bad_complement",
        "variable",
    ] {
        let function = program.functions.iter().find(|f| f.name == name).unwrap();
        assert!(
            !function
                .instructions
                .iter()
                .any(|i| matches!(i, Inst::Rotate { .. })),
            "unsafe/unrequested match in {name}"
        );
    }
    // These C shift counts are not legal in the target model. Check recognition
    // conservatism only; do not execute or send undefined cases to host C.
    for body in ["(x<<0)|(x>>16)", "(x<<16)|(x>>0)", "(x<<-1)|(x>>17)"] {
        let source = format!(
            "#include <stdint.h>\nuint16_t entry(uint16_t x){{return (uint16_t)({body});}}\n"
        );
        let program = c99::compile(&source, &[], &["entry".into()], true).unwrap();
        assert!(
            !program.functions[0]
                .instructions
                .iter()
                .any(|i| matches!(i, Inst::Rotate { .. })),
            "{body}"
        );
    }
}

#[test]
fn shifted_physical_overlap_keeps_the_entire_source_snapshot() {
    // This function name deliberately resembles a global-object assembler
    // prefix. Its value slots are still overlapping activation storage.
    let name = "__eb_obj_mimic";
    let mut calls = 0;
    for width in [2, 4] {
        let ty = ValueType {
            size: u16::from(width),
            signed: false,
        };
        for delta in [-1i8, 1] {
            for left in 1..width * 8 {
                for optimized in [false, true] {
                    let function = Function {
                        name: name.into(),
                        params: vec![0],
                        return_type: Some(ty),
                        locals: vec![local("input", ty.size)],
                        values: vec![
                            ty,
                            ty,
                            ValueType::WORD,
                            ValueType::WORD,
                            ValueType::WORD,
                            ValueType::WORD,
                            ty,
                            ty,
                        ],
                        instructions: vec![
                            Inst::Address {
                                dst: 2,
                                address: Address::Local(0),
                            },
                            Inst::Load {
                                dst: 0,
                                address: 2,
                                volatile: false,
                            },
                            Inst::Address {
                                dst: 3,
                                address: Address::Value(0),
                            },
                            Inst::Const { dst: 5, value: 1 },
                            Inst::Binary {
                                dst: 4,
                                op: if delta < 0 { Binary::Sub } else { Binary::Add },
                                lhs: 3,
                                rhs: 5,
                            },
                            Inst::Load {
                                dst: 1,
                                address: 4,
                                volatile: false,
                            },
                            Inst::Rotate {
                                dst: 0,
                                src: 1,
                                left,
                            },
                            Inst::Const {
                                dst: 6,
                                value: 0x5a,
                            },
                            Inst::Binary {
                                dst: 7,
                                op: Binary::Xor,
                                lhs: 0,
                                rhs: 6,
                            },
                            Inst::Return(Some(7)),
                        ],
                    };
                    let mut program = Program {
                        objects: vec![],
                        functions: vec![function],
                        roots: vec![name.into()],
                    };
                    c99::verify::verify(&program).unwrap();
                    if optimized {
                        c99::opt::optimize(&mut program).unwrap();
                    }
                    let value = program.functions[0]
                        .instructions
                        .iter()
                        .find_map(|i| {
                            if let Inst::Address {
                                address: Address::Value(value),
                                ..
                            } = i
                            {
                                Some(*value)
                            } else {
                                None
                            }
                        })
                        .unwrap();
                    let mut assembly = c99::backend::emit(&program).unwrap();
                    assembly.push_str(&format!("\n.export alias_value\nalias_value = {name}__value{value}\n.segment \"BSS\"\n.res 8\n"));
                    let mut native = Native::assembly(program, assembly, "");
                    let at = usize::from(native.symbols["alias_value"]);
                    for input in samples(width, 64) {
                        native.cpu.memory[at - 1..at + usize::from(width) + 1].fill(0xa5);
                        let mut storage = vec![0xa5; usize::from(width) + 2];
                        storage[1..1 + usize::from(width)]
                            .copy_from_slice(&input.to_le_bytes()[..usize::from(width)]);
                        let start = if delta < 0 { 0 } else { 2 };
                        let mut bytes = [0; 4];
                        bytes[..usize::from(width)]
                            .copy_from_slice(&storage[start..start + usize::from(width)]);
                        let expected = rotate(u32::from_le_bytes(bytes), width, left) ^ 0x5a;
                        assert_eq!(native.call(name,name,&[input]),expected,"width={width}, delta={delta}, left={left}, opt={optimized}, input={input:08x}");
                        calls += 1;
                    }
                }
            }
        }
    }
    eprintln!("Shifted physical Rotate overlap: {calls} native calls");
}

#[test]
fn handwritten_rotate_and_fixed_global_gate_match_all_variants() {
    let mut report =
        String::from("kernel,variant,code_bytes,calls,min_cycles,mean_cycles,max_cycles\n");
    let mut inputs: Vec<_> = (0..=65535u32)
        .map(|value| (value << 16) | (value ^ 0xa55a))
        .collect();
    inputs.extend(samples(4, 256));
    for (name, source, hand, size, cycles) in [
        ("rotate32", ROTATE32, "hand_rotate32", 33, 52),
        ("rotate_global", GLOBAL, "hand_rotate_global", 23, 44),
    ] {
        let roots = [name.into()];
        for optimized in [false, true] {
            let mut native = Native::new(
                source,
                &roots,
                optimized,
                include_str!("fixtures/rotate_handwritten_6502.s"),
            );
            let mut baseline = std::env::var_os("EIGHTBIT_ROTATE_BASELINE_COMPILER").map(|path| {
                let source_path = native.directory.join("baseline.c");
                let assembly = native.directory.join("baseline.s");
                fs::write(&source_path, source).unwrap();
                let mut command = Command::new(path);
                command.args(["--whole-program", "--entry", name]);
                if !optimized {
                    command.arg("--no-opt");
                }
                execute(command.arg(source_path).arg(&assembly));
                let mut assembly = fs::read_to_string(assembly).unwrap();
                if name == "rotate_global" {
                    assembly.push_str(
                        "\n.export test_global_pattern\ntest_global_pattern = __eb_obj_pattern\n",
                    );
                }
                Native::assembly(
                    c99::compile(source, &[], &roots, optimized).unwrap(),
                    assembly,
                    "",
                )
            });
            for variant in ["current", "handwritten", "baseline"] {
                if variant == "baseline" && baseline.is_none() {
                    continue;
                }
                let mut min = u64::MAX;
                let mut max = 0;
                let mut total = 0;
                for &input in &inputs {
                    let machine = if variant == "baseline" {
                        baseline.as_mut().unwrap()
                    } else {
                        &mut native
                    };
                    let target = if variant == "handwritten" { hand } else { name };
                    if name == "rotate_global" {
                        let at = usize::from(machine.symbols["test_global_pattern"]);
                        machine.cpu.memory[at..at + 4].copy_from_slice(&input.to_le_bytes());
                        assert_eq!(machine.call(target, name, &[]), input >> 31);
                        assert_eq!(
                            &machine.cpu.memory[at..at + 4],
                            rotate(input, 4, 1).to_le_bytes()
                        );
                    } else {
                        assert_eq!(machine.call(target, name, &[input]), rotate(input, 4, 1));
                        let at = usize::from(machine.symbols["rotate32__arg0"]);
                        assert_eq!(&machine.cpu.memory[at..at + 4], input.to_le_bytes());
                    }
                    let measured = machine.cpu.last_cycles();
                    min = min.min(measured);
                    max = max.max(measured);
                    total += measured;
                    if variant == "handwritten" {
                        assert_eq!(measured, cycles);
                    }
                }
                let code = if variant == "baseline" {
                    baseline.as_ref().unwrap().code
                } else if variant == "handwritten" {
                    let measured =
                        usize::from(native.symbols[&format!("{hand}_end")] - native.symbols[hand]);
                    assert_eq!(measured, size);
                    measured
                } else {
                    native.code
                };
                if name == "rotate_global" && optimized && variant == "current" {
                    assert!(
                        code <= size && max <= cycles,
                        "optimized rotate_global used {code} bytes and {max} cycles, hand routine uses {size} bytes and {cycles} cycles"
                    );
                }
                report.push_str(&format!(
                    "{name},{variant}_opt{},{code},{},{min},{},{max}\n",
                    u8::from(optimized),
                    inputs.len(),
                    total / inputs.len() as u64
                ));
            }
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/rotate-costs.csv");
    fs::write(&path, &report).unwrap();
    eprintln!("{report}Costs: {}", path.display());
}

#[test]
fn rotate_join_uses_carry_only_when_both_incoming_paths_preserve_it() {
    // The two possible old values have opposite top bits. On one path a
    // volatile shift can replace carry with the *other* bit at the join.
    for clobber in [false, true] {
        let shift = if clobber {
            "phase = (uint8_t)(phase << 1);"
        } else {
            ""
        };
        for predicate in ["==", "!="] {
            let source = format!(
                r#"
#include <cc8b.h>
uint32_t patterns[2];
volatile uint8_t phase;
uint8_t selected(uint8_t choice) {{
    uint32_t old;
    if (choice == 0u) {{
        old = patterns[0];
        patterns[0] = (old << 1) | (old >> 31);
    }} else {{
        old = patterns[1];
        patterns[1] = (old << 1) | (old >> 31);
        {shift}
    }}
    if ((old >> 31) {predicate} 0u) return 0x37u;
    return 0x89u;
}}
"#
            );
            let program = c99::compile(&source, &[], &["selected".into()], true).unwrap();
            let assembly = c99::backend::emit(&program).unwrap();
            let body = assembly.split_once("__eb_fn_selected:").unwrap().1;
            let carry_branches = body
                .lines()
                .map(str::trim)
                .filter(|line| line.starts_with("bcc ") || line.starts_with("bcs "))
                .count();
            if !clobber {
                assert_eq!(body.matches("rol __eb_obj_patterns+").count(), 8, "{body}");
                assert_eq!(carry_branches, 1, "{body}");
                assert!(!body.contains("rol a"), "{body}");
            } else {
                assert!(body.contains("sta __eb_obj_phase"), "{body}");
                assert_eq!(carry_branches, 0, "{body}");
            }
            let mut native = Native::assembly(program, assembly, "");
            let base = usize::from(native.symbols["patterns"]);
            let phase = clobber.then(|| usize::from(native.symbols["phase"]));
            for half in 0..=65535u32 {
                let value = (half << 16) | (half ^ 0xa55a);
                for choice in [0usize, 1] {
                    let mut words = [value, !value];
                    for (bytes, word) in native.cpu.memory[base..base + 8]
                        .chunks_exact_mut(4)
                        .zip(words)
                    {
                        bytes.copy_from_slice(&word.to_le_bytes());
                    }
                    let bit = words[choice] >> 31;
                    let other = ((1 - bit) << 7) as u8 | 0x35;
                    if let Some(at) = phase {
                        native.cpu.memory[at] = other;
                    }
                    let result = native.call("selected", "selected", &[choice as u32]);
                    let taken = (bit == 0) == (predicate == "==");
                    assert_eq!(result, if taken { 0x37 } else { 0x89 });
                    words[choice] = words[choice].rotate_left(1);
                    for (bytes, word) in
                        native.cpu.memory[base..base + 8].chunks_exact(4).zip(words)
                    {
                        assert_eq!(bytes, word.to_le_bytes());
                    }
                    if let Some(at) = phase {
                        assert_eq!(native.cpu.memory[at], other << choice);
                    }
                }
            }
        }
    }
}

#[test]
fn mutable_sources_intermediates_counts_and_joins_are_versioned() {
    let word = ValueType::WORD;
    let byte = ValueType::BYTE;
    let mut calls = 0;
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
            Inst::Const { dst: 5, value: 1 },
            Inst::Const { dst: 6, value: 15 },
            Inst::Const {
                dst: 7,
                value: 0x8000,
            },
            Inst::Const { dst: 8, value: 2 },
        ];
        if variant == 3 {
            instructions.extend([
                Inst::Address {
                    dst: 9,
                    address: Address::Local(1),
                },
                Inst::Load {
                    dst: 10,
                    address: 9,
                    volatile: false,
                },
                Inst::Branch {
                    condition: 10,
                    yes: 100,
                    no: 101,
                },
                Inst::Label(100),
                Inst::Binary {
                    dst: 2,
                    op: Binary::Shl,
                    lhs: 1,
                    rhs: 5,
                },
                Inst::Jump(102),
                Inst::Label(101),
                Inst::Binary {
                    dst: 2,
                    op: Binary::Shl,
                    lhs: 1,
                    rhs: 8,
                },
                Inst::Label(102),
            ]);
        } else {
            instructions.push(Inst::Binary {
                dst: 2,
                op: Binary::Shl,
                lhs: 1,
                rhs: 5,
            });
            match variant {
                0 => instructions.push(Inst::Binary {
                    dst: 1,
                    op: Binary::Xor,
                    lhs: 1,
                    rhs: 7,
                }),
                1 => instructions.push(Inst::Const {
                    dst: 2,
                    value: 0x1234,
                }),
                2 => instructions.push(Inst::Const { dst: 5, value: 15 }),
                _ => unreachable!(),
            }
        }
        instructions.extend([
            Inst::Binary {
                dst: 3,
                op: Binary::Shr,
                lhs: 1,
                rhs: if variant == 2 { 5 } else { 6 },
            },
            Inst::Binary {
                dst: 4,
                op: Binary::Or,
                lhs: 2,
                rhs: 3,
            },
            Inst::Return(Some(4)),
        ]);
        let function = Function {
            name: "entry".into(),
            params: vec![0, 1],
            return_type: Some(word),
            locals: vec![local("input", 2), local("choose_left", 1)],
            values: vec![
                word, word, word, word, word, word, word, word, word, word, byte,
            ],
            instructions,
        };
        for optimized in [false, true] {
            let program = Program {
                objects: vec![],
                functions: vec![function.clone()],
                roots: vec!["entry".into()],
            };
            let mut native = from_ir(program, optimized, "");
            for x in 0..=65535u32 {
                for choose in if variant == 3 { vec![0, 1] } else { vec![1] } {
                    let expected = match variant {
                        0 => ((x << 1) | ((x ^ 0x8000) >> 15)) & 65535,
                        1 => 0x1234 | (x >> 15),
                        2 => rotate(x, 2, 1),
                        3 => ((x << if choose != 0 { 1 } else { 2 }) | (x >> 15)) & 65535,
                        _ => unreachable!(),
                    };
                    assert_eq!(
                        native.call("entry", "entry", &[x, choose]),
                        expected,
                        "variant={variant}, opt={optimized}, x={x:04x}, choose={choose}"
                    );
                    calls += 1;
                }
            }
        }
    }
    eprintln!("Mutable rotate snapshots/counts/joins: {calls} native calls");
}

#[test]
fn global_derived_flat_ir_address_outside_object_does_not_imply_disjointness() {
    // Deliberately flat-address IR, not defined C object indexing: a small
    // global plus a computed addend points into a pinned activation value.
    // The emitted address and expected byte snapshot are checked independently.
    let ty = ValueType {
        size: 4,
        signed: false,
    };
    let word = ValueType::WORD;
    let mut calls = 0;
    for delta in [-1i8, 1] {
        for left in [1, 7, 8, 9, 31] {
            for optimized in [false, true] {
                let mut offset = 0u32;
                let mut native = None;
                for pass in 0..2 {
                    let function = Function {
                        name: "entry".into(),
                        params: vec![0],
                        return_type: Some(ty),
                        locals: vec![local("input", 4)],
                        values: vec![ty, ty, word, word, word, word, word, ty, ty, ty, ty],
                        instructions: vec![
                            Inst::Address {
                                dst: 2,
                                address: Address::Local(0),
                            },
                            Inst::Load {
                                dst: 0,
                                address: 2,
                                volatile: false,
                            },
                            Inst::Address {
                                dst: 3,
                                address: Address::Value(0),
                            },
                            Inst::Address {
                                dst: 4,
                                address: Address::Global("small".into()),
                            },
                            Inst::Const {
                                dst: 5,
                                value: offset,
                            },
                            Inst::Binary {
                                dst: 6,
                                op: Binary::Add,
                                lhs: 4,
                                rhs: 5,
                            },
                            Inst::Load {
                                dst: 1,
                                address: 6,
                                volatile: false,
                            },
                            Inst::Rotate {
                                dst: 0,
                                src: 1,
                                left,
                            },
                            Inst::Const {
                                dst: 7,
                                value: 0x5a,
                            },
                            Inst::Binary {
                                dst: 8,
                                op: Binary::Xor,
                                lhs: 0,
                                rhs: 7,
                            },
                            Inst::Cast {
                                dst: 9,
                                src: 3,
                                boolean: false,
                            },
                            Inst::Binary {
                                dst: 10,
                                op: Binary::Xor,
                                lhs: 8,
                                rhs: 9,
                            },
                            Inst::Return(Some(10)),
                        ],
                    };
                    let mut program = Program {
                        objects: vec![Object {
                            placement: Default::default(),
                            name: "small".into(),
                            data: vec![0],
                            relocations: vec![],
                            read_only: false,
                            alignment: 1,
                        }],
                        functions: vec![function],
                        roots: vec!["entry".into()],
                    };
                    c99::verify::verify(&program).unwrap();
                    if optimized {
                        c99::opt::optimize(&mut program).unwrap();
                    }
                    let value = program.functions[0]
                        .instructions
                        .iter()
                        .find_map(|i| {
                            if let Inst::Address {
                                address: Address::Value(value),
                                ..
                            } = i
                            {
                                Some(*value)
                            } else {
                                None
                            }
                        })
                        .unwrap();
                    let mut assembly = c99::backend::emit(&program).unwrap();
                    assembly.push_str(&format!("\n.export alias_value, small_address\nalias_value = entry__value{value}\nsmall_address = __eb_obj_small\n.segment \"BSS\"\n.res 8\n"));
                    let machine = Native::assembly(program, assembly, "");
                    let at = machine.symbols["alias_value"];
                    let small = machine.symbols["small_address"];
                    let wanted = at.wrapping_add_signed(i16::from(delta));
                    if pass == 0 {
                        offset = u32::from(wanted.wrapping_sub(small));
                    } else {
                        assert_eq!(small.wrapping_add(offset as u16), wanted);
                        assert!(offset > 1);
                        native = Some(machine);
                    }
                }
                let mut native = native.unwrap();
                let at = usize::from(native.symbols["alias_value"]);
                for input in samples(4, 64) {
                    native.cpu.memory[at - 1..at + 5].fill(0xa5);
                    let mut storage = [0xa5; 6];
                    storage[1..5].copy_from_slice(&input.to_le_bytes());
                    let start = if delta < 0 { 0 } else { 2 };
                    let source = u32::from_le_bytes(storage[start..start + 4].try_into().unwrap());
                    assert_eq!(
                        native.call("entry", "entry", &[input]),
                        rotate(source, 4, left) ^ 0x5a ^ (at as u32),
                        "delta={delta}, left={left}, opt={optimized}, input={input:08x}"
                    );
                    calls += 1;
                }
            }
        }
    }
    eprintln!("Out-of-object flat IR rotation aliases: {calls} native calls");
}

/// Direct IR deliberately covers overlapping flat object slices too. Ordinary
/// C cannot portably form every unaligned word alias represented here.
fn object_rotate(width: u8, left: u8, source: u32, target: u32, volatile: bool) -> Program {
    let scalar = ValueType {
        size: u16::from(width),
        signed: false,
    };
    Program {
        objects: vec![Object {
            placement: Default::default(),
            name: "buffer".into(),
            data: vec![0; 8],
            relocations: vec![],
            read_only: false,
            alignment: 1,
        }],
        roots: vec!["entry".into()],
        functions: vec![Function {
            name: "entry".into(),
            params: vec![],
            return_type: None,
            locals: vec![],
            values: vec![ValueType::WORD; 5]
                .into_iter()
                .chain([scalar, scalar])
                .collect(),
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Global("buffer".into()),
                },
                Inst::Const {
                    dst: 1,
                    value: source,
                },
                Inst::Binary {
                    dst: 2,
                    op: Binary::Add,
                    lhs: 0,
                    rhs: 1,
                },
                Inst::Const {
                    dst: 3,
                    value: target,
                },
                Inst::Binary {
                    dst: 4,
                    op: Binary::Add,
                    lhs: 0,
                    rhs: 3,
                },
                Inst::Load {
                    dst: 5,
                    address: 2,
                    volatile,
                },
                Inst::Rotate {
                    dst: 6,
                    src: 5,
                    left,
                },
                Inst::Store {
                    address: 4,
                    src: 6,
                    volatile,
                },
                Inst::Return(None),
            ],
        }],
    }
}

#[test]
fn rotate_into_objects_preserves_overlapping_snapshots_at_every_count() {
    let mut calls = 0;
    for width in [1, 2, 4] {
        for left in 1..width * 8 {
            for (source, target) in [(0, 0), (0, 1), (1, 0), (0, 4), (1, 3)] {
                for optimized in [false, true] {
                    let mut native = from_ir(
                        object_rotate(width, left, source, target, false),
                        optimized,
                        "\n.export test_buffer\ntest_buffer = __eb_obj_buffer\n",
                    );
                    let base = usize::from(native.symbols["test_buffer"]);
                    let values = if width == 1 {
                        (0..=255).collect()
                    } else if width == 2 && [1, 15].contains(&left) {
                        (0..=65535).collect()
                    } else {
                        samples(width, 512)
                    };
                    for input in values {
                        let mut expected = [0xa5, 0x5a, 0x81, 0x7e, 0x33, 0xcc, 0x12, 0xef];
                        expected[source as usize..source as usize + width as usize]
                            .copy_from_slice(&input.to_le_bytes()[..width as usize]);
                        native.cpu.memory[base..base + 8].copy_from_slice(&expected);
                        expected[target as usize..target as usize + width as usize]
                            .copy_from_slice(
                                &rotate(input, width, left).to_le_bytes()[..width as usize],
                            );
                        native.cpu.call(native.symbols["entry"], &[]).unwrap();
                        assert_eq!(&native.cpu.memory[base..base + 8], expected,
                            "width={width} left={left} src={source} dst={target} opt={optimized} x={input:08x}");
                        calls += 1;
                    }
                }
            }
        }
    }
    eprintln!("Rotate into bounded/overlapping objects: {calls} native calls");
}

#[test]
fn rotate_store_volatile_accesses_stay_exactly_one_read_and_write_per_byte() {
    for width in [1, 2, 4] {
        for left in [1, width * 8 - 1] {
            for optimized in [false, true] {
                let mut native = from_ir(
                    object_rotate(width, left, 0, 0, true),
                    optimized,
                    "\n.export test_buffer\ntest_buffer = __eb_obj_buffer\n",
                );
                let base = native.symbols["test_buffer"];
                native.cpu.trace_user_memory(true);
                for input in samples(width, 128) {
                    native.cpu.memory[usize::from(base)..usize::from(base) + usize::from(width)]
                        .copy_from_slice(&input.to_le_bytes()[..usize::from(width)]);
                    native.cpu.call(native.symbols["entry"], &[]).unwrap();
                    let trace: Vec<_> = native
                        .cpu
                        .memory_accesses()
                        .iter()
                        .filter(|access| {
                            let address = match access {
                                MemoryAccess::Read { address, .. }
                                | MemoryAccess::Write { address, .. } => *address,
                            };
                            address >= base && address < base + u16::from(width)
                        })
                        .cloned()
                        .collect();
                    let mut expected = Vec::new();
                    for byte in 0..width {
                        expected.push(MemoryAccess::Read {
                            address: base + u16::from(byte),
                            value: (input >> (8 * byte)) as u8,
                        });
                    }
                    let output = rotate(input, width, left);
                    for byte in 0..width {
                        expected.push(MemoryAccess::Write {
                            address: base + u16::from(byte),
                            value: (output >> (8 * byte)) as u8,
                        });
                    }
                    assert_eq!(trace, expected);
                }
            }
        }
    }
}

#[test]
fn inplace_object_rotate_matches_handwritten_size_and_cycles() {
    let hand = "\n.export test_buffer, hand_store, hand_store_end\ntest_buffer = __eb_obj_buffer\nhand_store:\nlda __eb_obj_buffer+3\nasl a\nrol __eb_obj_buffer\nrol __eb_obj_buffer+1\nrol __eb_obj_buffer+2\nrol __eb_obj_buffer+3\nrts\nhand_store_end:\n";
    for optimized in [false, true] {
        let mut native = from_ir(object_rotate(4, 1, 0, 0, false), optimized, hand);
        assert_eq!(native.code, 17);
        assert_eq!(
            native.symbols["hand_store_end"] - native.symbols["hand_store"],
            17
        );
        let base = usize::from(native.symbols["test_buffer"]);
        for low in 0..=65535u32 {
            let input = low | ((low ^ 0xa55a) << 16);
            for entry in ["entry", "hand_store"] {
                native.cpu.memory[base..base + 4].copy_from_slice(&input.to_le_bytes());
                native.cpu.call(native.symbols[entry], &[]).unwrap();
                assert_eq!(
                    &native.cpu.memory[base..base + 4],
                    input.rotate_left(1).to_le_bytes()
                );
                assert_eq!(native.cpu.last_cycles(), 36);
            }
        }
    }
}
