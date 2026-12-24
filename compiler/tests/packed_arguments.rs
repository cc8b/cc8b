//! Profitable packed A/X/Y argument tuples retain snapshots and the public ABI.
mod support;
use eightbit_c::c99::{self, ir::*};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
fn directory(tag: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "target/packed-arguments-{}-{}-{tag}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&p).unwrap();
    p
}
fn execute(c: &mut Command) -> Vec<u8> {
    let o = c.output().unwrap();
    assert!(
        o.status.success(),
        "{c:?}: {}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    o.stdout
}
fn field(s: &str, n: &str) -> usize {
    s.lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix(&format!("\"{n}\": "))
                .map(|v| v.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    program: Program,
    directory: PathBuf,
    code: usize,
    assembly: String,
}
impl Native {
    fn source(source: &str, roots: &[String], optimized: bool, extra: &str) -> Self {
        Self::program(c99::compile(source, &[], roots, optimized).unwrap(), extra)
    }
    fn program(program: Program, extra: &str) -> Self {
        let asm = c99::backend::emit(&program).unwrap();
        Self::assembly(program, asm, extra)
    }
    fn assembly(program: Program, mut assembly: String, extra: &str) -> Self {
        let directory = directory("native");
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(extra);
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let symbols: HashMap<_, _> = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|l| {
                let p: Vec<_> = l.split_whitespace().collect();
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
            directory,
            code,
            assembly,
        }
    }
    fn call(&mut self, entry: &str, function: &str, args: &[u32]) -> u32 {
        let f = self
            .program
            .functions
            .iter()
            .find(|f| f.name == function)
            .unwrap();
        assert_eq!(f.params.len(), args.len());
        for (i, (&p, &v)) in f.params.iter().zip(args).enumerate() {
            let address = usize::from(self.symbols[&format!("{function}__arg{i}")]);
            let size = usize::from(f.locals[p].size);
            self.cpu.memory[address..address + size].copy_from_slice(&v.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.symbols[entry], &[])
            .unwrap_or_else(|e| panic!("{entry}: {e}; {}", self.directory.display()));
        let size = f.return_type.map_or(0, |t| usize::from(t.size));
        let address = usize::from(self.symbols[&format!("{function}__result")]);
        let mut r = [0; 4];
        r[..size].copy_from_slice(&self.cpu.memory[address..address + size]);
        u32::from_le_bytes(r)
    }
}
const SOURCE: &str = r#"
#include <stdint.h>
volatile uint8_t port[4];
typedef struct{uint8_t lo,hi;} Pair;
static uint8_t bb(uint8_t a,uint8_t b){if((a&1u)!=0u)return (uint8_t)(a+b);return (uint8_t)(a^b);}
static uint16_t wb(uint16_t a,uint8_t b){if((a&1u)!=0u)return (uint16_t)(a^((uint16_t)b<<8));return (uint16_t)(a+b);}
static uint16_t bw(uint8_t a,uint16_t b){if((a&1u)!=0u)return (uint16_t)(b-a);return (uint16_t)(b^((uint16_t)a<<8));}
static uint16_t bbb(uint8_t a,uint8_t b,uint8_t c){if((a&1u)!=0u)return (uint16_t)(((uint16_t)a<<8)|b);return (uint16_t)(((uint16_t)c<<8)|b);}
static uint16_t record(Pair p,uint8_t b){if((b&1u)!=0u)return (uint16_t)(((uint16_t)p.hi<<8)|p.lo);return (uint16_t)(((uint16_t)p.lo<<8)|p.hi);}
static uint16_t input(uint8_t a,uint8_t b,uint8_t c){port[3]=(uint8_t)(a^b^c);if((a&1u)!=0u)return (uint16_t)(((uint16_t)b<<8)|c);return (uint16_t)(((uint16_t)c<<8)|a);}
uint32_t probe(uint8_t shape,uint16_t a,uint8_t b){uint16_t r0,r1,r2,r3;Pair p;
 switch(shape){
 case 0:r0=bb((uint8_t)a,b);r1=bb(b,(uint8_t)a);r2=bb((uint8_t)(a+1u),(uint8_t)(b^0x5au));r3=bb((uint8_t)r0,(uint8_t)r1);break;
 case 1:r0=wb(a,b);r1=wb((uint16_t)(a^0x5aa5u),(uint8_t)(b+1u));r2=wb(r0,(uint8_t)(b^0xa5u));r3=wb(r1,b);break;
 case 2:r0=bw(b,a);r1=bw((uint8_t)(b+1u),(uint16_t)(a^0x5aa5u));r2=bw((uint8_t)(b^0xa5u),r0);r3=bw(b,r1);break;
 case 3:r0=bbb((uint8_t)a,(uint8_t)(a>>8),b);r1=bbb(b,(uint8_t)a,(uint8_t)(a>>8));r2=bbb((uint8_t)r0,b,(uint8_t)(r1>>8));r3=bbb((uint8_t)r1,(uint8_t)(r0>>8),b);break;
 case 4:p.lo=(uint8_t)a;p.hi=(uint8_t)(a>>8);r0=record(p,b);r1=record(p,(uint8_t)(b+1u));p.lo=(uint8_t)r1;p.hi=(uint8_t)(r0>>8);r2=record(p,b);r3=record(p,(uint8_t)(b+1u));break;
 default:return 0u;
 }
 return ((uint32_t)(r0^r2)<<16)|(uint16_t)(r1^r3);
}
uint32_t volatile_probe(void){uint8_t a,b,c;uint16_t r0,r1,r2,r3;
 a=port[0];b=port[1];c=port[2];r0=input(a,b,c);
 a=port[0];b=port[1];c=port[2];r1=input(b,c,a);
 a=port[0];b=port[1];c=port[2];r2=input(c,a,b);
 a=port[0];b=port[1];c=port[2];r3=input(a,c,b);
 return ((uint32_t)(r0^r2)<<16)|(uint16_t)(r1^r3);
}
"#;
fn bb(a: u8, b: u8) -> u16 {
    u16::from(if a & 1 != 0 { a.wrapping_add(b) } else { a ^ b })
}
fn wb(a: u16, b: u8) -> u16 {
    if a & 1 != 0 {
        a ^ (u16::from(b) << 8)
    } else {
        a.wrapping_add(u16::from(b))
    }
}
fn bw(a: u8, b: u16) -> u16 {
    if a & 1 != 0 {
        b.wrapping_sub(u16::from(a))
    } else {
        b ^ (u16::from(a) << 8)
    }
}
fn bbb(a: u8, b: u8, c: u8) -> u16 {
    u16::from(b) | (u16::from(if a & 1 != 0 { a } else { c }) << 8)
}
fn expected(shape: u8, a: u16, b: u8) -> u32 {
    let (r0, r1, r2, r3) = match shape {
        0 => {
            let r0 = bb(a as u8, b);
            let r1 = bb(b, a as u8);
            (
                r0,
                r1,
                bb((a as u8).wrapping_add(1), b ^ 0x5a),
                bb(r0 as u8, r1 as u8),
            )
        }
        1 => {
            let r0 = wb(a, b);
            let r1 = wb(a ^ 0x5aa5, b.wrapping_add(1));
            (r0, r1, wb(r0, b ^ 0xa5), wb(r1, b))
        }
        2 => {
            let r0 = bw(b, a);
            let r1 = bw(b.wrapping_add(1), a ^ 0x5aa5);
            (r0, r1, bw(b ^ 0xa5, r0), bw(b, r1))
        }
        3 => {
            let r0 = bbb(a as u8, (a >> 8) as u8, b);
            let r1 = bbb(b, a as u8, (a >> 8) as u8);
            (
                r0,
                r1,
                bbb(r0 as u8, b, (r1 >> 8) as u8),
                bbb(r1 as u8, (r0 >> 8) as u8, b),
            )
        }
        4 => {
            let record = |p: u16, x: u8| if x & 1 != 0 { p } else { p.rotate_left(8) };
            let r0 = record(a, b);
            let r1 = record(a, b.wrapping_add(1));
            let p = (r0 & 0xff00) | (r1 & 255);
            (r0, r1, record(p, b), record(p, b.wrapping_add(1)))
        }
        _ => unreachable!(),
    };
    (u32::from(r0 ^ r2) << 16) | u32::from(r1 ^ r3)
}
fn cases() -> Vec<(u8, u16, u8)> {
    let mut out = vec![];
    for a in 0..=255u16 {
        for b in 0..=255u8 {
            out.push((0, a, b));
        }
    }
    for shape in 1..=4 {
        for a in 0..=65535u16 {
            for b in [0u8, 255] {
                out.push((shape, a, b));
            }
        }
    }
    for shape in 1..=4 {
        for a in [0u16, 1, 255, 256, 0x7fff, 0x8000, 0xff00, 0xffff] {
            for b in 0..=255u8 {
                out.push((shape, a, b));
            }
        }
    }
    out
}
#[test]
fn packed_shapes_keep_all_live_results_and_full_byte_word_domains() {
    for optimized in [false, true] {
        let mut n = Native::source(
            SOURCE,
            &["probe".into(), "volatile_probe".into()],
            optimized,
            "",
        );
        // Inspect ABI selection before machine allocation can keep incoming
        // arguments in registers and eliminate their canonical entry stores.
        let abi = c99::backend::emit_with_options(
            &n.program,
            c99::backend::EmitOptions {
                register_allocation: false,
                ..Default::default()
            },
        )
        .unwrap();
        for name in ["bb", "wb", "bw", "bbb", "record", "input"] {
            let body = abi.split(&format!("__eb_fn_{name}:\n")).nth(1).unwrap();
            let prologue = body.lines().take(3).collect::<Vec<_>>();
            assert!(prologue[0].contains("sta "));
            assert!(prologue[1].contains("stx "));
            if name != "bb" {
                assert!(prologue[2].contains("sty "));
            }
        }
        for (shape, a, b) in cases() {
            assert_eq!(
                n.call(
                    "probe",
                    "probe",
                    &[u32::from(shape), u32::from(a), u32::from(b)]
                ),
                expected(shape, a, b),
                "shape{shape} a{a} b{b} optimized{optimized}"
            );
        }
    }
}
#[test]
fn forwarded_arguments_preserve_volatile_snapshots_results_and_suffix_order() {
    let source = r#"#include <stdint.h>
        volatile uint8_t port;
        uint8_t state;
        static void update(uint8_t v, uint16_t step) {
            port = v ^ 0x5au;
            state += v + (uint8_t)(step >> 8);
        }
        static uint8_t next(uint8_t v, uint16_t step) {
            update(v, step);
            if (state & 1u) return state ^ 0x3cu;
            return state + 1u;
        }
        uint8_t entry(uint16_t step) {
            uint8_t a = next(port, step);
            uint8_t b = next(port, step + 256u);
            return a + b;
        }
    "#;
    for optimized in [false, true] {
        let mut image = Native::source(source, &["entry".into()], optimized, "");
        let address = image.symbols["port"];
        let state = usize::from(image.symbols["state"]);
        image.cpu.trace_user_memory(true);
        for x in 0..=255u8 {
            for hi in [0u8, 1, 127, 128, 255] {
                image.cpu.memory[usize::from(address)] = x;
                image.cpu.memory[state] = 7;
                let first = 7u8.wrapping_add(x).wrapping_add(hi);
                let second = first
                    .wrapping_add(x ^ 0x5a)
                    .wrapping_add(hi)
                    .wrapping_add(1);
                let result = |v: u8| if v & 1 != 0 { v ^ 0x3c } else { v + 1 };
                assert_eq!(
                    image.call("entry", "entry", &[(u32::from(hi) << 8) | 0x5c]),
                    u32::from(result(first).wrapping_add(result(second)))
                );
                assert_eq!(image.cpu.memory[state], second);
                let accesses: Vec<_> = image
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|a| match a {
                        MemoryAccess::Read { address: addr, .. }
                        | MemoryAccess::Write { address: addr, .. } => *addr == address,
                    })
                    .collect();
                assert_eq!(
                    accesses,
                    [
                        MemoryAccess::Read { address, value: x },
                        MemoryAccess::Write {
                            address,
                            value: x ^ 0x5a
                        },
                        MemoryAccess::Read {
                            address,
                            value: x ^ 0x5a
                        },
                        MemoryAccess::Write { address, value: x },
                    ]
                );
            }
        }
    }
}

#[test]
fn volatile_reads_stay_once_in_source_order_across_nested_argument_capture() {
    for optimized in [false, true] {
        let mut n = Native::source(
            SOURCE,
            &["probe".into(), "volatile_probe".into()],
            optimized,
            "",
        );
        let base = n.symbols["port"];
        for a in 0..=255u8 {
            for b in [0u8, 1, 127, 128, 255] {
                let c = a ^ b ^ 0x5a;
                let values = [a, b, c];
                n.cpu.memory[usize::from(base)..usize::from(base) + 3].copy_from_slice(&values);
                n.cpu.trace_user_memory(true);
                let calc = |a: u8, b: u8, c: u8| {
                    if a & 1 != 0 {
                        (u16::from(b) << 8) | u16::from(c)
                    } else {
                        (u16::from(c) << 8) | u16::from(a)
                    }
                };
                let expected = (u32::from(calc(a, b, c) ^ calc(c, a, b)) << 16)
                    | u32::from(calc(b, c, a) ^ calc(a, c, b));
                assert_eq!(n.call("volatile_probe", "volatile_probe", &[]), expected);
                let mut wanted = vec![];
                for _ in 0..4 {
                    for (i, &value) in values.iter().enumerate() {
                        wanted.push(MemoryAccess::Read {
                            address: base + i as u16,
                            value,
                        });
                    }
                    wanted.push(MemoryAccess::Write {
                        address: base + 3,
                        value: a ^ b ^ c,
                    });
                }
                let actual: Vec<_> = n
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|event| {
                        let addr = match event {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => *address,
                        };
                        (base..base + 4).contains(&addr)
                    })
                    .collect();
                assert_eq!(actual, wanted);
            }
        }
    }
}
#[test]
fn clang_and_gcc_match_independent_tuple_results() {
    let dir = directory("host");
    let source = dir.join("source.c");
    let driver = r#"
#include <stdio.h>
static void run(uint8_t shape,uint16_t a,uint8_t b){uint32_t r=probe(shape,a,b);unsigned i;for(i=0;i<4u;++i)putchar((int)((r>>(i*8u))&255u));}
int main(void){uint32_t a,b;uint8_t shape,i;const uint16_t edges[8]={0,1,255,256,0x7fff,0x8000,0xff00,0xffff};
for(a=0;a<256ul;++a){for(b=0;b<256ul;++b)run(0,(uint16_t)a,(uint8_t)b);}
for(shape=1;shape<=4u;++shape){for(a=0;a<65536ul;++a){run(shape,(uint16_t)a,0);run(shape,(uint16_t)a,255);}}
for(shape=1;shape<=4u;++shape){for(i=0;i<8u;++i){for(b=0;b<256ul;++b)run(shape,edges[i],(uint8_t)b);}}
return ferror(stdout)!=0;}
"#;
    fs::write(&source, format!("{SOURCE}\n{driver}")).unwrap();
    let wanted: Vec<_> = cases()
        .into_iter()
        .flat_map(|(shape, a, b)| expected(shape, a, b).to_le_bytes())
        .collect();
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
            let exe = dir.join(format!("{cc}{opt}"));
            execute(
                Command::new(cc)
                    .args(["-std=c99", opt, "-Wall", "-Wextra", "-Werror"])
                    .arg(&source)
                    .arg("-o")
                    .arg(&exe),
            );
            assert_eq!(execute(&mut Command::new(exe)), wanted);
        }
    }
}
const HAND_SOURCE: &str = r#"
#include <stdint.h>
volatile uint8_t port[4];
static uint8_t combine(uint8_t a,uint8_t b){if((a&1u)!=0u)return (uint8_t)(a+b);return (uint8_t)(a^b);}
void invoke(uint8_t a,uint8_t b){port[0]=combine(a,b);port[1]=combine(b,a);port[2]=combine(a,b);port[3]=combine(b,a);}
"#;
fn old_source(source: &str, root: &str) -> Option<Native> {
    let compiler = std::env::var_os("EIGHTBIT_ABI_BASELINE")?;
    let directory = directory("baseline");
    let input = directory.join("source.c");
    let output = directory.join("source.asm");
    fs::write(&input, source).unwrap();
    execute(
        Command::new(compiler)
            .args(["--whole-program", "--entry", root])
            .arg(&input)
            .arg(&output),
    );
    let program = c99::compile(source, &[], &[root.into()], true).unwrap();
    Some(Native::assembly(
        program,
        fs::read_to_string(output).unwrap(),
        "",
    ))
}
#[test]
fn four_site_byte_pair_matches_handwritten_results_and_reports_exact_costs() {
    let mut n = Native::source(
        HAND_SOURCE,
        &["invoke".into()],
        true,
        include_str!("fixtures/packed_arguments_handwritten_6502.s"),
    );
    let mut old = old_source(HAND_SOURCE, "invoke");
    let base = usize::from(n.symbols["port"]);
    let hand_size = usize::from(n.symbols["hand_end"] - n.symbols["hand"]);
    let mut min = u64::MAX;
    let mut max = 0;
    let mut hand_min = u64::MAX;
    let mut hand_max = 0;
    let mut old_min = u64::MAX;
    let mut old_max = 0;
    for a in 0..=255u32 {
        for b in 0..=255u32 {
            let expected = [
                bb(a as u8, b as u8) as u8,
                bb(b as u8, a as u8) as u8,
                bb(a as u8, b as u8) as u8,
                bb(b as u8, a as u8) as u8,
            ];
            n.cpu.memory[base..base + 4].fill(0xa5);
            n.call("invoke", "invoke", &[a, b]);
            assert_eq!(&n.cpu.memory[base..base + 4], expected);
            min = min.min(n.cpu.last_cycles());
            max = max.max(n.cpu.last_cycles());
            n.cpu.memory[base..base + 4].fill(0xa5);
            n.call("hand", "invoke", &[a, b]);
            assert_eq!(&n.cpu.memory[base..base + 4], expected);
            hand_min = hand_min.min(n.cpu.last_cycles());
            hand_max = hand_max.max(n.cpu.last_cycles());
            if let Some(old) = &mut old {
                let at = usize::from(old.symbols["port"]);
                old.cpu.memory[at..at + 4].fill(0xa5);
                old.call("invoke", "invoke", &[a, b]);
                assert_eq!(&old.cpu.memory[at..at + 4], expected);
                old_min = old_min.min(old.cpu.last_cycles());
                old_max = old_max.max(old.cpu.last_cycles());
            }
        }
    }
    assert_eq!(hand_size, 74);
    // Cross-edge promotion keeps the first argument in Y, eliminating its
    // canonical store and reloads. A short branch saves three more bytes
    // and LSR A tests the low bit in one byte instead of two. The callee
    // preserves X, so each of the three swapped argument lists can use
    // TXA in place of an absolute reload (two bytes and two cycles each).
    assert_eq!(n.code, hand_size - 13);
    assert_eq!((min, max), (164, 168));
    assert_eq!((hand_min, hand_max), (186, 190));
    if let Some(old) = &old {
        assert!(n.code < old.code);
        assert!(min < old_min && max < old_max);
        println!(
            "four-site pair baseline {}B/{old_min}..{old_max}cycles",
            old.code
        );
    }
    println!(
        "four-site pair: current{}B/{min}..{max}cycles hand{hand_size}B/{hand_min}..{hand_max}cycles; {}",
        n.code,
        n.directory.display()
    );
}
#[test]
fn repeated_constants_are_profitable_only_after_the_four_site_threshold() {
    for widths in [vec![1, 1], vec![2, 1], vec![1, 2], vec![1, 1, 1]] {
        for sites in 1..=4 {
            for constant in [0u16, 0xffff] {
                let parameters = widths
                    .iter()
                    .enumerate()
                    .map(|(i, w)| format!("uint{}_t p{i}", w * 8))
                    .collect::<Vec<_>>()
                    .join(",");
                let last = widths.len() - 1;
                // Keep the arguments constant but the branch dynamic. Otherwise
                // specialization folds the entire call before ABI selection.
                let body = format!(
                    "if(mode!=0u)return (uint8_t)(p0^p{last});return (uint8_t)(p0+p{last}+1u);"
                );
                let args = widths
                    .iter()
                    .map(|w| {
                        if *w == 1 {
                            (constant as u8).to_string()
                        } else {
                            constant.to_string()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                let calls = (0..sites)
                    .map(|i| format!("port[{i}]=leaf({args});"))
                    .collect::<String>();
                let source = format!(
                    "#include <stdint.h>\nvolatile uint8_t port[4]; volatile uint8_t mode;\nstatic uint8_t leaf({parameters}){{{body}}}\nvoid invoke(void){{{calls}}}\n"
                );
                let mut n = Native::source(&source, &["invoke".into()], true, "");
                assert_eq!(n.assembly.matches("jsr __eb_fn_leaf").count(), sites);
                let abi = c99::backend::emit_with_options(
                    &n.program,
                    c99::backend::EmitOptions {
                        register_allocation: false,
                        ..Default::default()
                    },
                )
                .unwrap();
                let prologue = abi
                    .split("__eb_fn_leaf:\n")
                    .nth(1)
                    .unwrap()
                    .lines()
                    .take(3)
                    .collect::<Vec<_>>();
                assert_eq!(prologue[0].contains("sta leaf__local0+0"), sites == 4);
                let port = usize::from(n.symbols["port"]);
                let mode = usize::from(n.symbols["mode"]);
                let sum = (constant as u8).wrapping_mul(2).wrapping_add(1);
                for (flag, result) in [(0, sum), (1, 0)] {
                    n.cpu.memory[mode] = flag;
                    n.cpu.memory[port..port + 4].fill(0x5a);
                    n.call("invoke", "invoke", &[]);
                    let mut expected = [0x5a; 4];
                    expected[..sites].fill(result);
                    assert_eq!(
                        &n.cpu.memory[port..port + 4],
                        &expected,
                        "{widths:?} {sites} sites, constant {constant}, mode {flag}"
                    );
                }
                if let Some(old) = old_source(&source, "invoke") {
                    if sites == 4 {
                        assert!(
                            n.code < old.code,
                            "{widths:?} constant{constant} current{} old{}",
                            n.code,
                            old.code
                        );
                    } else {
                        // The selected prologue/ABI is checked above. Later
                        // machine passes can improve code with that same ABI.
                        assert!(n.code <= old.code, "fallback must not regress code size");
                    }
                }
            }
        }
    }
}
#[test]
fn caller_local_aliases_keep_value_arguments_and_old_results_independent() {
    let source = r#"
#include <stdint.h>
uint8_t final_value;
static uint8_t change(uint8_t value,uint8_t *address){*address=(uint8_t)(*address+17u);if((value&1u)!=0u)return value;return (uint8_t)(value^0x5au);}
uint32_t invoke(uint8_t seed){uint8_t local=seed,r0,r1,r2,r3;r0=change(local,&local);r1=change(local,&local);r2=change(local,&local);r3=change(local,&local);final_value=local;return (uint32_t)r0|((uint32_t)r1<<8)|((uint32_t)r2<<16)|((uint32_t)r3<<24);}
"#;
    for optimized in [false, true] {
        let mut n = Native::source(source, &["invoke".into()], optimized, "");
        assert!(n.assembly.contains("sty change__local1+1"));
        for seed in 0..=255u8 {
            let mut local = seed;
            let mut wanted = [0u8; 4];
            for byte in &mut wanted {
                *byte = if local & 1 != 0 { local } else { local ^ 0x5a };
                local = local.wrapping_add(17);
            }
            assert_eq!(
                n.call("invoke", "invoke", &[u32::from(seed)]),
                u32::from_le_bytes(wanted)
            );
            assert_eq!(n.cpu.memory[usize::from(n.symbols["final_value"])], local);
        }
    }
}
#[test]
fn public_address_escaped_and_volatile_parameter_functions_keep_memory_arguments() {
    for mode in 0..4 {
        for optimized in [false, true] {
            let source = if mode == 3 {
                HAND_SOURCE.replace(
                    "uint8_t a,uint8_t b){if",
                    "volatile uint8_t a,uint8_t b){if",
                )
            } else {
                HAND_SOURCE.to_owned()
            };
            let mut roots = vec!["invoke".into()];
            if mode == 0 {
                roots.push("combine".into());
            }
            let mut p = c99::compile(&source, &[], &roots, optimized).unwrap();
            if mode == 1 {
                p.objects.push(Object {
                    placement: Default::default(),
                    name: "published".into(),
                    data: vec![0, 0],
                    relocations: vec![Relocation {
                        offset: 0,
                        symbol: "combine".into(),
                        addend: 0,
                    }],
                    read_only: false,
                    alignment: 1,
                });
            }
            if mode == 2 {
                let f = p.functions.iter_mut().find(|f| f.name == "invoke").unwrap();
                let value = f.values.len();
                f.values.push(ValueType::WORD);
                f.instructions.insert(
                    0,
                    Inst::Address {
                        dst: value,
                        address: Address::Global("combine".into()),
                    },
                );
            }
            c99::verify::verify(&p).unwrap();
            let mut n = Native::program(p, "");
            let prologue = n
                .assembly
                .split("__eb_fn_combine:\n")
                .nth(1)
                .unwrap()
                .lines()
                .take(3)
                .collect::<Vec<_>>();
            assert!(!prologue[0].contains("sta combine__local"));
            let base = usize::from(n.symbols["port"]);
            for a in 0..=255u32 {
                for b in [0u32, 1, 127, 128, 255] {
                    n.call("invoke", "invoke", &[a, b]);
                    assert_eq!(
                        &n.cpu.memory[base..base + 4],
                        &[
                            bb(a as u8, b as u8) as u8,
                            bb(b as u8, a as u8) as u8,
                            bb(a as u8, b as u8) as u8,
                            bb(b as u8, a as u8) as u8
                        ]
                    );
                }
            }
        }
    }
}

#[test]
fn nested_packed_callees_preserve_live_y_and_consume_the_inner_tag_directly() {
    let source = format!(
        "{SOURCE}{}",
        r#"
static uint16_t outer(uint8_t a,uint8_t b,uint8_t c){Pair p;uint16_t result;p.lo=b;p.hi=c;result=record(p,a);if((a&1u)!=0u)return (uint16_t)(result^((uint16_t)c<<8)^a);return (uint16_t)(result+((uint16_t)a<<8)+c);}
uint32_t nested(uint8_t a,uint8_t b,uint8_t c){uint16_t x,y,z,w;x=outer(a,b,c);y=outer(b,c,a);z=outer(c,a,b);w=outer(a,c,b);return ((uint32_t)(x^z)<<16)|(uint16_t)(y^w);}
"#
    );
    let outer = |a: u8, b: u8, c: u8| {
        let pair = if a & 1 != 0 {
            u16::from(b) | (u16::from(c) << 8)
        } else {
            u16::from(c) | (u16::from(b) << 8)
        };
        if a & 1 != 0 {
            pair ^ (u16::from(c) << 8) ^ u16::from(a)
        } else {
            pair.wrapping_add(u16::from(a) << 8)
                .wrapping_add(u16::from(c))
        }
    };
    for optimized in [false, true] {
        let mut n = Native::source(&source, &["probe".into(), "nested".into()], optimized, "");
        assert!(n.assembly.contains("sty outer__local2+0"));
        // The outer caller needs c across the call. The inner tag is dead
        // after its low-bit test, so it need not have a memory home.
        assert!(n
            .assembly
            .contains("__eb_fn_record:\n    sta record__local0+0\n    tya\n    lsr a\n    bcc "));
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                let c = a.wrapping_mul(17) ^ b.rotate_left(3);
                let wanted = (u32::from(outer(a, b, c) ^ outer(c, a, b)) << 16)
                    | u32::from(outer(b, c, a) ^ outer(a, c, b));
                assert_eq!(
                    n.call(
                        "nested",
                        "nested",
                        &[u32::from(a), u32::from(b), u32::from(c)]
                    ),
                    wanted,
                    "{optimized} {a} {b} {c}"
                );
            }
        }
    }
}
