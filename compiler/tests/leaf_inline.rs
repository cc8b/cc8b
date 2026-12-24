//! Small-leaf expansion checked against independent Rust state transitions,
//! strict host C, raw/optimized 6502 execution, and handwritten same-ABI code.
mod support;
use eightbit_c::c99::{
    self,
    ir::{Address, Binary, Function, Inst, Local, Program, ValueType},
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
const BASE: usize = 0x8000;
const EXTENT: usize = 32;

const SOURCE: &str = r#"
#include <stdint.h>
typedef struct {uint8_t lo,hi;} pair_t;
static uint8_t next(uint8_t *p) {uint8_t x=*p;*p=(uint8_t)(x+1u);return x;}
static uint16_t twice(uint8_t x) {return (uint16_t)((uint16_t)x+x);}
uint8_t bump(uint8_t x) {++x;return x;}
static uint8_t mutate_snapshot(uint8_t x,uint8_t *q) {x=(uint8_t)(x+7u);*q^=0x55u;return x;}
static pair_t pair_leaf(pair_t x) {++x.lo;x.hi^=0xa5u;return x;}
static uint8_t tap(volatile uint8_t *p,volatile uint8_t *q) {uint8_t x=*p;*q=(uint8_t)(x+1u);return *p;}
static uint8_t sum_leaf(uint8_t a,uint8_t b) {return (uint8_t)(a+b);}
uint8_t constant_entry(void) {return sum_leaf(250u,9u);}
static uint8_t *advance(uint8_t *p) {++p;return p;}
static uint8_t discard(uint8_t x) {uint8_t unused;unused=(uint8_t)(x+1u);(void)unused;return x;}
static uint8_t local_alias(uint8_t x) {uint8_t local=x;uint8_t *alias=&local;*alias=(uint8_t)(*alias+3u);return local;}
static uint8_t volatile_local(uint8_t x) {volatile uint8_t observed=x;observed=(uint8_t)(observed+1u);return observed;}
static uint16_t word_snapshot(uint16_t x,uint8_t *q) {++x;*q=(uint8_t)x;return x;}
static void touch(uint8_t *p) {*p^=0x80u;}
uint16_t entry0(uint8_t *p,uint8_t *q,uint8_t n) {(void)q;(void)n;return twice(next(p));}
uint16_t entry1(uint8_t *p,uint8_t *q,uint8_t n) {uint8_t a,b;(void)n;a=bump(*p);b=bump(*q);return (uint16_t)(((uint16_t)a<<8)|b);}
uint16_t entry2(uint8_t *p,uint8_t *q,uint8_t n) {uint8_t a=*p;while(n!=0u){a=bump(a);--n;}*q=a;return a;}
uint16_t entry3(uint8_t *p,uint8_t *q,uint8_t n) {(void)n;return mutate_snapshot(*p,q);}
uint16_t entry4(uint8_t *p,uint8_t *q,uint8_t n) {pair_t input,output;(void)n;input.lo=*p;input.hi=*q;output=pair_leaf(input);*p=output.lo;*q=output.hi;return (uint16_t)((uint16_t)input.lo|((uint16_t)input.hi<<8));}
uint16_t entry5(uint8_t *p,uint8_t *q,uint8_t n) {(void)n;return tap(p,q);}
uint16_t entry6(uint8_t *p,uint8_t *q,uint8_t n) {uint8_t a,b;(void)n;a=tap(p,q);b=tap(q,p);return (uint16_t)(((uint16_t)a<<8)|b);}
uint16_t entry7(uint8_t *p,uint8_t *q,uint8_t n) {(void)p;(void)q;(void)n;return constant_entry();}
uint16_t entry8(uint8_t *p,uint8_t *q,uint8_t n) {uint8_t *after;(void)n;after=advance(p);*q=*after;return *p;}
uint16_t entry9(uint8_t *p,uint8_t *q,uint8_t n) {(void)q;(void)n;return discard(*p);}
uint16_t entry10(uint8_t *p,uint8_t *q,uint8_t n) {(void)q;(void)n;return local_alias(*p);}
uint16_t entry11(uint8_t *p,uint8_t *q,uint8_t n) {(void)q;(void)n;return volatile_local(*p);}
uint16_t entry12(uint8_t *p,uint8_t *q,uint8_t n) {(void)n;return word_snapshot((uint16_t)((uint16_t)p[0]|((uint16_t)p[1]<<8)),q);}
uint16_t entry13(uint8_t *p,uint8_t *q,uint8_t n) {(void)n;touch(p);touch(q);return *p;}
"#;
const MEASURE: &str = r#"
#include <stdint.h>
static uint8_t add(uint8_t a,uint8_t b) {return (uint8_t)(a+b);}
uint8_t measure(uint8_t x) {return add(x,7u);}
"#;
#[derive(Clone)]
struct Abi {
    args: Vec<usize>,
    result: usize,
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    abi: HashMap<String, Abi>,
    origin: u16,
    directory: PathBuf,
    observed: Vec<u16>,
}
fn directory(kind: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "leaf-inline-{}-{}-{kind}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&p).unwrap();
    p
}
fn execute(command: &mut Command) -> Vec<u8> {
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "{command:?}: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}
fn field(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|n| n.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
fn roots() -> Vec<String> {
    (0..14)
        .map(|i| format!("entry{i}"))
        .chain(["bump".into(), "constant_entry".into()])
        .collect()
}
impl Native {
    fn new(source: &str, roots: &[String], optimized: bool, extra: &str) -> Self {
        let program = c99::compile(source, &[], roots, optimized).unwrap();
        let assembly = c99::backend::emit(&program).unwrap();
        let n = Self::assembly(program, assembly, extra);
        fs::write(n.directory.join("source.c"), source).unwrap();
        n
    }
    fn assembly(program: Program, mut assembly: String, extra: &str) -> Self {
        let directory = directory("native");
        let mut observed_labels = Vec::new();
        for (fidx, f) in program.functions.iter().enumerate() {
            for (lidx, l) in f.locals.iter().enumerate() {
                if l.name == "observed" || l.name.ends_with("_observed") {
                    let label = format!("test_observed_{fidx}_{lidx}");
                    assembly.push_str(&format!(
                        "\n.export {label}\n{label} = {}__local{lidx}\n",
                        f.name
                    ));
                    observed_labels.push(label);
                }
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
        let image = fs::read(&binary).unwrap();
        assert!(usize::from(origin) + image.len() < BASE);
        let mut cpu = Cpu::new(&image, origin);
        cpu.allow_user_memory(0x200, usize::from(origin) - 0x200)
            .unwrap();
        cpu.memory[0x200..usize::from(origin)].fill(0);
        let data = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        cpu.allow_user_memory(BASE as u16, EXTENT).unwrap();
        let observed = observed_labels.iter().map(|n| symbols[n]).collect();
        Self {
            cpu,
            symbols,
            abi,
            origin,
            directory,
            observed,
        }
    }
    fn call_as(&mut self, entry: &str, name: &str, args: &[u32]) -> u32 {
        let abi = &self.abi[name];
        assert_eq!(args.len(), abi.args.len());
        for (i, (&v, &size)) in args.iter().zip(&abi.args).enumerate() {
            let at = usize::from(self.symbols[&format!("{name}__arg{i}")]);
            self.cpu.memory[at..at + size].copy_from_slice(&v.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.symbols[entry], &[])
            .unwrap_or_else(|e| panic!("{entry}: {e}; {}", self.directory.display()));
        if abi.result == 0 {
            return 0;
        }
        let at = usize::from(self.symbols[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..abi.result].copy_from_slice(&self.cpu.memory[at..at + abi.result]);
        u32::from_le_bytes(bytes)
    }
    fn call(&mut self, name: &str, args: &[u32]) -> u32 {
        self.call_as(name, name, args)
    }
}
#[derive(Clone, Copy, Debug)]
struct Case {
    op: u8,
    p: usize,
    q: usize,
    n: u8,
    seed: u8,
}
fn cases() -> Vec<Case> {
    let mut all = Vec::new();
    for op in 0..14 {
        for seed in [0, 1, 127, 255] {
            for (p, q) in [(0, 0), (0, 1), (1, 0), (7, 9)] {
                for n in [0, 1, 2, 7, 255] {
                    all.push(Case { op, p, q, n, seed });
                }
            }
        }
    }
    all
}
fn initial(seed: u8) -> Vec<u8> {
    (0..EXTENT)
        .map(|i| (i as u8).wrapping_mul(29).wrapping_add(seed))
        .collect()
}
fn tap(data: &mut [u8], p: usize, q: usize, trace: &mut Vec<MemoryAccess>) -> u8 {
    let value = data[p];
    trace.push(MemoryAccess::Read {
        address: (BASE + p) as u16,
        value,
    });
    data[q] = value.wrapping_add(1);
    trace.push(MemoryAccess::Write {
        address: (BASE + q) as u16,
        value: data[q],
    });
    trace.push(MemoryAccess::Read {
        address: (BASE + p) as u16,
        value: data[p],
    });
    data[p]
}
fn expected(c: Case) -> (Vec<u8>, u16, Vec<MemoryAccess>) {
    let mut d = initial(c.seed);
    let mut trace = Vec::new();
    let p = c.p;
    let q = c.q;
    let result = match c.op {
        0 => {
            let x = d[p];
            d[p] = x.wrapping_add(1);
            u16::from(x) * 2
        }
        1 => u16::from_be_bytes([d[p].wrapping_add(1), d[q].wrapping_add(1)]),
        2 => {
            let x = d[p].wrapping_add(c.n);
            d[q] = x;
            u16::from(x)
        }
        3 => {
            let x = d[p].wrapping_add(7);
            d[q] ^= 0x55;
            u16::from(x)
        }
        4 => {
            let a = d[p];
            let b = d[q];
            d[p] = a.wrapping_add(1);
            d[q] = b ^ 0xa5;
            u16::from_le_bytes([a, b])
        }
        5 => u16::from(tap(&mut d, p, q, &mut trace)),
        6 => {
            let a = tap(&mut d, p, q, &mut trace);
            let b = tap(&mut d, q, p, &mut trace);
            u16::from_be_bytes([a, b])
        }
        7 => 3,
        8 => {
            d[q] = d[p + 1];
            u16::from(d[p])
        }
        9 => u16::from(d[p]),
        10 => u16::from(d[p].wrapping_add(3)),
        11 => u16::from(d[p].wrapping_add(1)),
        12 => {
            let x = u16::from_le_bytes([d[p], d[p + 1]]).wrapping_add(1);
            d[q] = x as u8;
            x
        }
        13 => {
            d[p] ^= 0x80;
            d[q] ^= 0x80;
            u16::from(d[p])
        }
        _ => unreachable!(),
    };
    (d, result, trace)
}

#[test]
fn native_leaf_calls_keep_c_snapshots_side_effects_aliases_and_volatile_accesses() {
    for optimized in [false, true] {
        let mut native = Native::new(SOURCE, &roots(), optimized, "");
        for case in cases() {
            let (data, result, trace) = expected(case);
            let before = initial(case.seed);
            native.cpu.memory[BASE..BASE + EXTENT].copy_from_slice(&before);
            native.cpu.trace_user_memory(matches!(case.op, 5 | 6 | 11));
            assert_eq!(
                native.call(
                    &format!("entry{}", case.op),
                    &[
                        (BASE + case.p) as u32,
                        (BASE + case.q) as u32,
                        u32::from(case.n)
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
            if matches!(case.op, 5 | 6) {
                let actual: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|e| {
                        let at = match e {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => usize::from(*address),
                        };
                        (BASE..BASE + EXTENT).contains(&at)
                    })
                    .collect();
                assert_eq!(actual, trace, "optimized={optimized}, {case:?}");
            }
            if case.op == 11 {
                let actual: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|e| {
                        let at = match e {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => *address,
                        };
                        native.observed.contains(&at)
                    })
                    .collect();
                assert_eq!(
                    actual.len(),
                    4,
                    "volatile local events: optimized={optimized}, {case:?}: {actual:?}"
                );
                let at = match actual[0] {
                    MemoryAccess::Write { address, .. } => address,
                    _ => panic!("volatile initialization missing"),
                };
                let value = before[case.p];
                assert_eq!(
                    actual,
                    [
                        MemoryAccess::Write { address: at, value },
                        MemoryAccess::Read { address: at, value },
                        MemoryAccess::Write {
                            address: at,
                            value: value.wrapping_add(1)
                        },
                        MemoryAccess::Read {
                            address: at,
                            value: value.wrapping_add(1)
                        }
                    ]
                );
            }
        }
        for value in 0u8..=255 {
            assert_eq!(
                native.call("bump", &[u32::from(value)]),
                u32::from(value.wrapping_add(1))
            );
        }
        assert_eq!(native.call("constant_entry", &[]), 3);
        eprintln!(
            "Leaf native: {} state cases plus 257 root calls, optimized={optimized}; {}",
            cases().len(),
            native.directory.display()
        );
    }
}

#[test]
fn assigning_an_inlined_record_back_to_its_input_keeps_the_original_bytes() {
    let source = r#"#include <stdint.h>
        typedef struct { uint8_t x,y; } Pair;
        static Pair rotate(Pair a) { Pair r; r.x=a.y; r.y=a.x; return r; }
        static Pair indirect(Pair *a) { Pair r; r.x=a->y; r.y=a->x; return r; }
        Pair direct(Pair p) { p=rotate(p); return p; }
        Pair aliased(Pair p) { p=indirect(&p); return p; }
    "#;
    let mut cpu = Native::new(source, &["direct".into(), "aliased".into()], true, "");
    for n in 0..=u16::MAX {
        for entry in ["direct", "aliased"] {
            assert_eq!(
                cpu.call(entry, &[u32::from(n)]),
                u32::from(n.swap_bytes()),
                "{entry} {n}"
            );
        }
    }
}

#[test]
fn optimized_selected_leaves_disappear_while_exported_roots_remain() {
    let raw = c99::compile(SOURCE, &[], &roots(), false).unwrap();
    let optimized = c99::compile(SOURCE, &[], &roots(), true).unwrap();
    for name in [
        "next",
        "twice",
        "bump",
        "pair_leaf",
        "tap",
        "advance",
        "volatile_local",
        "touch",
    ] {
        assert!(
            raw.functions.iter().any(|f| f
                .instructions
                .iter()
                .any(|i| matches!(i,Inst::Call{function,..}if function==name))),
            "raw call to {name}"
        );
        assert!(
            !optimized.functions.iter().any(|f| f
                .instructions
                .iter()
                .any(|i| matches!(i,Inst::Call{function,..}if function==name))),
            "eligible call to {name} survived"
        );
    }
    assert!(optimized.functions.iter().any(|f| f.name == "bump"));
    let constant = optimized
        .functions
        .iter()
        .find(|f| f.name == "constant_entry")
        .unwrap();
    assert!(matches!(
        constant.instructions.as_slice(),
        [Inst::Const { value: 3, .. }, Inst::Return(_)]
    ));
}

#[test]
fn one_use_record_pointers_keep_writes_and_conditional_reassignment() {
    let source = r#"
#include <stdint.h>
typedef struct { uint8_t x, y, z; } record;
static void step(record *p, uint8_t n) {
    if (n & 2u) p->x += p->z;
    else p->y ^= n;
    if (p->x < p->y) p->z = p->y;
    else p->z += p->x;
}
static void redirect(record *p, record *q, uint8_t n) {
    if (n & 1u) p = q;
    p->y += n;
    if (n & 4u) p->x = p->y;
}
uint16_t entry(uint8_t n) {
    record a, b;
    a.x = n; a.y = 137; a.z = 79;
    b.x = 201; b.y = n; b.z = 39;
    step(&a, n);
    redirect(&a, &b, n);
    return (uint16_t)(((uint16_t)(a.x ^ a.y ^ a.z) << 8) | (b.x ^ b.y));
}"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, &["entry".into()], optimized, "");
        for n in 0..=255u8 {
            let (mut x, mut y, mut u, mut v) = (n, 137u8, 201u8, n);
            if n & 2 != 0 {
                x = x.wrapping_add(79);
            } else {
                y ^= n;
            }
            let z = if x < y { y } else { x.wrapping_add(79) };
            let (i, j) = if n & 1 == 0 {
                (&mut x, &mut y)
            } else {
                (&mut u, &mut v)
            };
            *j = j.wrapping_add(n);
            if n & 4 != 0 {
                *i = *j;
            }
            let expected = u16::from_be_bytes([x ^ y ^ z, u ^ v]);
            assert_eq!(
                native.call("entry", &[n.into()]),
                u32::from(expected),
                "n={n}"
            );
        }
    }
}

#[test]
fn native_addressed_argument_keeps_its_by_value_snapshot_across_indirect_mutation() {
    // Address::Value exposes a compiler temporary, a situation ordinary C
    // source does not name directly. The callee changes that caller storage
    // to 99, then returns its independent by-value snapshot. Reusing the
    // argument's ValueId as the call destination must work as well.
    let byte = ValueType::BYTE;
    let word = ValueType::WORD;
    let local = |name: &str, size: u16| Local {
        name: name.into(),
        size,
        alignment: size as u8,
        volatile: false,
    };
    let leaf = Function {
        name: "leaf".into(),
        params: vec![0, 1],
        return_type: Some(byte),
        locals: vec![local("snapshot", 1), local("alias", 2)],
        values: vec![word, word, word, byte, byte],
        instructions: vec![
            Inst::Address {
                dst: 0,
                address: Address::Local(0),
            },
            Inst::Address {
                dst: 1,
                address: Address::Local(1),
            },
            Inst::Load {
                dst: 2,
                address: 1,
                volatile: false,
            },
            Inst::Const { dst: 3, value: 99 },
            Inst::Store {
                address: 2,
                src: 3,
                volatile: false,
            },
            Inst::Load {
                dst: 4,
                address: 0,
                volatile: false,
            },
            Inst::Return(Some(4)),
        ],
    };
    for reused_destination in [false, true] {
        let result = if reused_destination { 0 } else { 3 };
        let entry = Function {
            name: "entry".into(),
            params: vec![0],
            return_type: Some(word),
            locals: vec![local("value", 1)],
            values: vec![byte, word, word, byte, byte, word, word, word, word, word],
            instructions: vec![
                Inst::Address {
                    dst: 1,
                    address: Address::Local(0),
                },
                Inst::Load {
                    dst: 0,
                    address: 1,
                    volatile: false,
                },
                Inst::Address {
                    dst: 2,
                    address: Address::Value(0),
                },
                Inst::Call {
                    dst: Some(result),
                    function: "leaf".into(),
                    args: vec![0, 2],
                },
                Inst::Load {
                    dst: 4,
                    address: 2,
                    volatile: false,
                },
                Inst::Cast {
                    dst: 5,
                    src: result,
                    boolean: false,
                },
                Inst::Cast {
                    dst: 6,
                    src: 4,
                    boolean: false,
                },
                Inst::Const { dst: 7, value: 8 },
                Inst::Binary {
                    dst: 8,
                    op: Binary::Shl,
                    lhs: 5,
                    rhs: 7,
                },
                Inst::Binary {
                    dst: 9,
                    op: Binary::Or,
                    lhs: 8,
                    rhs: 6,
                },
                Inst::Return(Some(9)),
            ],
        };
        for optimized in [false, true] {
            let mut program = Program {
                objects: vec![],
                functions: vec![leaf.clone(), entry.clone()],
                roots: vec!["entry".into()],
            };
            c99::verify::verify(&program).unwrap();
            if optimized {
                c99::opt::optimize(&mut program).unwrap();
                assert!(
                    !program.functions.iter().any(|function| function
                        .instructions
                        .iter()
                        .any(|inst| matches!(inst, Inst::Call { .. }))),
                    "test must execute an inlined leaf"
                );
            }
            let ir = format!("{program:#?}");
            let assembly = c99::backend::emit(&program).unwrap();
            let mut native = Native::assembly(program, assembly, "");
            fs::write(native.directory.join("program.ir"), ir).unwrap();
            for value in 0u8..=255 {
                let storage_after_call = if reused_destination { value } else { 99 };
                let expected = (u16::from(value) << 8) | u16::from(storage_after_call);
                assert_eq!(
                    native.call("entry", &[u32::from(value)]),
                    u32::from(expected),
                    "optimized={optimized}, reused_destination={reused_destination}, value={value}"
                );
            }
        }
    }
}

#[test]
fn unused_volatile_parameters_keep_initialization_without_synthetic_reads() {
    // These helpers intentionally never read their parameters. Their only
    // observable action is initialization of the volatile automatic object.
    let sources = [
        ("byte", "static void leaf(volatile uint8_t observed) {}\nvoid entry(uint8_t value) {leaf(value);}", 1usize),
        ("pointer", "static void leaf(uint8_t * volatile observed) {}\nvoid entry(uint8_t *value) {leaf(value);}", 2usize),
        ("member", "typedef struct {volatile uint8_t member;} small_t;\nstatic void leaf(small_t observed) {}\nvoid entry(small_t value) {leaf(value);}", 1usize),
    ];
    for (kind, body, width) in sources {
        let source = format!("#include <stdint.h>\n{body}");
        for optimized in [false, true] {
            let mut native = Native::new(&source, &["entry".into()], optimized, "");
            assert_eq!(
                native.observed.len(),
                1,
                "{kind}, optimized={optimized}: parameter storage disappeared"
            );
            let address = native.observed[0];
            native.cpu.trace_user_memory(true);
            for value in [0u32, 1, 0x7f, 0x80, 0xff, 0x8000, 0x80ff, 0xffff] {
                native.call("entry", &[value]);
                let actual: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|event| {
                        let at = match event {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => *address,
                        };
                        (address..address + width as u16).contains(&at)
                    })
                    .collect();
                let expected: Vec<_> = value.to_le_bytes()[..width]
                    .iter()
                    .enumerate()
                    .map(|(byte, &value)| MemoryAccess::Write {
                        address: address + byte as u16,
                        value,
                    })
                    .collect();
                assert_eq!(
                    actual, expected,
                    "{kind}, optimized={optimized}, value={value:04x}"
                );
            }
        }
    }
}

#[test]
fn host_clang_and_gcc_match_independent_leaf_state_records() {
    let dir = directory("host");
    let source = dir.join("host.c");
    let dispatch = (0..14)
        .map(|i| {
            format!("case {i}: result=entry{i}(&data[input[1]],&data[input[2]],input[3]);break;\n")
        })
        .collect::<String>();
    fs::write(&source,format!(r#"{SOURCE}
#include <stdio.h>
int main(void){{uint8_t input[5],data[32],out[2],i;uint16_t result;
while(fread(input,1u,5u,stdin)==5u){{for(i=0u;i<32u;++i)data[i]=(uint8_t)(i*29u+input[4]);result=0u;
switch(input[0]){{{dispatch}}}
out[0]=(uint8_t)result;out[1]=(uint8_t)(result>>8);
if(fwrite(out,1u,2u,stdout)!=2u||fwrite(data,1u,32u,stdout)!=32u)return 2;}}return ferror(stdin)!=0;}}
"#)).unwrap();
    let mut input = Vec::new();
    let mut wanted = Vec::new();
    let cases = cases();
    for &case in &cases {
        input.extend([case.op, case.p as u8, case.q as u8, case.n, case.seed]);
        let (data, result, _) = expected(case);
        wanted.extend(result.to_le_bytes());
        wanted.extend(data);
    }
    let input_path = dir.join("input.bin");
    fs::write(&input_path, input).unwrap();
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|name| {
            Command::new(name).arg("--version").output().is_ok_and(|v| {
                v.status.success()
                    && !String::from_utf8_lossy(&v.stdout)
                        .to_lowercase()
                        .contains("clang")
            })
        })
        .expect("independent leaf tests require GNU GCC alongside Clang");
    let mut report = String::new();
    for compiler in ["clang", gcc] {
        let binary = dir.join(compiler);
        report.push_str(&String::from_utf8_lossy(&execute(
            Command::new(compiler).arg("--version"),
        )));
        execute(
            Command::new(compiler)
                .args([
                    "-std=c99",
                    "-O2",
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
        for (idx, (a, b)) in actual
            .chunks_exact(EXTENT + 2)
            .zip(wanted.chunks_exact(EXTENT + 2))
            .enumerate()
        {
            assert_eq!(a, b, "{compiler}: {:?}", cases[idx]);
        }
        report.push_str(&format!(
            "{compiler}: {} leaf state records matched\n",
            cases.len()
        ));
    }
    fs::write(dir.join("host.log"), &report).unwrap();
    eprintln!("{report}Artifacts: {}", dir.display());
}

#[test]
fn scalar_leaf_matches_handwritten_same_abi_costs_and_optional_saved_baseline() {
    let roots = ["measure".to_owned()];
    let mut report = String::from("variant,code_bytes,min_cycles,mean_cycles,max_cycles,calls\n");
    for optimized in [false, true] {
        let mut native = Native::new(
            MEASURE,
            &roots,
            optimized,
            include_str!("fixtures/leaf_inline_handwritten_6502.s"),
        );
        assert_eq!(
            native.symbols["hand_measure_end"] - native.symbols["hand_measure"],
            10
        );
        let program = c99::compile(MEASURE, &[], &roots, optimized).unwrap();
        let mut baseline = std::env::var_os("EIGHTBIT_LEAF_BASELINE_COMPILER").map(|path| {
            let source = native.directory.join("baseline.c");
            let assembly = native.directory.join("baseline.s");
            fs::write(&source, MEASURE).unwrap();
            let mut cmd = Command::new(path);
            cmd.arg("--whole-program").arg("--entry").arg("measure");
            if !optimized {
                cmd.arg("--no-opt");
            }
            execute(cmd.arg(source).arg(&assembly));
            Native::assembly(program, fs::read_to_string(assembly).unwrap(), "")
        });
        let mut current_cycles = 0;
        let mut baseline_cycles = 0;
        for (entry, variant) in [
            ("measure", if optimized { "optimized" } else { "raw" }),
            ("hand_measure", "handwritten"),
        ] {
            let mut min = u64::MAX;
            let mut max = 0;
            let mut total = 0;
            for value in 0u8..=255 {
                assert_eq!(
                    native.call_as(entry, "measure", &[u32::from(value)]),
                    u32::from(value.wrapping_add(7))
                );
                let cycles = native.cpu.last_cycles();
                min = min.min(cycles);
                max = max.max(cycles);
                total += cycles;
            }
            let size = if entry == "measure" {
                native.symbols["generated_end"] - native.origin
            } else {
                10
            };
            report.push_str(&format!(
                "{variant},{size},{min},{},{max},256\n",
                total / 256
            ));
            if entry == "measure" {
                current_cycles = total;
            }
        }
        if let Some(old) = &mut baseline {
            let mut min = u64::MAX;
            let mut max = 0;
            for value in 0u8..=255 {
                assert_eq!(
                    old.call("measure", &[u32::from(value)]),
                    u32::from(value.wrapping_add(7))
                );
                let cycles = old.cpu.last_cycles();
                min = min.min(cycles);
                max = max.max(cycles);
                baseline_cycles += cycles;
            }
            let size = old.symbols["generated_end"] - old.origin;
            let variant = if optimized {
                "baseline_optimized"
            } else {
                "baseline_raw"
            };
            report.push_str(&format!(
                "{variant},{size},{min},{},{max},256\n",
                baseline_cycles / 256
            ));
            if optimized {
                assert!(native.symbols["generated_end"] - native.origin < size);
                assert!(current_cycles < baseline_cycles);
            }
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/leaf-inline-costs.csv");
    fs::write(&path, &report).unwrap();
    eprintln!("{report}Costs: {}", path.display());
}
