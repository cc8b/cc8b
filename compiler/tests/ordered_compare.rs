//! Ordered/equality comparisons checked against integer ordering, strict host C,
//! guarded native execution, exact effects, and independent same-ABI 6502.
mod support;
use eightbit_c::c99::{self, ir::Program};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
const BASE: usize = 0x8000;
const EXTENT: usize = 8;
const VALUE: &str =
    "return (uint8_t)((a==b)|((a!=b)<<1)|((a<b)<<2)|((a<=b)<<3)|((a>b)<<4)|((a>=b)<<5));";
const BRANCH: &str = "uint8_t r=0u;if(a==b)r|=1u;if(a!=b)r|=2u;if(a<b)r|=4u;if(a<=b)r|=8u;if(a>b)r|=16u;if(a>=b)r|=32u;return r;";
fn names() -> Vec<String> {
    let mut names = Vec::new();
    for width in [8, 16, 32] {
        for sign in ["u", "i"] {
            for form in ["value", "branch"] {
                names.push(format!("{sign}{width}_{form}"));
            }
        }
    }
    names.extend(["volatile8", "volatile16", "volatile_branch"].map(str::to_owned));
    names
}
fn source() -> String {
    let mut source = String::from("#include <stdint.h>\n");
    for width in [8, 16, 32] {
        for sign in ["u", "i"] {
            let ty = format!("{}int{width}_t", if sign == "u" { "u" } else { "" });
            for (form, body) in [("value", VALUE), ("branch", BRANCH)] {
                source.push_str(&format!(
                    "uint8_t {sign}{width}_{form}({ty} a,{ty} b){{{body}}}\n"
                ));
            }
        }
    }
    source.push_str("static uint8_t next(volatile uint8_t *p){uint8_t value=*p;*p=(uint8_t)(value+1u);return value;}\n");
    source.push_str(&format!(
        "uint8_t volatile8(volatile uint8_t *p){{uint8_t a,b;a=next(p);b=next(p+1);{VALUE}}}\n"
    ));
    source.push_str(&format!("uint8_t volatile16(volatile uint16_t *p){{int16_t a,b;a=(int16_t)p[0];b=(int16_t)p[1];{VALUE}}}\n"));
    source.push_str("uint8_t volatile_branch(volatile uint8_t *p){uint8_t a,b;a=next(p);b=next(p+1);if(a<b)return next(p+2);return next(p+3);}\n");
    source
}
#[derive(Clone, Copy, Debug)]
struct Case {
    op: u8,
    a: u32,
    b: u32,
    data: [u8; EXTENT],
}
fn cases() -> Vec<Case> {
    let mut all = Vec::new();
    let mut add = |base: u8, a: u32, b: u32| {
        for op in base..base + 4 {
            all.push(Case {
                op,
                a,
                b,
                data: [0xa5, 0x5a, 0x80, 0x7f, 0, 1, 255, 0x33],
            });
        }
    };
    for a in 0..=255 {
        for b in 0..=255 {
            add(0, a, b);
        }
    }
    for a in 0..=65535 {
        for b in [0, 1, 255, 256, 0x7fff, 0x8000, 0xff00, 0xfffe, 0xffff] {
            add(4, a, b);
        }
    }
    let bounds = [
        0, 1, 0x7f, 0x80, 0xff, 0x100, 0xffff, 0x10000, 0x7fffff, 0x800000, 0xffffff, 0x1000000,
        0x7fffffff, 0x80000000, 0x80000001, 0xffff0000, 0xfffffffe, 0xffffffff,
    ];
    for a in bounds {
        for b in bounds {
            add(8, a, b);
        }
    }
    for low in 0..=65535 {
        add(8, 0x7fff0000 | low, 0x80000000 | (low ^ 0xffff));
        add(8, 0xabcd0000 | low, 0xabcd8000);
        add(8, (low << 16) | 0xffff, low << 16);
    }
    for op in 12..=14 {
        for a in 0..=255u8 {
            all.push(Case {
                op,
                a: 0,
                b: 0,
                data: [a, 255 - a, a ^ 0xa5, a.wrapping_add(1), 0x5a, 0x80, 0x7f, 0],
            });
        }
    }
    all
}
fn mask(a: i64, b: i64) -> u32 {
    u32::from(a == b)
        | (u32::from(a != b) << 1)
        | (u32::from(a < b) << 2)
        | (u32::from(a <= b) << 3)
        | (u32::from(a > b) << 4)
        | (u32::from(a >= b) << 5)
}
fn expected(case: Case) -> (u32, [u8; EXTENT], Vec<MemoryAccess>) {
    let mut data = case.data;
    let mut trace = Vec::new();
    let value = if case.op < 12 {
        let signed = case.op % 4 >= 2;
        let convert = |value: u32| -> i64 {
            match (case.op / 4, signed) {
                (0, false) => i64::from(value as u8),
                (0, true) => i64::from(value as i8),
                (1, false) => i64::from(value as u16),
                (1, true) => i64::from(value as i16),
                (2, false) => i64::from(value),
                (2, true) => i64::from(value as i32),
                _ => unreachable!(),
            }
        };
        mask(convert(case.a), convert(case.b))
    } else if case.op == 13 {
        for (index, &value) in data[..4].iter().enumerate() {
            trace.push(MemoryAccess::Read {
                address: (BASE + index) as u16,
                value,
            });
        }
        mask(
            i64::from(i16::from_le_bytes([data[0], data[1]])),
            i64::from(i16::from_le_bytes([data[2], data[3]])),
        )
    } else {
        let a = data[0];
        let b = data[1];
        for index in [0, 1] {
            trace.push(MemoryAccess::Read {
                address: (BASE + index) as u16,
                value: data[index],
            });
            data[index] = data[index].wrapping_add(1);
            trace.push(MemoryAccess::Write {
                address: (BASE + index) as u16,
                value: data[index],
            });
        }
        if case.op == 12 {
            mask(i64::from(a), i64::from(b))
        } else {
            let index = if a < b { 2 } else { 3 };
            let value = data[index];
            trace.push(MemoryAccess::Read {
                address: (BASE + index) as u16,
                value,
            });
            data[index] = value.wrapping_add(1);
            trace.push(MemoryAccess::Write {
                address: (BASE + index) as u16,
                value: data[index],
            });
            u32::from(value)
        }
    };
    (value, data, trace)
}

