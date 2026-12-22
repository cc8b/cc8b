//! Return-object storage checked against independent field arithmetic, strict
//! host C, guarded raw/optimized 6502, and handwritten kernels with the same ABI.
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
// Synthetic two-lane operations. The first tests independent byte overflow.
// The second uses different shift counts and biases for the two fields.
const LANES: &str = r#"
#include <stdint.h>
typedef struct { uint8_t first, second; } lanes_t;
lanes_t add_lanes(lanes_t a, lanes_t b) { lanes_t out; out.first=(uint8_t)(a.first+b.first); out.second=(uint8_t)(a.second+b.second); return out; }
lanes_t quantize_lanes(lanes_t a) { lanes_t out; out.first=(uint8_t)((a.first>>2)+0x40u); out.second=(uint8_t)((a.second>>4)+0x80u); return out; }
"#;
const SOURCE: &str = r#"
#include <stdint.h>
typedef struct {uint8_t x,y;} pair_t;
typedef struct {uint8_t x,y,z;} triple_t;
typedef struct {uint8_t x,y,z,w;} quad_t;
typedef struct {uint8_t x,y,z,w,v;} five_t;
typedef struct {volatile uint8_t x;uint8_t y;} marked_t;
uint16_t barrier(uint16_t x,uint8_t n){if(n>127u)return (uint16_t)(x+0x1234u);return (uint16_t)(x^0x55aau);}
void observe_pair(pair_t *a,uint8_t *p,uint8_t n){if(n&1u)*p=a->x;else *p=a->y;}
pair_t local_pair(pair_t a,uint8_t n,uint8_t *p){pair_t out;(void)p;out.x=(uint8_t)(a.x+n);out.y=(uint8_t)(a.y^n);return out;}
pair_t parameter_pair(pair_t a,uint8_t n,uint8_t *p){(void)p;a.x=(uint8_t)(a.x+n);return a;}
pair_t early_pair(pair_t a,uint8_t n,uint8_t *p){pair_t out;(void)p;if(n&1u)return a;out.x=(uint8_t)(a.x+n);out.y=(uint8_t)(a.y^n);return out;}
pair_t multiple_pair(pair_t a,uint8_t n,uint8_t *p){pair_t one,two;(void)p;one.x=(uint8_t)(a.x+1u);one.y=a.y;two.x=a.x;two.y=(uint8_t)(a.y+1u);if(n&1u)return one;return two;}
pair_t volatile_pair(pair_t a,uint8_t n,uint8_t *p){volatile pair_t out;(void)p;out.x=(uint8_t)(a.x+n);out.y=(uint8_t)(a.y^n);return out;}
pair_t escaped_pair(pair_t a,uint8_t n,uint8_t *p){pair_t out;out.x=(uint8_t)(a.x+n);out.y=(uint8_t)(a.y^n);observe_pair(&out,p,n);return out;}
pair_t alias_pair(pair_t a,uint8_t n,uint8_t *p){pair_t out;uint8_t *alias;(void)p;out=a;alias=&out.x;*alias=(uint8_t)(*alias+n);return out;}
pair_t called_pair(pair_t a,uint8_t n,uint8_t *p){pair_t out;out=a;if(n!=0u)out.x=(uint8_t)barrier(out.y,n);out.y^=p[0];return out;}
pair_t loop_pair(pair_t a,uint8_t n,uint8_t *p){pair_t out;(void)p;out=a;while(n!=0u){++out.x;out.y=(uint8_t)(out.y+out.x);--n;}return out;}
uint16_t scalar_word(pair_t a,uint8_t n,uint8_t *p){uint16_t out;(void)p;out=(uint16_t)((uint16_t)a.x|((uint16_t)a.y<<8));if(n&1u)out=(uint16_t)(out+0x101u);return out;}
triple_t local_triple(pair_t a,uint8_t n,uint8_t *p){triple_t out;(void)p;out.x=(uint8_t)(a.x+n);out.y=(uint8_t)(a.y^n);out.z=(uint8_t)(a.x+a.y+n);return out;}
quad_t local_quad(pair_t a,uint8_t n,uint8_t *p){quad_t out;(void)p;out.x=(uint8_t)(a.x+n);out.y=(uint8_t)(a.y^n);out.z=(uint8_t)(a.x+a.y+n);out.w=(uint8_t)(n^0xa5u);return out;}
five_t local_five(pair_t a,uint8_t n,uint8_t *p){five_t out;(void)p;out.x=(uint8_t)(a.x+n);out.y=(uint8_t)(a.y^n);out.z=(uint8_t)(a.x+a.y+n);out.w=(uint8_t)(n^0xa5u);out.v=(uint8_t)(a.x^a.y);return out;}
marked_t marked_pair(pair_t a,uint8_t n,uint8_t *p){marked_t out;(void)p;out.x=(uint8_t)(a.x+n);out.y=(uint8_t)(a.y^n);return out;}
pair_t snapshot_early(pair_t a,uint8_t n,uint8_t *p){pair_t out;(void)p;out=a;if(n&1u){pair_t copy;copy=out;++out.x;return copy;}++out.y;return out;}
pair_t live_call(pair_t a,uint8_t n,uint8_t *p){pair_t out;uint16_t t;out=a;t=barrier(a.x,n);out.x=(uint8_t)(out.x+t);out.y^=(uint8_t)(t>>8);p[0]^=out.x;return out;}
uint8_t byte_return(pair_t a,uint8_t n,uint8_t *p){uint8_t out;(void)p;out=a.x;out=(uint8_t)(out+n);return out;}
pair_t address_identity(pair_t a,uint8_t n,uint8_t *p){pair_t out,other;(void)p;out=a;other=a;if(&out==&other)out.x^=0xffu;out.y=(uint8_t)(out.y+n);return out;}
uint16_t volatile_word(pair_t a,uint8_t n,uint8_t *p){volatile uint16_t out;(void)p;out=(uint16_t)((uint16_t)(a.x^n)|((uint16_t)a.y<<8));return out;}
uint8_t partial_return(pair_t a,uint8_t n,uint8_t *p){pair_t out;(void)p;out.x=(uint8_t)(a.x+n);out.y=a.y;return out.x;}
"#;
const NAMES: [&str; 20] = [
    "local_pair",
    "parameter_pair",
    "early_pair",
    "multiple_pair",
    "volatile_pair",
    "escaped_pair",
    "alias_pair",
    "called_pair",
    "loop_pair",
    "scalar_word",
    "local_triple",
    "local_quad",
    "local_five",
    "marked_pair",
    "snapshot_early",
    "live_call",
    "byte_return",
    "address_identity",
    "volatile_word",
    "partial_return",
];
fn directory(kind: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "return-storage-{}-{}-{kind}",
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
    locals: HashMap<(String, String), u16>,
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
        let mut local_labels = Vec::new();
        for f in &program.functions {
            for (index, local) in f.locals.iter().enumerate() {
                let label = format!("test_{}_local{index}", f.name);
                assembly.push_str(&format!(
                    "\n.export {label}\n{label} = {}__local{index}\n",
                    f.name
                ));
                local_labels.push(((f.name.clone(), local.name.clone()), label));
            }
        }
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
        let locals = local_labels
            .into_iter()
            .map(|(key, label)| (key, symbols[&label]))
            .collect();
        Self {
            cpu,
            symbols,
            abi,
            directory,
            code,
            locals,
        }
    }
    fn call(&mut self, target: &str, name: &str, args: &[u32]) -> Vec<u8> {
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
        self.cpu.memory[at..at + abi.result].to_vec()
    }
}

