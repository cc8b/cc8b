//! Branch and value conditions checked against independent state transitions,
//! Clang/GCC at -O0/-O1, guarded raw/optimized 6502, and a same-ABI hand kernel.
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
const SOURCE: &str = r#"
#include <stdint.h>
#ifdef HOST_TRACE
uint8_t trace_count,trace_indices[32];
#define RECORD(index) trace_indices[trace_count++]=(index)
#else
#define RECORD(index) ((void)0)
#endif
static uint8_t tap(volatile uint8_t *p,uint8_t index){uint8_t v=p[index];p[index]=(uint8_t)(v+1u);RECORD(index);return v;}
uint16_t probe(uint8_t op,uint16_t a,uint16_t b,uint8_t n,volatile uint8_t *p){
    uint8_t i;uint16_t result,x;
    switch(op){
    case 0: if((a!=0u && b!=0u)||n==7u)return 0x1234u;return 0xabcdu;
    case 1: return (uint16_t)(a&&b);
    case 2: return (uint16_t)(a||!b);
    case 3: return (uint16_t)!(a&&(b||n));
    case 4: if(tap(p,0u)&&(tap(p,1u)||tap(p,2u)))return tap(p,3u);return tap(p,4u);
    case 5: return (uint16_t)((tap(p,0u)||tap(p,1u))&&!tap(p,2u));
    case 6: return tap(p,0u)?(tap(p,1u)&&tap(p,2u)?a:b):(tap(p,3u)||tap(p,4u)?b:a);
    case 7: if((int16_t)a<(int16_t)b&&!(a==b))return 3u;if((int16_t)a>=0||(int16_t)b<0)return 5u;return 9u;
    case 8: i=0u;result=0u;while(i<n&&tap(p,0u)){++i;if(i==2u)continue;result=(uint16_t)(result+i);if(i==5u)break;}return result;
    case 9: i=0u;result=0u;do{++i;if(i==2u)continue;result=(uint16_t)(result+i);if(i==4u)break;}while(i<n&&tap(p,1u));return result;
    case 10: result=0u;for(i=0u;i<n&&tap(p,2u);++i){if(i==1u)continue;if(i==4u)break;result=(uint16_t)(result+i);}return result;
    case 11: if(a?(b&&n):(b||n))return (uint16_t)(a==b);return (uint16_t)(a!=b);
    case 12: if(!(tap(p,0u)&&tap(p,1u))&&(tap(p,2u)?tap(p,3u):tap(p,4u)))return 0x55aau;return 0xaa55u;
    case 13: return (uint16_t)((a==b)+((a!=b)<<1)+(((int16_t)a<(int16_t)b)<<2)+(((int16_t)a>=(int16_t)b)<<3));
    case 14: if((tap(p,0u),a)&&(tap(p,1u),b))return 1u;return 0u;
    case 15: result=0u;for(i=0u;i<n;++i){if(a&&(tap(p,0u)||tap(p,1u)))++result;a=(uint16_t)(a>>1);}return result;
    case 16: x=(uint16_t)(a&&tap(p,0u));if(x)x=(uint16_t)(b||tap(p,1u));return x;
    case 17: return a?b:n;
    }return 0u;
}
"#;
// A synthetic byte-indexed register file. Slot 255 is reserved, the offset
// wraps as a byte, and adding the base can carry into the high address byte.
const REGISTER_FILE: &str = r#"
#include <stdint.h>
typedef struct { uint8_t busy, slot; uint16_t reads; } request_t;
uint16_t select_register(request_t *state) {
    uint8_t offset;
    if (state->busy != 0u || state->slot == 255u) return 0u;
    offset = (uint8_t)(state->slot << 1);
    state->reads = (uint16_t)(state->reads + 1u);
    return (uint16_t)(0x12c0u + offset);
}
"#;

