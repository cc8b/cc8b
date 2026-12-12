//! Independent byte/pointer execution for Z80 register/address retention.
//! Includes host C, hand assembly, observable aliases and public ABI boundaries.
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99, z80};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
use z80_support::{Access, Cpu};
static NEXT: AtomicUsize = AtomicUsize::new(0);
const SOURCE: &str = r#"
#include <cc8b.h>
uint8_t output[64], observed[8];
volatile uint8_t devices[8];
static void frequency(uint8_t *out,uint16_t value) {
 uint8_t low=(uint8_t)value, high=(uint8_t)(value>>8);
 out[0]=low;out[1]=(uint8_t)((low<<4)|(low>>4));
 out[2]=high;out[3]=(uint8_t)((high<<4)|(high>>4));
}
void format(uint16_t value){frequency(output+5,value);}
void format_again(uint16_t value){frequency(output+21,value);}
uint8_t step(uint8_t offset){output[offset]=(uint8_t)(output[offset]-1u);return (uint8_t)(output[offset]==0u);}
void aliases(uint8_t a,uint8_t b,uint8_t value){
 uint8_t before=output[a]; output[b]=value;
 observed[0]=before;observed[1]=output[a];
 output[a]=(uint8_t)(before+1u);observed[2]=output[b];
}
static uint8_t touch(uint8_t *p,uint8_t value){uint8_t before=*p;*p=value;return before;}
uint16_t local_call(uint8_t value){
 uint8_t local[4]={value,(uint8_t)(value+1u),(uint8_t)(value+2u),(uint8_t)(value+3u)};
 uint8_t before=local[1];uint8_t old=touch(local+1,(uint8_t)(value^165u));
 observed[0]=before;observed[1]=old;observed[2]=local[1];
 return (uint16_t)(((uint16_t)local[0]<<8)|local[3]);
}
static void scan(uint8_t *p,uint8_t count){uint8_t sum=0u;while(count!=0u){uint8_t *saved=p;sum=(uint8_t)(sum+*saved);*p=count;++p;--count;}observed[0]=sum;observed[1]=count;}
void loop_case(uint8_t start,uint8_t count){scan(output+start,count);}
void loop_again(uint8_t start,uint8_t count){scan(output+start,count);}
void volatile_case(uint8_t which,uint8_t value){
 uint8_t before;devices[0]=value;before=devices[0];devices[(uint8_t)(which&7u)]=(uint8_t)(value+1u);
 observed[0]=before;observed[1]=devices[0];observed[2]=devices[(uint8_t)(which&7u)];
}
"#;
const ROOTS: [&str; 8] = [
    "format",
    "format_again",
    "step",
    "aliases",
    "local_call",
    "loop_case",
    "loop_again",
    "volatile_case",
];
fn directory() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "z80-address-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&p).unwrap();
    p
}
fn field(s: &str, key: &str) -> usize {
    s.lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix(&format!("\"{key}\": "))
                .map(|v| v.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    labels: BTreeMap<String, u16>,
    widths: BTreeMap<String, Vec<usize>>,
    results: BTreeMap<String, usize>,
    code: usize,
    dir: PathBuf,
}
impl Native {
    fn source(optimize: bool, retention: bool) -> Self {
        let roots = ROOTS.map(str::to_owned);
        let p = c99::compile(SOURCE, &[], &roots, optimize).unwrap();
        Self::program(&p, retention)
    }
    fn program(p: &c99::ir::Program, retention: bool) -> Self {
        let assembly = z80::backend::emit_with_options(
            p,
            z80::backend::EmitOptions {
                address_retention: retention,
                branch_fusion: false,
                ..Default::default()
            },
        )
        .unwrap();
        let dir = directory();
        let binary = dir.join("program.bin");
        z80::link::build(&assembly, &binary, &p.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let mut cpu = Cpu::new(
            &fs::read(&binary).unwrap(),
            field(&manifest, "rom_origin") as u16,
        );
        let origin = field(&manifest, "ram_origin");
        let length = field(&manifest, "ram_bytes");
        cpu.allow_memory(origin as u16, length);
        cpu.memory[origin..origin + length].fill(0);
        let data = fs::read(binary.with_extension("data.bin")).unwrap();
        let start = field(&manifest, "data_origin");
        cpu.memory[start..start + data.len()].copy_from_slice(&data);
        let labels = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .map(|l| {
                let w = l.split_whitespace().collect::<Vec<_>>();
                (
                    w[2].trim_start_matches('.').to_owned(),
                    u16::from_str_radix(w[1], 16).unwrap(),
                )
            })
            .collect();
        let widths = p
            .functions
            .iter()
            .map(|f| {
                (
                    f.name.clone(),
                    f.params
                        .iter()
                        .map(|&p| f.locals[p].size as usize)
                        .collect(),
                )
            })
            .collect();
        let results = p
            .functions
            .iter()
            .map(|f| (f.name.clone(), f.return_type.map_or(0, |t| t.size as usize)))
            .collect();
        Self {
            cpu,
            labels,
            widths,
            results,
            code: field(&manifest, "code_bytes"),
            dir,
        }
    }
    fn args(&mut self, name: &str, args: &[u32]) {
        for (i, (&value, &width)) in args.iter().zip(&self.widths[name]).enumerate() {
            let at = self.labels[&format!("{name}__arg{i}")] as usize;
            self.cpu.memory[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
        }
    }
    fn call(&mut self, name: &str, args: &[u32]) -> u32 {
        self.args(name, args);
        self.cpu
            .call(self.labels[name])
            .unwrap_or_else(|e| panic!("{name}{args:?}: {e}; {}", self.dir.display()));
        self.result(name)
    }
    fn result(&self, name: &str) -> u32 {
        let width = self.results[name];
        if width == 0 {
            return 0;
        }
        let at = self.labels[&format!("{name}__result")] as usize;
        let mut out = [0; 4];
        out[..width].copy_from_slice(&self.cpu.memory[at..at + width]);
        u32::from_le_bytes(out)
    }
    fn data(&self, name: &str, size: usize) -> &[u8] {
        let at = self.labels[name] as usize;
        &self.cpu.memory[at..at + size]
    }
    fn reset_data(&mut self) {
        for (i, b) in self.region("output", 64).iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(29).wrapping_add(7);
        }
        self.region("observed", 8).fill(0xCC);
        for (i, b) in self.region("devices", 8).iter_mut().enumerate() {
            *b = i as u8 * 3 + 1;
        }
    }
    fn region(&mut self, name: &str, size: usize) -> &mut [u8] {
        let at = self.labels[name] as usize;
        &mut self.cpu.memory[at..at + size]
    }
    fn capture(&self, result: u32) -> Vec<u8> {
        let mut out = self.data("output", 64).to_vec();
        out.extend_from_slice(self.data("observed", 8));
        out.extend_from_slice(self.data("devices", 8));
        out.extend_from_slice(&(result as u16).to_le_bytes());
        out
    }
    fn hand(&mut self, source: &str, origin: u16) {
        let path = self.dir.join(format!("hand-{origin}.asm"));
        let binary = path.with_extension("bin");
        fs::write(&path, source).unwrap();
        let r = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
            .arg("--bin")
            .arg(&path)
            .arg(&binary)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        self.cpu.add_code(&fs::read(binary).unwrap(), origin);
    }
    fn size(&self, name: &str) -> usize {
        let start = self.labels[&format!("__eb_fn_{name}")];
        let end = self
            .labels
            .iter()
            .filter(|(n, a)| n.starts_with("__eb_fn_") && **a > start)
            .map(|(_, a)| *a)
            .min()
            .unwrap_or(self.labels["__cc8b_code_end"]);
        (end - start) as usize
    }
}
fn hosts(source: &str, expected: &[u8]) {
    let dir = directory();
    let path = dir.join("host.c");
    fs::write(&path, source).unwrap();
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|c| {
            Command::new(c).arg("--version").output().is_ok_and(|r| {
                r.status.success() && !String::from_utf8_lossy(&r.stdout).contains("clang")
            })
        })
        .expect("GNU GCC required");
    for (i, cc) in ["clang", gcc].into_iter().enumerate() {
        let binary = dir.join(format!("host{i}"));
        let r = Command::new(cc)
            .args(["-std=c99", "-O2", "-I"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
            .arg(&path)
            .arg("-o")
            .arg(&binary)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let r = Command::new(binary).output().unwrap();
        assert!(r.status.success());
        assert_eq!(r.stdout, expected, "host {cc}");
    }
}
#[test]
fn every_frequency_preserves_four_bytes_and_matches_same_abi_hand_code() {
    let mut old = Native::source(true, false);
    let mut new = Native::source(true, true);
    let hand="org 0xD800\nld a,e\nld (hl),a\ninc hl\nrrca\nrrca\nrrca\nrrca\nld (hl),a\ninc hl\nld a,d\nld (hl),a\ninc hl\nrrca\nrrca\nrrca\nrrca\nld (hl),a\nret\n";
    let entry = new.labels["__eb_fn_frequency"];
    let output = new.labels["output"] + 5;
    new.hand(hand, 0xD800);
    for (address, target) in [(0xE000, entry), (0xE020, 0xD800)] {
        let [lo, hi] = output.to_le_bytes();
        let [tl, th] = target.to_le_bytes();
        new.cpu
            .add_code(&[0x21, lo, hi, 0x11, 0, 0, 0xcd, tl, th, 0xC9], address);
    }
    new.cpu.trace(output, 4);
    let mut expected_stream = vec![];
    let mut costs = None;
    for value in 0..=65535u16 {
        let [low, high] = value.to_le_bytes();
        let expected = [low, low.rotate_left(4), high, high.rotate_left(4)];
        expected_stream.extend_from_slice(&expected);
        old.call("format", &[u32::from(value)]);
        assert_eq!(&old.data("output", 64)[5..9], expected);
        for wrapper in [0xE000u16, 0xE020] {
            new.cpu.memory[wrapper as usize + 4] = low;
            new.cpu.memory[wrapper as usize + 5] = high;
            new.cpu.call(wrapper).unwrap();
            assert_eq!(&new.data("output", 64)[5..9], expected);
            assert_eq!(
                new.cpu.accesses,
                expected
                    .iter()
                    .enumerate()
                    .map(|(i, &value)| Access::Write {
                        address: output + i as u16,
                        value
                    })
                    .collect::<Vec<_>>()
            );
            if wrapper == 0xE000 {
                if let Some(cost) = costs {
                    assert_eq!(new.cpu.cycles - 47, cost);
                }
                costs = Some(new.cpu.cycles - 47);
            } else {
                assert_eq!(new.cpu.cycles - 47, 96);
            }
        }
    }
    assert!(new.size("frequency") <= old.size("frequency"));
    eprintln!(
        "frequency helper {} -> {} bytes, delivered {}T, hand18B/96T; totalCODE {} -> {}",
        old.size("frequency"),
        new.size("frequency"),
        costs.unwrap(),
        old.code,
        new.code
    );
    hosts(&format!("{SOURCE}\n#include <stdio.h>\nint main(void){{for(uint32_t v=0;v<65536u;v++){{format((uint16_t)v);fwrite(output+5,1,4,stdout);}}return 0;}}"),&expected_stream);
}
#[test]
fn decrement_all_bytes_matches_memory_decrement_reference() {
    for frontend in [false, true] {
        let mut old = Native::source(frontend, false);
        let mut new = Native::source(frontend, true);
        let hand=format!("org 0xD900\nld a,({})\nld l,a\nld h,0\nld de,{}\nadd hl,de\ndec (hl)\nld a,0\njr nz,done\ninc a\ndone:\nld ({}),a\nret\n",new.labels["step__arg0"],new.labels["output"],new.labels["step__result"]);
        new.hand(&hand, 0xD900);
        for index in [0u8, 1, 31, 63] {
            for value in 0..=255u8 {
                for n in [&mut old, &mut new] {
                    n.reset_data();
                    n.region("output", 64)[index as usize] = value;
                }
                let a = old.call("step", &[u32::from(index)]);
                let b = new.call("step", &[u32::from(index)]);
                assert_eq!(a, u32::from(value == 1));
                assert_eq!(a, b);
                assert_eq!(old.data("output", 64), new.data("output", 64));
                new.reset_data();
                new.region("output", 64)[index as usize] = value;
                new.cpu.call(0xD900).unwrap();
                assert_eq!(new.result("step"), a);
                assert_eq!(new.data("output", 64), old.data("output", 64));
            }
        }
    }
}
#[derive(Clone, Copy)]
enum Case {
    Alias(u8, u8, u8),
    Local(u8),
    Loop(u8, u8),
    Volatile(u8, u8),
}
fn cases() -> Vec<Case> {
    let mut out = vec![];
    for a in 0..8 {
        for b in 0..8 {
            for value in [0, 1, 127, 255] {
                out.push(Case::Alias(a, b, value));
            }
        }
    }
    for value in 0..=255 {
        out.push(Case::Local(value));
    }
    for start in [0, 1, 7, 15] {
        for count in [0, 1, 2, 8, 16] {
            out.push(Case::Loop(start, count));
        }
    }
    for which in 0..8 {
        for value in [0, 7, 128, 255] {
            out.push(Case::Volatile(which, value));
        }
    }
    out
}
#[test]
fn aliases_local_pointer_calls_loops_and_volatile_order_match_hosts() {
    let mut expected = vec![];
    for frontend in [false, true] {
        let mut old = Native::source(frontend, false);
        let mut new = Native::source(frontend, true);
        let mut stream = vec![];
        let io = new.labels["devices"];
        new.cpu.trace(io, 8);
        old.cpu.trace(old.labels["devices"], 8);
        for case in cases() {
            old.reset_data();
            new.reset_data();
            let (name, args) = match case {
                Case::Alias(a, b, v) => ("aliases", vec![u32::from(a), u32::from(b), u32::from(v)]),
                Case::Local(v) => ("local_call", vec![u32::from(v)]),
                Case::Loop(s, c) => ("loop_case", vec![u32::from(s), u32::from(c)]),
                Case::Volatile(i, v) => ("volatile_case", vec![u32::from(i), u32::from(v)]),
            };
            let a = old.call(name, &args);
            let b = new.call(name, &args);
            assert_eq!(
                old.capture(a),
                new.capture(b),
                "{name}{args:?} frontend{frontend}"
            );
            assert_eq!(old.cpu.accesses, new.cpu.accesses);
            if let Case::Volatile(i, v) = case {
                let after = if i == 0 { v.wrapping_add(1) } else { v };
                assert_eq!(
                    new.cpu.accesses,
                    [
                        Access::Write {
                            address: io,
                            value: v
                        },
                        Access::Read {
                            address: io,
                            value: v
                        },
                        Access::Write {
                            address: io + u16::from(i),
                            value: v.wrapping_add(1)
                        },
                        Access::Read {
                            address: io,
                            value: after
                        },
                        Access::Read {
                            address: io + u16::from(i),
                            value: v.wrapping_add(1)
                        }
                    ]
                );
            }
            stream.extend(new.capture(b));
        }
        if expected.is_empty() {
            expected = stream;
        } else {
            assert_eq!(stream, expected);
        }
    }
    let driver = r#"
#include <stdio.h>
static void init(void){for(uint8_t i=0;i<64;i++)output[i]=(uint8_t)(i*29u+7u);for(uint8_t i=0;i<8;i++){observed[i]=204u;devices[i]=(uint8_t)(i*3u+1u);}}
static void emit(uint16_t result){fwrite(output,1,64,stdout);fwrite(observed,1,8,stdout);for(uint8_t i=0;i<8;i++)putchar(devices[i]);putchar((uint8_t)result);putchar((uint8_t)(result>>8));}
int main(void){const uint8_t values[]={0,1,127,255},starts[]={0,1,7,15},counts[]={0,1,2,8,16},volatile_values[]={0,7,128,255};for(uint8_t a=0;a<8;a++)for(uint8_t b=0;b<8;b++)for(uint8_t v=0;v<4;v++){init();aliases(a,b,values[v]);emit(0);}for(uint16_t v=0;v<256;v++){init();emit(local_call((uint8_t)v));}for(uint8_t s=0;s<4;s++)for(uint8_t c=0;c<5;c++){init();loop_case(starts[s],counts[c]);emit(0);}for(uint8_t i=0;i<8;i++)for(uint8_t v=0;v<4;v++){init();volatile_case(i,volatile_values[v]);emit(0);}return 0;}
"#;
    hosts(&format!("{SOURCE}{driver}"), &expected);
}
fn public_parameter_alias_program(wide: bool) -> c99::ir::Program {
    use c99::ir::*;
    let data = if wide {
        ValueType::WORD
    } else {
        ValueType::BYTE
    };
    let f = Function {
        name: "probe".into(),
        params: vec![0, 1],
        return_type: Some(ValueType::WORD),
        locals: vec![
            Local {
                name: "pointer".into(),
                size: 2,
                alignment: 1,
                volatile: false,
            },
            Local {
                name: "value".into(),
                size: data.size,
                alignment: 1,
                volatile: false,
            },
            Local {
                name: "neighbor".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            },
        ],
        values: vec![
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::WORD,
            ValueType::WORD,
            ValueType::WORD,
            data,
            ValueType::BYTE,
            ValueType::BYTE,
            ValueType::WORD,
            ValueType::WORD,
            ValueType::WORD,
            ValueType::WORD,
            ValueType::WORD,
        ],
        instructions: vec![
            Inst::Address {
                dst: 0,
                address: Address::Local(2),
            },
            Inst::Const { dst: 1, value: 9 },
            Inst::Store {
                address: 0,
                src: 1,
                volatile: false,
            },
            Inst::Address {
                dst: 2,
                address: Address::Local(0),
            },
            Inst::Load {
                dst: 3,
                address: 2,
                volatile: false,
            },
            Inst::Address {
                dst: 4,
                address: Address::Local(1),
            },
            Inst::Load {
                dst: 5,
                address: 4,
                volatile: false,
            },
            Inst::Load {
                dst: 6,
                address: 0,
                volatile: false,
            },
            Inst::Store {
                address: 3,
                src: 5,
                volatile: false,
            },
            Inst::Load {
                dst: 7,
                address: 0,
                volatile: false,
            },
            Inst::Cast {
                dst: 8,
                src: 6,
                boolean: false,
            },
            Inst::Const { dst: 9, value: 8 },
            Inst::Binary {
                dst: 10,
                op: Binary::Shl,
                lhs: 8,
                rhs: 9,
            },
            Inst::Cast {
                dst: 11,
                src: 7,
                boolean: false,
            },
            Inst::Binary {
                dst: 12,
                op: Binary::Or,
                lhs: 10,
                rhs: 11,
            },
            Inst::Return(Some(12)),
        ],
    };
    Program {
        objects: vec![],
        functions: vec![f],
        roots: vec!["probe".into()],
    }
}
#[test]
fn public_formal_addresses_and_overwide_aliases_observe_neighboring_locals() {
    for wide in [false, true] {
        let p = public_parameter_alias_program(wide);
        let mut old = Native::program(&p, false);
        let mut new = Native::program(&p, true);
        for value in [0, 1, 0x7F, 0x80, 0xFF, 0x0100, 0xBEEF, 0xFFFF] {
            for n in [&mut old, &mut new] {
                let neighbor = n.labels["__eb_local_probe_2"];
                let pointer = if wide {
                    assert_eq!(neighbor, n.labels["probe__arg1"] + 2);
                    neighbor - 1
                } else {
                    neighbor
                };
                let result = n.call("probe", &[u32::from(pointer), value]);
                let expected = 0x900 | if wide { value >> 8 } else { value & 255 };
                assert_eq!(
                    result,
                    expected,
                    "wide={wide}, value={value:X}, {}",
                    n.dir.display()
                );
            }
        }
    }
}
fn numeric_parameter_program(target: u16, depth: usize, wrapped: bool) -> c99::ir::Program {
    use c99::ir::*;
    let copies = (0..8)
        .map(|n| format!("output[{n}]=table[(uint8_t)(base+{n}u)];"))
        .collect::<String>();
    let source=format!("#include <cc8b.h>\nconst uint8_t table[256]={{{}}};uint8_t output[8];static void copy(uint8_t base){{{copies}}}void run(void){{copy(0u);}}",(0..256).map(|n|n.to_string()).collect::<Vec<_>>().join(","));
    let mut p = c99::compile(&source, &[], &["run".into()], true).unwrap();
    let f = p.functions.iter_mut().find(|f| f.name == "copy").unwrap();
    let first = f.values.len();
    if depth == 0 {
        f.values.extend([
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::WORD,
            ValueType::WORD,
        ]);
        let mut prefix = if wrapped {
            vec![
                Inst::Address {
                    dst: first + 2,
                    address: Address::Global("table".into()),
                },
                Inst::Const {
                    dst: first + 3,
                    value: u32::from(target),
                },
                Inst::Binary {
                    dst: first,
                    op: Binary::Add,
                    lhs: first + 2,
                    rhs: first + 3,
                },
            ]
        } else {
            vec![Inst::Const {
                dst: first,
                value: u32::from(target),
            }]
        };
        prefix.extend([
            Inst::Const {
                dst: first + 1,
                value: 255,
            },
            Inst::Store {
                address: first,
                src: first + 1,
                volatile: false,
            },
        ]);
        f.instructions.splice(0..0, prefix);
    } else {
        f.instructions.insert(
            0,
            Inst::Call {
                dst: None,
                function: "poison0".into(),
                args: vec![],
            },
        );
        for level in 0..depth {
            let instructions = if level + 1 < depth {
                vec![
                    Inst::Call {
                        dst: None,
                        function: format!("poison{}", level + 1),
                        args: vec![],
                    },
                    Inst::Return(None),
                ]
            } else {
                let mut code = if wrapped {
                    vec![
                        Inst::Address {
                            dst: 2,
                            address: Address::Global("table".into()),
                        },
                        Inst::Const {
                            dst: 3,
                            value: u32::from(target),
                        },
                        Inst::Binary {
                            dst: 0,
                            op: Binary::Add,
                            lhs: 2,
                            rhs: 3,
                        },
                    ]
                } else {
                    vec![Inst::Const {
                        dst: 0,
                        value: u32::from(target),
                    }]
                };
                code.extend([
                    Inst::Const { dst: 1, value: 255 },
                    Inst::Store {
                        address: 0,
                        src: 1,
                        volatile: false,
                    },
                    Inst::Return(None),
                ]);
                code
            };
            p.functions.push(Function {
                name: format!("poison{level}"),
                params: vec![],
                return_type: None,
                locals: vec![],
                values: vec![
                    ValueType::WORD,
                    ValueType::BYTE,
                    ValueType::WORD,
                    ValueType::WORD,
                ],
                instructions,
            });
        }
    }
    p
}
#[test]
fn numeric_and_wrapped_writes_cannot_leave_stale_callsite_parameter_facts() {
    for depth in [0, 1, 3] {
        for wrapped in [false, true] {
            for retention in [false, true] {
                let mut target = 0u16;
                let mut n = Native::program(
                    &numeric_parameter_program(target, depth, wrapped),
                    retention,
                );
                for _ in 0..10 {
                    let parameter = n.labels["__eb_local_copy_0"];
                    let required = if wrapped {
                        parameter.wrapping_sub(n.labels["table"])
                    } else {
                        parameter
                    };
                    if required == target {
                        break;
                    }
                    target = required;
                    n = Native::program(
                        &numeric_parameter_program(target, depth, wrapped),
                        retention,
                    );
                }
                let parameter = n.labels["__eb_local_copy_0"];
                assert_eq!(
                    if wrapped {
                        n.labels["table"].wrapping_add(target)
                    } else {
                        target
                    },
                    parameter
                );
                n.call("run", &[]);
                assert_eq!(
                    n.data("output", 8),
                    [255, 0, 1, 2, 3, 4, 5, 6],
                    "depth={depth}, wrapped={wrapped}, retention={retention}: {}",
                    n.dir.display()
                );
            }
        }
    }
}
fn loop_parameter_program(target: u16) -> c99::ir::Program {
    use c99::ir::*;
    let copies = (0..8)
        .map(|n| format!("output[{n}]=table[(uint8_t)(base+{n}u)];"))
        .collect::<String>();
    let source=format!("#include <cc8b.h>\nconst uint8_t table[256]={{{}}};uint8_t output[8];static void copy(uint8_t base){{{copies}}}void run(void){{copy(0u);}}",(0..256).map(|n|n.to_string()).collect::<Vec<_>>().join(","));
    let mut p = c99::compile(&source, &[], &["run".into()], true).unwrap();
    let root = p.functions.iter_mut().find(|f| f.name == "run").unwrap();
    for i in &mut root.instructions {
        if let Inst::Call { function, .. } = i {
            if function == "copy" {
                *function = "repeat".into();
            }
        }
    }
    p.functions.push(Function {
        name: "repeat".into(),
        params: vec![0],
        locals: vec![
            Local {
                name: "base".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            },
            Local {
                name: "count".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            },
        ],
        return_type: None,
        values: vec![
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::BYTE,
            ValueType::BYTE,
            ValueType::BYTE,
        ],
        instructions: vec![
            Inst::Address {
                dst: 0,
                address: Address::Local(1),
            },
            Inst::Const { dst: 1, value: 2 },
            Inst::Store {
                address: 0,
                src: 1,
                volatile: false,
            },
            Inst::Label(0),
            Inst::Address {
                dst: 2,
                address: Address::Local(0),
            },
            Inst::Load {
                dst: 3,
                address: 2,
                volatile: false,
            },
            Inst::Call {
                dst: None,
                function: "copy".into(),
                args: vec![3],
            },
            Inst::Const {
                dst: 4,
                value: u32::from(target),
            },
            Inst::Const { dst: 5, value: 255 },
            Inst::Store {
                address: 4,
                src: 5,
                volatile: false,
            },
            Inst::Load {
                dst: 6,
                address: 0,
                volatile: false,
            },
            Inst::Const { dst: 7, value: 1 },
            Inst::Binary {
                dst: 8,
                op: Binary::Sub,
                lhs: 6,
                rhs: 7,
            },
            Inst::Store {
                address: 0,
                src: 8,
                volatile: false,
            },
            Inst::Branch {
                condition: 8,
                yes: 0,
                no: 1,
            },
            Inst::Label(1),
            Inst::Return(None),
        ],
    });
    p
}
#[test]
fn late_loop_write_invalidates_formal_facts_at_an_earlier_callsite() {
    for retention in [false, true] {
        let mut target = 0u16;
        let mut n = Native::program(&loop_parameter_program(target), retention);
        for _ in 0..10 {
            let required = n.labels["__eb_local_repeat_0"];
            if required == target {
                break;
            }
            target = required;
            n = Native::program(&loop_parameter_program(target), retention);
        }
        assert_eq!(target, n.labels["__eb_local_repeat_0"]);
        n.call("run", &[]);
        assert_eq!(n.data("output", 8), [255, 0, 1, 2, 3, 4, 5, 6]);
    }
}