#[derive(Clone, Copy, Debug)]
struct Case {
    op: usize,
    input: u16,
    n: u8,
    data: [u8; EXTENT],
}
fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    let mut seed = 0x1234abcdu32;
    for op in 0..NAMES.len() {
        for input in [0, 1, 0xff, 0x100, 0x7fff, 0x8000, 0xff00, 0xffff, 0x5aa5] {
            for n in [0, 1, 2, 3, 7, 16, 127, 128, 255] {
                cases.push(Case {
                    op,
                    input,
                    n,
                    data: [n, 0xa5, 0x5a, 0x80, 0x7f, 0, 1, 255],
                });
            }
        }
        for _ in 0..256 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            cases.push(Case {
                op,
                input: seed as u16,
                n: (seed >> 24) as u8,
                data: [(seed >> 16) as u8, 0x5a, 0xa5, 0xff, 0, 0x80, 1, 0x7f],
            });
        }
    }
    cases
}
fn expected(case: Case) -> (Vec<u8>, [u8; EXTENT]) {
    let [x, y] = case.input.to_le_bytes();
    let n = case.n;
    let mut data = case.data;
    let normal = vec![x.wrapping_add(n), y ^ n];
    let barrier = |value: u8| {
        if n > 127 {
            u16::from(value) + 0x1234
        } else {
            u16::from(value) ^ 0x55aa
        }
    };
    let result = match case.op {
        0 | 4 | 13 => normal,
        1 | 6 => vec![x.wrapping_add(n), y],
        2 => {
            if n & 1 != 0 {
                vec![x, y]
            } else {
                normal
            }
        }
        3 => {
            if n & 1 != 0 {
                vec![x.wrapping_add(1), y]
            } else {
                vec![x, y.wrapping_add(1)]
            }
        }
        5 => {
            data[0] = normal[usize::from(n & 1 == 0)];
            normal
        }
        7 => vec![if n != 0 { barrier(y) as u8 } else { x }, y ^ data[0]],
        8 => {
            let mut a = x;
            let mut b = y;
            for _ in 0..n {
                a = a.wrapping_add(1);
                b = b.wrapping_add(a);
            }
            vec![a, b]
        }
        9 => case
            .input
            .wrapping_add(if n & 1 != 0 { 0x101 } else { 0 })
            .to_le_bytes()
            .to_vec(),
        10..=12 => {
            let mut result = normal;
            result.push(x.wrapping_add(y).wrapping_add(n));
            if case.op >= 11 {
                result.push(n ^ 0xa5);
            }
            if case.op == 12 {
                result.push(x ^ y);
            }
            result
        }
        14 => vec![x, if n & 1 != 0 { y } else { y.wrapping_add(1) }],
        15 => {
            let t = barrier(x);
            let a = x.wrapping_add(t as u8);
            data[0] ^= a;
            vec![a, y ^ (t >> 8) as u8]
        }
        16 | 19 => vec![x.wrapping_add(n)],
        17 => vec![x, y.wrapping_add(n)],
        18 => vec![x ^ n, y],
        _ => unreachable!(),
    };
    (result, data)
}
fn all_roots() -> Vec<String> {
    NAMES
        .iter()
        .map(|name| (*name).into())
        .chain(["barrier".into(), "observe_pair".into()])
        .collect()
}