fn directory(kind: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "conditions-{}-{}-{kind}",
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

#[derive(Clone, Copy, Debug)]
struct Case {
    op: u8,
    a: u16,
    b: u16,
    n: u8,
    data: [u8; EXTENT],
}
fn cases() -> Vec<Case> {
    let mut all = Vec::new();
    let data = [0, 1, 255, 2, 0, 0x5a, 0xa5, 0x80];
    for a in 0..=255u16 {
        for b in 0..=255u16 {
            for op in [0, 13] {
                all.push(Case {
                    op,
                    a,
                    b,
                    n: if (a ^ b) & 1 == 0 { 0 } else { 7 },
                    data,
                });
            }
        }
    }
    for a in 0..=65535u16 {
        for op in [1, 2, 17] {
            all.push(Case {
                op,
                a,
                b: if a & 1 == 0 { 0 } else { 0x100 },
                n: 0x7f,
                data,
            });
        }
    }
    let values = [0, 1, 7, 0x7f, 0xff, 0x100, 0x7fff, 0x8000, 0xff00, 0xffff];
    let patterns = [
        [0; 8],
        [1; 8],
        [255; 8],
        [0, 1, 0, 255, 1, 0x5a, 0xa5, 0x80],
        [1, 0, 1, 0, 255, 0x5a, 0xa5, 0x80],
        [255, 255, 0, 1, 0, 0x5a, 0xa5, 0x80],
    ];
    for op in 0..18 {
        for a in values {
            for b in values {
                for n in [0, 1, 2, 3, 5, 16] {
                    for data in patterns {
                        all.push(Case { op, a, b, n, data });
                    }
                }
            }
        }
    }
    all
}
fn tap(data: &mut [u8; EXTENT], trace: &mut Vec<MemoryAccess>, index: usize) -> u8 {
    let before = data[index];
    let address = (BASE + index) as u16;
    trace.push(MemoryAccess::Read {
        address,
        value: before,
    });
    data[index] = before.wrapping_add(1);
    trace.push(MemoryAccess::Write {
        address,
        value: data[index],
    });
    before
}
fn expected(case: Case) -> (u16, [u8; EXTENT], Vec<MemoryAccess>) {
    let Case {
        op,
        mut a,
        b,
        n,
        mut data,
    } = case;
    let mut trace = Vec::new();
    let result = match op {
        0 => {
            if (a != 0 && b != 0) || n == 7 {
                0x1234
            } else {
                0xabcd
            }
        }
        1 => u16::from(a != 0 && b != 0),
        2 => u16::from(a != 0 || b == 0),
        3 => u16::from(!(a != 0 && (b != 0 || n != 0))),
        4 => u16::from(
            if tap(&mut data, &mut trace, 0) != 0
                && (tap(&mut data, &mut trace, 1) != 0 || tap(&mut data, &mut trace, 2) != 0)
            {
                tap(&mut data, &mut trace, 3)
            } else {
                tap(&mut data, &mut trace, 4)
            },
        ),
        5 => u16::from(
            (tap(&mut data, &mut trace, 0) != 0 || tap(&mut data, &mut trace, 1) != 0)
                && tap(&mut data, &mut trace, 2) == 0,
        ),
        6 => {
            if tap(&mut data, &mut trace, 0) != 0 {
                if tap(&mut data, &mut trace, 1) != 0 && tap(&mut data, &mut trace, 2) != 0 {
                    a
                } else {
                    b
                }
            } else if tap(&mut data, &mut trace, 3) != 0 || tap(&mut data, &mut trace, 4) != 0 {
                b
            } else {
                a
            }
        }
        7 => {
            if (a as i16) < (b as i16) && a != b {
                3
            } else if (a as i16) >= 0 || (b as i16) < 0 {
                5
            } else {
                9
            }
        }
        8 => {
            let mut i = 0;
            let mut sum = 0;
            while i < n && tap(&mut data, &mut trace, 0) != 0 {
                i += 1;
                if i == 2 {
                    continue;
                }
                sum += u16::from(i);
                if i == 5 {
                    break;
                }
            }
            sum
        }
        9 => {
            let mut i = 0;
            let mut sum = 0;
            loop {
                i += 1;
                if i != 2 {
                    sum += u16::from(i);
                    if i == 4 {
                        break;
                    }
                }
                if !(i < n && tap(&mut data, &mut trace, 1) != 0) {
                    break;
                }
            }
            sum
        }
        10 => {
            let mut i = 0;
            let mut sum = 0;
            while i < n && tap(&mut data, &mut trace, 2) != 0 {
                if i != 1 {
                    if i == 4 {
                        break;
                    }
                    sum += u16::from(i);
                }
                i += 1;
            }
            sum
        }
        11 => {
            if if a != 0 {
                b != 0 && n != 0
            } else {
                b != 0 || n != 0
            } {
                u16::from(a == b)
            } else {
                u16::from(a != b)
            }
        }
        12 => {
            if !(tap(&mut data, &mut trace, 0) != 0 && tap(&mut data, &mut trace, 1) != 0)
                && (if tap(&mut data, &mut trace, 2) != 0 {
                    tap(&mut data, &mut trace, 3)
                } else {
                    tap(&mut data, &mut trace, 4)
                }) != 0
            {
                0x55aa
            } else {
                0xaa55
            }
        }
        13 => {
            u16::from(a == b)
                + (u16::from(a != b) << 1)
                + (u16::from((a as i16) < (b as i16)) << 2)
                + (u16::from((a as i16) >= (b as i16)) << 3)
        }
        14 => {
            tap(&mut data, &mut trace, 0);
            u16::from(
                a != 0 && {
                    tap(&mut data, &mut trace, 1);
                    b != 0
                },
            )
        }
        15 => {
            let mut count = 0;
            for _ in 0..n {
                if a != 0
                    && (tap(&mut data, &mut trace, 0) != 0 || tap(&mut data, &mut trace, 1) != 0)
                {
                    count += 1;
                }
                a >>= 1;
            }
            count
        }
        16 => {
            let value = a != 0 && tap(&mut data, &mut trace, 0) != 0;
            u16::from(value && (b != 0 || tap(&mut data, &mut trace, 1) != 0))
        }
        17 => {
            if a != 0 {
                b
            } else {
                u16::from(n)
            }
        }
        _ => unreachable!(),
    };
    (result, data, trace)
}

#[test]
fn native_conditions_match_values_state_and_exact_volatile_order() {
    let cases = cases();
    for optimized in [false, true] {
        let mut native = Native::new(SOURCE, &["probe".into()], optimized, "");
        native.cpu.trace_user_memory(true);
        for &case in &cases {
            let (result, data, trace) = expected(case);
            native.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&case.data);
            assert_eq!(
                native.call(
                    "probe",
                    "probe",
                    &[
                        u32::from(case.op),
                        u32::from(case.a),
                        u32::from(case.b),
                        u32::from(case.n),
                        BASE as u32
                    ]
                ),
                u32::from(result),
                "optimized={optimized}, {case:?}"
            );
            assert_eq!(
                &native.cpu.memory[BASE..BASE + EXTENT],
                data,
                "optimized={optimized}, {case:?}"
            );
            let actual: Vec<_> = native
                .cpu
                .memory_accesses()
                .iter()
                .copied()
                .filter(|event| {
                    let at = match event {
                        MemoryAccess::Read { address, .. }
                        | MemoryAccess::Write { address, .. } => usize::from(*address),
                    };
                    (BASE..BASE + EXTENT).contains(&at)
                })
                .collect();
            assert_eq!(actual, trace, "optimized={optimized}, {case:?}");
        }
        eprintln!(
            "Conditions native optimized={optimized}: {} cases; {}",
            cases.len(),
            native.directory.display()
        );
    }
}