#[test]
fn all_comparison_masks_match_independent_order_and_exact_volatile_effects() {
    let cases = cases();
    let source = source();
    let roots = names();
    for optimized in [false, true] {
        let mut native = Native::new(&source, &roots, optimized, "");
        for &case in &cases {
            let (result, data, trace) = expected(case);
            native.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&case.data);
            native.cpu.trace_user_memory(case.op >= 12);
            let args = if case.op < 12 {
                vec![case.a, case.b]
            } else {
                vec![BASE as u32]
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
            if case.op >= 12 {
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
            "Comparisons optimized={optimized}: {} cases; {}",
            cases.len(),
            native.directory.display()
        );
    }
}

#[test]
fn clang_gcc_o0_o1_masks_match_independent_numeric_oracle() {
    let directory = directory("host");
    let source_path = directory.join("host.c");
    let source = source();
    let roots = names();
    let mut dispatch = String::new();
    for (op, name) in roots.iter().enumerate() {
        let args = if op < 12 {
            "a,b"
        } else if op == 13 {
            "(volatile uint16_t *)data"
        } else {
            "data"
        };
        dispatch.push_str(&format!("case {op}u:result={name}({args});break;\n"));
    }
    fs::write(&source_path,format!(r#"{source}
#include <stdio.h>
#include <stdlib.h>
int main(void){{uint8_t input[17],out[9],result,i;uint8_t *data=malloc(8u);uint32_t a,b;if(data==NULL)return 3;while(fread(input,1u,17u,stdin)==17u){{a=(uint32_t)input[1]|((uint32_t)input[2]<<8)|((uint32_t)input[3]<<16)|((uint32_t)input[4]<<24);b=(uint32_t)input[5]|((uint32_t)input[6]<<8)|((uint32_t)input[7]<<16)|((uint32_t)input[8]<<24);for(i=0u;i<8u;++i){{data[i]=input[9u+i];}}switch(input[0]){{{dispatch}default:free(data);return 4;}}out[0]=result;for(i=0u;i<8u;++i){{out[1u+i]=data[i];}}if(fwrite(out,1u,9u,stdout)!=9u){{free(data);return 2;}}}}free(data);return ferror(stdin)!=0;}}
"#)).unwrap();
    let cases = cases();
    let mut input = Vec::new();
    let mut wanted = Vec::new();
    for &case in &cases {
        input.push(case.op);
        input.extend(case.a.to_le_bytes());
        input.extend(case.b.to_le_bytes());
        input.extend(case.data);
        let (result, data, _) = expected(case);
        wanted.push(result as u8);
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
                .chunks_exact(9)
                .zip(wanted.chunks_exact(9))
                .enumerate()
            {
                assert_eq!(a, b, "{name}, {:?}", cases[index]);
            }
            fs::write(directory.join(format!("{name}.bin")), actual).unwrap();
        }
    }
    eprintln!(
        "Comparisons Clang/GCC -O0/-O1: {} cases each; {}",
        cases.len(),
        directory.display()
    );
}

#[test]
fn less_than_kernels_match_same_abi_hand_costs_and_optional_c_baseline() {
    let mut report =
        String::from("kernel,variant,code_bytes,calls,min_cycles,mean_cycles,max_cycles\n");
    for (name, ty, hand, hand_size) in [
        ("less_u8", "uint8_t", "hand_less_u8", 15),
        ("less_i16", "int16_t", "hand_less_i16", 31),
    ] {
        let source = format!(
            "#include <stdint.h>\nuint8_t {name}({ty} a,{ty} b){{return (uint8_t)(a<b);}}\n"
        );
        let roots = [name.into()];
        let mut cases = Vec::new();
        if name == "less_u8" {
            for a in 0..=255u32 {
                for b in 0..=255u32 {
                    cases.push((a, b));
                }
            }
        } else {
            for a in 0..=65535 {
                for b in [0, 0x7fff, 0x8000, 0xffff] {
                    cases.push((a, b));
                }
            }
        }
        for optimized in [false, true] {
            let mut native = Native::new(
                &source,
                &roots,
                optimized,
                include_str!("fixtures/ordered_compare_handwritten_6502.s"),
            );
            let mut baseline = std::env::var_os("EIGHTBIT_COMPARE_BASELINE_COMPILER").map(|path| {
                let source_path = native.directory.join("baseline.c");
                let assembly = native.directory.join("baseline.s");
                fs::write(&source_path, &source).unwrap();
                let mut command = Command::new(path);
                command.args(["--whole-program", "--entry", name]);
                if !optimized {
                    command.arg("--no-opt");
                }
                execute(command.arg(source_path).arg(&assembly));
                Native::assembly(
                    c99::compile(&source, &[], &roots, optimized).unwrap(),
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
                for &(a, b) in &cases {
                    let expected = if name == "less_u8" {
                        a < b
                    } else {
                        (a as i16) < (b as i16)
                    };
                    let machine = if variant == "baseline" {
                        baseline.as_mut().unwrap()
                    } else {
                        &mut native
                    };
                    let target = if variant == "handwritten" { hand } else { name };
                    assert_eq!(
                        machine.call(target, name, &[a, b]),
                        u32::from(expected),
                        "{name}, {variant}, opt={optimized}, {a:04x},{b:04x}"
                    );
                    let width = if name == "less_u8" { 1 } else { 2 };
                    for (index, value) in [a, b].into_iter().enumerate() {
                        let at = usize::from(machine.symbols[&format!("{name}__arg{index}")]);
                        assert_eq!(
                            &machine.cpu.memory[at..at + width],
                            &value.to_le_bytes()[..width]
                        );
                    }
                    let cycles = machine.cpu.last_cycles();
                    minimum = minimum.min(cycles);
                    maximum = maximum.max(cycles);
                    total += cycles;
                    if variant == "handwritten" {
                        assert_eq!(
                            cycles,
                            if name == "less_u8" {
                                24
                            } else if (a >> 8) == (b >> 8) {
                                44
                            } else {
                                37
                            }
                        );
                    }
                }
                let code = if variant == "baseline" {
                    baseline.as_ref().unwrap().code
                } else if variant == "handwritten" {
                    let size =
                        usize::from(native.symbols[&format!("{hand}_end")] - native.symbols[hand]);
                    assert_eq!(size, hand_size);
                    size
                } else {
                    native.code
                };
                report.push_str(&format!(
                    "{name},{variant}_opt{},{code},{},{minimum},{},{maximum}\n",
                    u8::from(optimized),
                    cases.len(),
                    total / cases.len() as u64
                ));
            }
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/ordered-compare-costs.csv");
    fs::write(&path, &report).unwrap();
    eprintln!("{report}Costs: {}", path.display());
}
fn directory(kind: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "ordered-compare-{}-{}-{kind}",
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