#[test]
fn guarded_return_objects_match_independent_fields_in_both_modes() {
    let cases = cases();
    for optimized in [false, true] {
        let mut native = Native::new(SOURCE, &all_roots(), optimized, "");
        for &case in &cases {
            let (result, data) = expected(case);
            native.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&case.data);
            assert_eq!(
                native.call(
                    NAMES[case.op],
                    NAMES[case.op],
                    &[u32::from(case.input), u32::from(case.n), BASE as u32]
                ),
                result,
                "opt={optimized}, {case:?}"
            );
            assert_eq!(
                &native.cpu.memory[BASE..BASE + EXTENT],
                data,
                "opt={optimized}, {case:?}"
            );
        }
        // A five-byte local returned immediately can serve as its own result
        // once optimization eliminates the intermediate snapshot.
        assert_eq!(
            native.locals[&("local_five".into(), "out".into())]
                == native.symbols["local_five__result"],
            optimized
        );
        // The layout must not repurpose a parameter, volatile/escaped object, partial
        // object, or object returned by only some paths as the ABI result slot.
        for (name, local) in [
            ("parameter_pair", "a"),
            ("volatile_pair", "out"),
            ("marked_pair", "out"),
            ("volatile_word", "out"),
            ("escaped_pair", "out"),
            ("early_pair", "out"),
            ("multiple_pair", "one"),
            ("multiple_pair", "two"),
            ("snapshot_early", "out"),
            ("partial_return", "out"),
        ] {
            assert_ne!(
                native.locals[&(name.into(), local.into())],
                native.symbols[&format!("{name}__result")],
                "unsafe alias in {name}, opt={optimized}"
            );
        }
        eprintln!(
            "Return objects optimized={optimized}: {} cases; {}",
            cases.len(),
            native.directory.display()
        );
    }
}