#[test]
fn clang_and_gcc_o0_o1_match_independent_result_state_and_tap_order() {
    let directory = directory("host");
    let source = directory.join("host.c");
    fs::write(&source,format!(r#"{SOURCE}
#include <stdio.h>
int main(void){{uint8_t input[14],out[43],data[8],i;uint16_t a,b,result;
while(fread(input,1u,14u,stdin)==14u){{a=(uint16_t)((uint16_t)input[1]|((uint16_t)input[2]<<8));b=(uint16_t)((uint16_t)input[3]|((uint16_t)input[4]<<8));
for(i=0u;i<8u;++i){{data[i]=input[6u+i];}}trace_count=0u;for(i=0u;i<32u;++i){{trace_indices[i]=0xa5u;}}
result=probe(input[0],a,b,input[5],data);out[0]=(uint8_t)result;out[1]=(uint8_t)(result>>8);
for(i=0u;i<8u;++i){{out[2u+i]=data[i];}}out[10]=trace_count;for(i=0u;i<32u;++i){{out[11u+i]=trace_indices[i];}}
if(fwrite(out,1u,43u,stdout)!=43u)return 2;}}return ferror(stdin)!=0;}}
"#)).unwrap();
    let cases = cases();
    let mut input = Vec::new();
    let mut wanted = Vec::new();
    for &case in &cases {
        input.push(case.op);
        input.extend(case.a.to_le_bytes());
        input.extend(case.b.to_le_bytes());
        input.push(case.n);
        input.extend(case.data);
        let (result, data, trace) = expected(case);
        wanted.extend(result.to_le_bytes());
        wanted.extend(data);
        let indices: Vec<_> = trace
            .iter()
            .filter_map(|event| match event {
                MemoryAccess::Read { address, .. } => Some((*address - BASE as u16) as u8),
                _ => None,
            })
            .collect();
        assert!(indices.len() <= 32);
        wanted.push(indices.len() as u8);
        wanted.extend(&indices);
        wanted.extend(std::iter::repeat_n(0xa5, 32 - indices.len()));
    }
    let input_path = directory.join("input.bin");
    fs::write(&input_path, input).unwrap();
    fs::write(directory.join("expected.bin"), &wanted).unwrap();
    let mut report = String::new();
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
                        "-DHOST_TRACE",
                    ])
                    .arg(&source)
                    .arg("-o")
                    .arg(&binary),
            );
            let actual = execute(Command::new(binary).stdin(fs::File::open(&input_path).unwrap()));
            assert_eq!(actual.len(), wanted.len());
            for (index, (a, b)) in actual
                .chunks_exact(43)
                .zip(wanted.chunks_exact(43))
                .enumerate()
            {
                assert_eq!(a, b, "{name}: {:?}", cases[index]);
            }
            fs::write(directory.join(format!("{name}.bin")), actual).unwrap();
            report.push_str(&format!("{name}: {} cases matched\n", cases.len()));
        }
    }
    fs::write(directory.join("host.log"), &report).unwrap();
    eprintln!("{report}Artifacts: {}", directory.display());
}

#[test]
fn register_selection_host_matches_independent_state_and_return() {
    let directory = directory("slot-host");
    let source = directory.join("host.c");
    fs::write(&source, format!(r#"{REGISTER_FILE}
#include <stdio.h>
int main(void){{uint8_t input[4],out[6];uint16_t result;request_t state;
while(fread(input,1u,4u,stdin)==4u){{state.busy=input[0];state.slot=input[1];state.reads=(uint16_t)((uint16_t)input[2]|((uint16_t)input[3]<<8));
result=select_register(&state);out[0]=(uint8_t)result;out[1]=(uint8_t)(result>>8);out[2]=state.busy;out[3]=state.slot;out[4]=(uint8_t)state.reads;out[5]=(uint8_t)(state.reads>>8);
if(fwrite(out,1u,6u,stdout)!=6u)return 2;}}return ferror(stdin)!=0;}}
"#)).unwrap();
    let mut input = Vec::new();
    let mut wanted = Vec::new();
    for busy in [0, 1, 2, 128, 255] {
        for slot in 0..=255u8 {
            for reads in [0, 1, 255, 256, 65535u16] {
                input.extend([busy, slot]);
                input.extend(reads.to_le_bytes());
                let active = busy == 0 && slot != 255;
                let result = if active {
                    0x12c0 + u16::from(slot.wrapping_mul(2))
                } else {
                    0
                };
                wanted.extend(result.to_le_bytes());
                wanted.extend([busy, slot]);
                wanted.extend(if active { reads.wrapping_add(1) } else { reads }.to_le_bytes());
            }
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
            for (index, (actual, expected)) in actual
                .chunks_exact(6)
                .zip(wanted.chunks_exact(6))
                .enumerate()
            {
                assert_eq!(actual, expected, "{name}, slot case {index}");
            }
            fs::write(directory.join(format!("{name}.bin")), actual).unwrap();
        }
    }
    eprintln!(
        "Register selection host Clang/GCC -O0/-O1: {} cases each; {}",
        wanted.len() / 6,
        directory.display()
    );
}

#[test]
fn register_selection_matches_handwritten_same_abi_and_optional_baseline() {
    let roots = ["select_register".into()];
    let mut report =
        String::from("variant,path,code_bytes,calls,min_cycles,mean_cycles,max_cycles\n");
    for optimized in [false, true] {
        let mut native = Native::new(
            REGISTER_FILE,
            &roots,
            optimized,
            include_str!("fixtures/condition_lowering_handwritten_6502.s"),
        );
        let mut baseline = std::env::var_os("EIGHTBIT_CONDITION_BASELINE_COMPILER").map(|path| {
            let source = native.directory.join("baseline.c");
            let assembly = native.directory.join("baseline.s");
            fs::write(&source, REGISTER_FILE).unwrap();
            let mut command = Command::new(path);
            command.args(["--whole-program", "--entry", "select_register"]);
            if !optimized {
                command.arg("--no-opt");
            }
            execute(command.arg(source).arg(&assembly));
            Native::assembly(
                c99::compile(REGISTER_FILE, &[], &roots, optimized).unwrap(),
                fs::read_to_string(assembly).unwrap(),
                "",
            )
        });
        for variant in ["current", "handwritten", "baseline"] {
            if variant == "baseline" && baseline.is_none() {
                continue;
            }
            let mut costs = [(0u64, u64::MAX, 0u64, 0u64); 3];
            for busy in [0, 1, 2, 128, 255] {
                for slot in 0..=255u8 {
                    for reads in [0, 1, 255, 256, 65535u16] {
                        let mut state = [
                            busy,
                            slot,
                            reads as u8,
                            (reads >> 8) as u8,
                            0xa5,
                            0x5a,
                            0x80,
                            0x7f,
                        ];
                        let input = state;
                        let path = if busy != 0 {
                            0
                        } else if slot == 255 {
                            1
                        } else {
                            2
                        };
                        let expected = if path != 2 {
                            0
                        } else {
                            let next = reads.wrapping_add(1);
                            state[2] = next as u8;
                            state[3] = (next >> 8) as u8;
                            0x12c0 + u16::from(slot.wrapping_mul(2))
                        };
                        let machine = if variant == "baseline" {
                            baseline.as_mut().unwrap()
                        } else {
                            &mut native
                        };
                        machine.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&input);
                        let entry = if variant == "handwritten" {
                            "hand_select_register"
                        } else {
                            "select_register"
                        };
                        assert_eq!(
                            machine.call(entry, "select_register", &[BASE as u32]),
                            u32::from(expected),
                            "{variant}, opt={optimized}, state={state:?}"
                        );
                        assert_eq!(&machine.cpu.memory[BASE..BASE + EXTENT], state);
                        let cycles = machine.cpu.last_cycles();
                        let (count, min, max, total) = &mut costs[path];
                        *count += 1;
                        *min = (*min).min(cycles);
                        *max = (*max).max(cycles);
                        *total += cycles;
                    }
                }
            }
            let code = if variant == "baseline" {
                baseline.as_ref().unwrap().code
            } else if variant == "handwritten" {
                usize::from(
                    native.symbols["hand_select_register_end"]
                        - native.symbols["hand_select_register"],
                )
            } else {
                native.code
            };
            for (path, (count, min, max, total)) in costs.into_iter().enumerate() {
                report.push_str(&format!(
                    "{variant}_opt{},{path},{code},{count},{min},{},{max}\n",
                    u8::from(optimized),
                    total / count
                ));
            }
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/condition-lowering-costs.csv");
    fs::write(&path, &report).unwrap();
    eprintln!("{report}Costs: {}", path.display());
}