#[test]
fn return_storage_respects_the_inline_copy_limit_and_volatile_aliases() {
    for width in [8, 9] {
        let source = format!(
            r#"
            #include <stdint.h>
            typedef struct {{ uint8_t bytes[{width}]; }} record;
            record plain(uint8_t seed) {{
                record out;
                uint8_t i;
                for (i=0; i<{width}u; ++i) out.bytes[i]=(uint8_t)(seed+i);
                return out;
            }}
            record observed(uint8_t seed) {{
                record out;
                uint8_t i;
                for (i=0; i<{width}u; ++i) out.bytes[i]=(uint8_t)(seed+i);
                *(volatile uint8_t *)&out.bytes[0]=(uint8_t)~seed;
                return out;
            }}
            "#
        );
        let mut native = Native::new(&source, &["plain".into(), "observed".into()], true, "");
        for name in ["plain", "observed"] {
            let local = native.locals[&(name.into(), "out".into())];
            let result = native.symbols[&format!("{name}__result")];
            assert_eq!(local == result, width == 8 && name == "plain");
            for seed in 0..=255u8 {
                let mut expected: Vec<_> = (0..width).map(|i| seed.wrapping_add(i)).collect();
                if name == "observed" {
                    expected[0] = !seed;
                }
                assert_eq!(native.call(name, name, &[u32::from(seed)]), expected);
            }
        }
    }
}

#[test]
fn volatile_return_local_accesses_remain_explicit_and_ordered() {
    for optimized in [false, true] {
        let mut native = Native::new(SOURCE, &all_roots(), optimized, "");
        native.cpu.trace_user_memory(true);
        for (op, size) in [(4, 2u16), (13, 2), (18, 2)] {
            let name = NAMES[op];
            let at = native.locals[&(name.into(), "out".into())];
            for input in [0, 1, 0xff, 0x100, 0x80ff, 0xffff] {
                let case = Case {
                    op,
                    input,
                    n: 0xa5,
                    data: [0x5a; EXTENT],
                };
                native.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&case.data);
                let expected = expected(case).0;
                assert_eq!(
                    native.call(name, name, &[u32::from(input), 0xa5, BASE as u32]),
                    expected
                );
                let actual: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|event| {
                        let address = match event {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => *address,
                        };
                        (at..at + size).contains(&address)
                    })
                    .collect();
                let mut wanted = Vec::new();
                for (index, &value) in expected.iter().enumerate() {
                    wanted.push(MemoryAccess::Write {
                        address: at + index as u16,
                        value,
                    });
                }
                for (index, &value) in expected.iter().enumerate() {
                    wanted.push(MemoryAccess::Read {
                        address: at + index as u16,
                        value,
                    });
                }
                assert_eq!(actual, wanted, "{name}, opt={optimized}, input={input:04x}");
            }
        }
    }
}

#[test]
fn clang_gcc_host_field_streams_match_independent_oracle() {
    let directory = directory("host");
    let source = directory.join("host.c");
    let mut dispatch = String::new();
    for (index, name) in NAMES.iter().enumerate() {
        let (ty, fields) = match index {
            9 | 18 => ("uint16_t", vec![]),
            16 | 19 => ("uint8_t", vec![]),
            10 => ("triple_t", vec!["x", "y", "z"]),
            11 => ("quad_t", vec!["x", "y", "z", "w"]),
            12 => ("five_t", vec!["x", "y", "z", "w", "v"]),
            13 => ("marked_t", vec!["x", "y"]),
            _ => ("pair_t", vec!["x", "y"]),
        };
        dispatch.push_str(&format!(
            "case {index}u:{{{ty} value={name}(a,input[3],data);"
        ));
        if fields.is_empty() {
            dispatch.push_str("out[0]=(uint8_t)value;");
            if ty == "uint16_t" {
                dispatch.push_str("out[1]=(uint8_t)(value>>8);");
            }
        }
        for (index, field) in fields.into_iter().enumerate() {
            dispatch.push_str(&format!("out[{index}]=value.{field};"));
        }
        dispatch.push_str("break;}\n");
    }
    fs::write(&source,format!(r#"{SOURCE}
#include <stdio.h>
int main(void){{uint8_t input[12],out[13],data[8],i;pair_t a;
while(fread(input,1u,12u,stdin)==12u){{a.x=input[1];a.y=input[2];for(i=0u;i<8u;++i){{data[i]=input[4u+i];}}for(i=0u;i<5u;++i){{out[i]=0xa5u;}}
switch(input[0]){{{dispatch}default:return 3;}}for(i=0u;i<8u;++i){{out[5u+i]=data[i];}}if(fwrite(out,1u,13u,stdout)!=13u)return 2;}}return ferror(stdin)!=0;}}
"#)).unwrap();
    let cases = cases();
    let mut input = Vec::new();
    let mut wanted = Vec::new();
    for &case in &cases {
        input.push(case.op as u8);
        input.extend(case.input.to_le_bytes());
        input.push(case.n);
        input.extend(case.data);
        let (result, data) = expected(case);
        wanted.extend(&result);
        wanted.extend(std::iter::repeat_n(0xa5, 5 - result.len()));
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
                    .arg(&source)
                    .arg("-o")
                    .arg(&binary),
            );
            let actual = execute(Command::new(binary).stdin(fs::File::open(&input_path).unwrap()));
            assert_eq!(actual.len(), wanted.len());
            for (index, (a, b)) in actual
                .chunks_exact(13)
                .zip(wanted.chunks_exact(13))
                .enumerate()
            {
                assert_eq!(a, b, "{name}, {:?}", cases[index]);
            }
            fs::write(directory.join(format!("{name}.bin")), actual).unwrap();
        }
    }
    eprintln!(
        "Return objects Clang/GCC -O0/-O1: {} cases each; {}",
        cases.len(),
        directory.display()
    );
}

fn kernel_cases(name: &str) -> Vec<(Vec<u32>, Vec<u8>)> {
    let mut cases = Vec::new();
    if name == "add_lanes" {
        for component in [0, 1] {
            for a in 0..=255u32 {
                for b in 0..=255u32 {
                    let (a, b) = if component == 0 {
                        (a | 0xf000, b | 0x3000)
                    } else {
                        (0xf0 | (a << 8), 0x30 | (b << 8))
                    };
                    let expected = vec![
                        (a as u8).wrapping_add(b as u8),
                        ((a >> 8) as u8).wrapping_add((b >> 8) as u8),
                    ];
                    cases.push((vec![a, b], expected));
                }
            }
        }
    } else {
        for a in 0..=65535u32 {
            cases.push((
                vec![a],
                vec![(a as u8) / 4 + 64, ((a >> 8) as u8) / 16 + 128],
            ));
        }
    }
    cases
}

#[test]
fn lane_kernels_host_match_exhaustive_independent_fields() {
    let directory = directory("kernel-host");
    let source = directory.join("host.c");
    fs::write(&source, format!(r#"{LANES}
#include <stdio.h>
int main(void){{uint8_t input[5],out[2];lanes_t a,b,value;
while(fread(input,1u,5u,stdin)==5u){{a.first=input[1];a.second=input[2];b.first=input[3];b.second=input[4];value=input[0]==0u?add_lanes(a,b):quantize_lanes(a);out[0]=value.first;out[1]=value.second;
if(fwrite(out,1u,2u,stdout)!=2u)return 2;}}return ferror(stdin)!=0;}}
"#)).unwrap();
    let mut input = Vec::new();
    let mut wanted = Vec::new();
    for (op, name) in ["add_lanes", "quantize_lanes"].into_iter().enumerate() {
        for (args, result) in kernel_cases(name) {
            input.push(op as u8);
            input.extend((args[0] as u16).to_le_bytes());
            input.extend((args.get(1).copied().unwrap_or(0) as u16).to_le_bytes());
            wanted.extend(result);
        }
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
                    .arg(&source)
                    .arg("-o")
                    .arg(&binary),
            );
            let actual = execute(Command::new(binary).stdin(fs::File::open(&input_path).unwrap()));
            assert_eq!(actual.len(), wanted.len());
            for (index, (a, b)) in actual
                .chunks_exact(2)
                .zip(wanted.chunks_exact(2))
                .enumerate()
            {
                assert_eq!(a, b, "{name}, kernel case {index}");
            }
            fs::write(directory.join(format!("{name}.bin")), actual).unwrap();
        }
    }
    eprintln!(
        "Lane kernels Clang/GCC -O0/-O1: {} cases each; {}",
        wanted.len() / 2,
        directory.display()
    );
}

#[test]
fn lane_kernels_match_exhaustive_inputs_and_same_abi_hand_costs() {
    let mut report =
        String::from("kernel,variant,code_bytes,calls,min_cycles,mean_cycles,max_cycles\n");
    for (name, hand, hand_size, hand_cycles) in [
        ("add_lanes", "hand_add_lanes", 21, 34),
        ("quantize_lanes", "hand_quantize_lanes", 25, 42),
    ] {
        let cases = kernel_cases(name);
        for optimized in [false, true] {
            let roots = [name.into()];
            // Raw compilation intentionally retains unreachable default returns
            // and every source function. Isolate each measured body explicitly.
            let source = LANES
                .lines()
                .filter(|line| !line.starts_with("lanes_t ") || line.contains(&format!("{name}(")))
                .collect::<Vec<_>>()
                .join("\n");
            let mut native = Native::new(
                &source,
                &roots,
                optimized,
                include_str!("fixtures/return_storage_handwritten_6502.s"),
            );
            if optimized {
                assert_eq!(
                    native.locals[&(name.into(), "out".into())],
                    native.symbols[&format!("{name}__result")],
                    "full return object should share result storage"
                );
            }
            let mut baseline = std::env::var_os("EIGHTBIT_RETURN_BASELINE_COMPILER").map(|path| {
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
                for (args, wanted) in &cases {
                    let machine = if variant == "baseline" {
                        baseline.as_mut().unwrap()
                    } else {
                        &mut native
                    };
                    let target = if variant == "handwritten" { hand } else { name };
                    assert_eq!(
                        machine.call(target, name, args),
                        *wanted,
                        "{name}, {variant}, opt={optimized}, args={args:?}"
                    );
                    for (index, &value) in args.iter().enumerate() {
                        let at = usize::from(machine.symbols[&format!("{name}__arg{index}")]);
                        assert_eq!(
                            &machine.cpu.memory[at..at + 2],
                            &value.to_le_bytes()[..2],
                            "parameter corrupted"
                        );
                    }
                    let cycles = machine.cpu.last_cycles();
                    minimum = minimum.min(cycles);
                    maximum = maximum.max(cycles);
                    total += cycles;
                    if variant == "handwritten" {
                        assert_eq!(cycles, hand_cycles);
                    }
                }
                let size = if variant == "baseline" {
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
                    "{name},{variant}_opt{},{size},{},{minimum},{},{maximum}\n",
                    u8::from(optimized),
                    cases.len(),
                    total / cases.len() as u64
                ));
            }
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/return-storage-costs.csv");
    fs::write(&path, &report).unwrap();
    eprintln!("{report}Costs: {}", path.display());
}
