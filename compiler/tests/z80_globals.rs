//! Independent tests for reuse of ordinary global reads.
//! Nonvolatile reads may disappear; stores and volatile observations may not.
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
uint8_t output[64],observed[8];volatile uint8_t devices[8];
uint8_t disabled,sample,command;uint16_t word;int8_t signed_value;
typedef struct {uint8_t x,y;int8_t direction;uint8_t active;} Sensor;
Sensor sensors[2];
void meter(void){uint8_t selected;if(disabled!=0u){command=0u;return;}if(sample>=200u)selected=16u;else if(sample>=150u)selected=8u;else if(sample>=100u)selected=4u;else if(sample>=50u)selected=2u;else selected=1u;command=(uint8_t)((command&224u)|selected);}
uint16_t disjoint(void){uint16_t before=word;output[0]=9u;return (uint16_t)(before+word);}
void partial(uint8_t high,uint8_t value){uint16_t before=word;uint8_t *p=(uint8_t*)&word;p[(uint8_t)(high&1u)]=value;observed[0]=(uint8_t)before;observed[1]=(uint8_t)(before>>8);observed[2]=(uint8_t)word;observed[3]=(uint8_t)(word>>8);}
uint16_t signed_partial(uint8_t value){int8_t before=signed_value;*(uint8_t*)&signed_value=value;return (uint16_t)((int16_t)before+(int16_t)signed_value);}
void alias_byte(uint8_t choose,uint8_t value){uint16_t before=word;uint8_t *p=choose!=0u?&sensors[0].x:(uint8_t*)&word;*p=value;observed[0]=(uint8_t)before;observed[1]=(uint8_t)(before>>8);observed[2]=(uint8_t)word;observed[3]=sensors[0].x;}
void poke(uint8_t value){word=(uint16_t)((uint16_t)value+0x1200u);sensors[0].x=value;}
uint16_t call_change(uint8_t value){uint16_t before=word;poke(value);observed[0]=(uint8_t)before;observed[1]=(uint8_t)(before>>8);return word;}
uint8_t join(uint8_t choose){uint8_t before=sensors[0].x;if(choose!=0u)output[1]=3u;else output[1]=4u;return (uint8_t)(before+sensors[0].x);}
uint8_t join_mutate(uint8_t choose){uint8_t before=sensors[0].x;if(choose!=0u)sensors[0].x=(uint8_t)(before+7u);else sensors[1].x=(uint8_t)(before+9u);return (uint8_t)(before+sensors[0].x);}
uint8_t loop(uint8_t count){uint8_t sum=0u;while(count!=0u){uint8_t before=sensors[0].x;++sensors[0].x;sum=(uint8_t)(sum+before+sensors[0].x);--count;}return sum;}
uint16_t volatile_case(uint8_t value){uint8_t a=devices[0],b=devices[0];devices[0]=value;return (uint16_t)((uint16_t)a+b+devices[0]);}
"#;
const ROOTS: [&str; 11] = [
    "meter",
    "disjoint",
    "partial",
    "signed_partial",
    "alias_byte",
    "poke",
    "call_change",
    "join",
    "join_mutate",
    "loop",
    "volatile_case",
];
fn directory() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "z80-globals-{}-{}",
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
                global_reuse: retention,
                variable_shifts: false,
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
    fn hand(&mut self, source: &str, origin: u16) -> usize {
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
        let image = fs::read(binary).unwrap();
        self.cpu.add_code(&image, origin);
        image.len()
    }
    fn used_ram(&self) -> u16 {
        // The manifest's ram_bytes includes padding up to the page-aligned
        // code origin. Compare actual storage, as the native cost guard does.
        self.labels["__cc8b_ram_end"] - self.labels["__cc8b_ram_origin"]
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
fn init(n: &mut Native, seed: u16) {
    n.reset_data();
    n.region("word", 2).copy_from_slice(&seed.to_le_bytes());
    n.region("signed_value", 1)[0] = seed as u8;
    for (i, b) in n.region("sensors", 8).iter_mut().enumerate() {
        *b = (seed as u8).wrapping_add(i as u8 * 11);
    }
    n.region("disabled", 1)[0] = 0;
    n.region("sample", 1)[0] = seed as u8;
    n.region("command", 1)[0] = 0xE7;
}
fn captured(n: &Native, result: u32) -> Vec<u8> {
    let mut out = n.capture(result);
    out.extend_from_slice(n.data("word", 2));
    out.extend_from_slice(n.data("sensors", 8));
    out.extend_from_slice(n.data("signed_value", 1));
    out.extend_from_slice(n.data("command", 1));
    out
}
fn writes(cpu: &Cpu) -> Vec<Access> {
    cpu.accesses
        .iter()
        .copied()
        .filter(|a| matches!(a, Access::Write { .. }))
        .collect()
}
#[test]
fn meter_thresholds_match_hand_assembly_and_hosts() {
    let mut old = Native::source(true, false);
    let mut new = Native::source(true, true);
    // Shift a one-bit mask up once per crossed threshold. The hand reference
    // reads the sample once and shares one output sequence across all bands.
    let hand = format!(
        "org 0xD800
        ld a,({disabled})
        and a
        jr z,enabled
        xor a
        ld ({command}),a
        ret
    enabled:
        ld a,({sample})
        ld b,1
        cp 50
        jr c,store_mask
        sla b
        cp 100
        jr c,store_mask
        sla b
        cp 150
        jr c,store_mask
        sla b
        cp 200
        jr c,store_mask
        sla b
    store_mask:
        ld a,({command})
        and 224
        or b
        ld ({command}),a
        ret",
        disabled = new.labels["disabled"],
        command = new.labels["command"],
        sample = new.labels["sample"]
    );
    assert_eq!(new.hand(&hand, 0xD800), 50);
    for n in [&mut old, &mut new] {
        n.cpu.trace(n.labels["sample"], 1);
        n.cpu.trace(n.labels["command"], 1);
    }
    let mut stream = vec![];
    let mut reads = [0usize; 2];
    let mut cycles = [0u64; 3];
    for disabled in [0u8, 1] {
        for sample in 0..=255u8 {
            for command in 0..=255u8 {
                let selected = if sample >= 200 {
                    16
                } else if sample >= 150 {
                    8
                } else if sample >= 100 {
                    4
                } else if sample >= 50 {
                    2
                } else {
                    1
                };
                let expected = if disabled != 0 {
                    0
                } else {
                    (command & 224) | selected
                };
                stream.push(expected);
                for (i, n) in [&mut old, &mut new].into_iter().enumerate() {
                    n.region("disabled", 1)[0] = disabled;
                    n.region("sample", 1)[0] = sample;
                    n.region("command", 1)[0] = command;
                    n.call("meter", &[]);
                    cycles[i] += n.cpu.cycles;
                    assert_eq!(n.data("command", 1), [expected]);
                    reads[i]+=n.cpu.accesses.iter().filter(|access|matches!(access,Access::Read{address,..}if*address==n.labels["sample"])).count();
                    assert_eq!(
                        writes(&n.cpu),
                        [Access::Write {
                            address: n.labels["command"],
                            value: expected
                        }]
                    );
                }
                new.region("command", 1)[0] = command;
                new.cpu.call(0xD800).unwrap();
                cycles[2] += new.cpu.cycles;
                assert_eq!(new.data("command", 1), [expected]);
            }
        }
    }
    assert!(
        reads[1] < reads[0],
        "global reuse did not reduce threshold reads: {reads:?}"
    );
    assert!(new.code <= old.code);
    assert!(cycles[1] < cycles[0]);
    eprintln!(
        "meter {} -> {} CODE bytes; sample reads {} -> {} over 131072 cases; handwritten 50B",
        old.size("meter"),
        new.size("meter"),
        reads[0],
        reads[1]
    );
    eprintln!("meter total cycles baseline/generated/hand {cycles:?}");
    hosts(&format!("{SOURCE}\n#include <stdio.h>\nint main(void){{for(uint16_t d=0;d<2;d++)for(uint16_t x=0;x<256;x++)for(uint16_t c=0;c<256;c++){{disabled=(uint8_t)d;sample=(uint8_t)x;command=(uint8_t)c;meter();putchar(command);}}return 0;}}"),&stream);
}
#[derive(Clone, Copy)]
enum Case {
    Disjoint,
    Partial(u8, u8),
    Signed(u8),
    Alias(u8, u8),
    Call(u8),
    Join(u8),
    Mutate(u8),
    Loop(u8),
    Volatile(u8),
}
fn cases() -> Vec<Case> {
    let mut cases = vec![Case::Disjoint];
    for value in [0, 1, 127, 128, 255] {
        for high in [0, 1] {
            cases.push(Case::Partial(high, value));
            cases.push(Case::Alias(high, value));
        }
        cases.push(Case::Signed(value));
        cases.push(Case::Call(value));
        cases.push(Case::Volatile(value));
    }
    for choose in [0, 1] {
        cases.push(Case::Join(choose));
        cases.push(Case::Mutate(choose));
    }
    for count in [0, 1, 2, 3, 7, 31, 255] {
        cases.push(Case::Loop(count));
    }
    cases
}
#[test]
fn fields_partial_aliases_calls_cfg_and_volatile_reads_match_both_host_compilers() {
    let seeds = [
        0u16, 1, 127, 128, 255, 256, 0x1234, 0x7FFF, 0x8000, 0xABCD, 0xFFFF,
    ];
    let mut expected = vec![];
    for frontend in [false, true] {
        let mut old = Native::source(frontend, false);
        let mut new = Native::source(frontend, true);
        let mut stream = vec![];
        for n in [&mut old, &mut new] {
            for name in [
                "devices",
                "output",
                "observed",
                "word",
                "sensors",
                "signed_value",
            ] {
                let size = match name {
                    "devices" | "observed" | "sensors" => 8,
                    "output" => 64,
                    "word" => 2,
                    _ => 1,
                };
                n.cpu.trace(n.labels[name], size);
            }
        }
        for seed in seeds {
            for case in cases() {
                init(&mut old, seed);
                init(&mut new, seed);
                let (name, args) = match case {
                    Case::Disjoint => ("disjoint", vec![]),
                    Case::Partial(h, v) => ("partial", vec![h.into(), v.into()]),
                    Case::Signed(v) => ("signed_partial", vec![v.into()]),
                    Case::Alias(c, v) => ("alias_byte", vec![c.into(), v.into()]),
                    Case::Call(v) => ("call_change", vec![v.into()]),
                    Case::Join(c) => ("join", vec![c.into()]),
                    Case::Mutate(c) => ("join_mutate", vec![c.into()]),
                    Case::Loop(c) => ("loop", vec![c.into()]),
                    Case::Volatile(v) => ("volatile_case", vec![v.into()]),
                };
                let a = old.call(name, &args);
                let b = new.call(name, &args);
                assert_eq!(
                    captured(&old, a),
                    captured(&new, b),
                    "{name}{args:?} seed{seed:X} frontend{frontend}"
                );
                assert_eq!(
                    writes(&old.cpu),
                    writes(&new.cpu),
                    "store sequence {name}{args:?}"
                );
                if let Case::Volatile(value) = case {
                    let addr = new.labels["devices"];
                    let trace=new.cpu.accesses.iter().copied().filter(|a|matches!(a,Access::Read{address,..}|Access::Write{address,..}if *address==addr)).collect::<Vec<_>>();
                    assert_eq!(
                        trace,
                        [
                            Access::Read {
                                address: addr,
                                value: 1
                            },
                            Access::Read {
                                address: addr,
                                value: 1
                            },
                            Access::Write {
                                address: addr,
                                value
                            },
                            Access::Read {
                                address: addr,
                                value
                            }
                        ]
                    );
                }
                stream.extend(captured(&new, b));
            }
        }
        if expected.is_empty() {
            expected = stream;
        } else {
            assert_eq!(stream, expected);
        }
    }
    let driver = r#"
#include <stdio.h>
static void init(uint16_t seed){for(uint8_t i=0;i<64;i++)output[i]=(uint8_t)(i*29u+7u);for(uint8_t i=0;i<8;i++){observed[i]=204u;devices[i]=(uint8_t)(i*3u+1u);((uint8_t*)sensors)[i]=(uint8_t)((uint8_t)seed+i*11u);}word=seed;signed_value=(int8_t)(uint8_t)seed;disabled=0;sample=(uint8_t)seed;command=231;}
static void emit(uint16_t result){fwrite(output,1,64,stdout);fwrite(observed,1,8,stdout);for(uint8_t i=0;i<8;i++)putchar(devices[i]);putchar((uint8_t)result);putchar((uint8_t)(result>>8));putchar((uint8_t)word);putchar((uint8_t)(word>>8));fwrite(sensors,1,8,stdout);putchar((uint8_t)signed_value);putchar(command);}
int main(void){const uint16_t seeds[]={0,1,127,128,255,256,0x1234,0x7FFF,0x8000,0xABCD,0xFFFF};const uint8_t values[]={0,1,127,128,255},counts[]={0,1,2,3,7,31,255};for(uint8_t s=0;s<11;s++){uint16_t seed=seeds[s];init(seed);emit(disjoint());for(uint8_t v=0;v<5;v++){for(uint8_t h=0;h<2;h++){init(seed);partial(h,values[v]);emit(0);init(seed);alias_byte(h,values[v]);emit(0);}init(seed);emit(signed_partial(values[v]));init(seed);emit(call_change(values[v]));init(seed);emit(volatile_case(values[v]));}for(uint8_t c=0;c<2;c++){init(seed);emit(join(c));init(seed);emit(join_mutate(c));}for(uint8_t c=0;c<7;c++){init(seed);emit(loop(counts[c]));}}return 0;}
"#;
    hosts(&format!("{SOURCE}{driver}"), &expected);
}

/// Keep direct IR tests separate from C front-end simplification. IR snapshots
/// are mutable storage, so a syntactically repeated ValueId is not SSA.
struct IrBuilder {
    values: Vec<c99::ir::ValueType>,
    instructions: Vec<c99::ir::Inst>,
    parameters: Vec<c99::ir::Local>,
}
impl IrBuilder {
    fn new(parameter_sizes: &[u16]) -> Self {
        Self {
            values: vec![],
            instructions: vec![],
            parameters: parameter_sizes
                .iter()
                .enumerate()
                .map(|(i, &size)| c99::ir::Local {
                    name: format!("arg{i}"),
                    size,
                    alignment: 1,
                    volatile: false,
                })
                .collect(),
        }
    }
    fn value(
        &mut self,
        ty: c99::ir::ValueType,
        instruction: impl FnOnce(usize) -> c99::ir::Inst,
    ) -> usize {
        let dst = self.values.len();
        self.values.push(ty);
        self.instructions.push(instruction(dst));
        dst
    }
    fn address(&mut self, address: c99::ir::Address) -> usize {
        self.value(c99::ir::ValueType::WORD, |dst| c99::ir::Inst::Address {
            dst,
            address,
        })
    }
    fn global(&mut self, name: &str) -> usize {
        self.address(c99::ir::Address::Global(name.into()))
    }
    fn constant(&mut self, ty: c99::ir::ValueType, value: u32) -> usize {
        self.value(ty, |dst| c99::ir::Inst::Const { dst, value })
    }
    fn load(&mut self, ty: c99::ir::ValueType, address: usize) -> usize {
        self.value(ty, |dst| c99::ir::Inst::Load {
            dst,
            address,
            volatile: false,
        })
    }
    fn store(&mut self, address: usize, src: usize) {
        self.instructions.push(c99::ir::Inst::Store {
            address,
            src,
            volatile: false,
        });
    }
    fn binary(
        &mut self,
        ty: c99::ir::ValueType,
        op: c99::ir::Binary,
        lhs: usize,
        rhs: usize,
    ) -> usize {
        self.value(ty, |dst| c99::ir::Inst::Binary { dst, op, lhs, rhs })
    }
    fn program(mut self, result: usize) -> c99::ir::Program {
        use c99::ir::*;
        self.instructions.push(Inst::Return(Some(result)));
        let params = (0..self.parameters.len()).collect();
        Program {
            objects: ["g", "h", "out"]
                .map(|name| Object {
                    placement: Default::default(),
                    name: name.into(),
                    data: vec![0; 8],
                    relocations: vec![],
                    read_only: false,
                    alignment: 1,
                })
                .to_vec(),
            functions: vec![Function {
                name: "probe".into(),
                params,
                return_type: Some(self.values[result]),
                locals: self.parameters,
                values: self.values,
                instructions: self.instructions,
            }],
            roots: vec!["probe".into()],
        }
    }
}
fn scalar(size: u16) -> c99::ir::ValueType {
    c99::ir::ValueType {
        size,
        signed: false,
    }
}
fn scalar_mask(size: u16) -> u32 {
    if size == 4 {
        u32::MAX
    } else {
        (1u32 << (size * 8)) - 1
    }
}
fn put(n: &mut Native, name: &str, value: u32, size: usize) {
    n.region(name, size)
        .copy_from_slice(&value.to_le_bytes()[..size]);
}

#[test]
fn mutable_and_address_taken_snapshots_cannot_back_global_facts() {
    use c99::ir::*;
    for size in [1, 2, 4] {
        let ty = scalar(size);
        for kind in 0..5 {
            let mut ir = IrBuilder::new(&[]);
            let address = ir.global("g");
            let captured = if kind >= 3 {
                let value = ir.constant(ty, 0x1122_3344 & scalar_mask(size));
                ir.store(address, value);
                value
            } else {
                ir.load(ty, address)
            };
            let mutation = 0xA5F0_C379 & scalar_mask(size);
            match kind {
                0 | 3 => ir.instructions.push(Inst::Const {
                    dst: captured,
                    value: mutation,
                }),
                1 | 4 => {
                    let pointer = ir.address(Address::Value(captured));
                    let value = ir.constant(ty, mutation);
                    ir.store(pointer, value);
                }
                2 => ir.instructions.push(Inst::Address {
                    dst: address,
                    address: Address::Global("h".into()),
                }),
                _ => unreachable!(),
            }
            let after = ir.load(ty, address);
            let program = ir.program(after);
            for reuse in [false, true] {
                let mut native = Native::program(&program, reuse);
                for seed in [
                    0,
                    1,
                    0x7F,
                    0x80,
                    0xFF,
                    0x1234,
                    0xFFFF,
                    0x1234_5678,
                    0x8000_0000,
                    u32::MAX,
                ] {
                    put(&mut native, "g", seed, size as usize);
                    put(&mut native, "h", !seed, size as usize);
                    let expected = match kind {
                        2 => !seed,
                        3 | 4 => 0x1122_3344,
                        _ => seed,
                    } & scalar_mask(size);
                    assert_eq!(
                        native.call("probe", &[]),
                        expected,
                        "kind{kind} size{size} reuse{reuse} seed{seed:X}; {}",
                        native.dir.display()
                    );
                }
            }
        }
    }
}

#[test]
fn cfg_joins_require_a_capture_on_every_path_and_preserve_global_mutations() {
    use c99::ir::*;
    for kind in 0..4 {
        let mut ir = IrBuilder::new(&[1]);
        let arg = ir.address(Address::Local(0));
        let condition = ir.load(ValueType::BYTE, arg);
        let g = ir.global("g");
        let h = ir.global("h");
        ir.instructions.push(Inst::Branch {
            condition,
            yes: 1,
            no: 2,
        });
        ir.instructions.push(Inst::Label(1));
        let captured = ir.load(ValueType::BYTE, g);
        ir.instructions.push(Inst::Jump(3));
        ir.instructions.push(Inst::Label(2));
        match kind {
            0 => {}
            1 => {
                ir.load(ValueType::BYTE, g);
            }
            2 => {
                let value = ir.constant(ValueType::BYTE, 0xD3);
                ir.store(g, value);
            }
            3 => ir.instructions.push(Inst::Load {
                dst: captured,
                address: h,
                volatile: false,
            }),
            _ => unreachable!(),
        }
        ir.instructions.push(Inst::Label(3));
        let after = ir.load(ValueType::BYTE, g);
        let program = ir.program(after);
        for reuse in [false, true] {
            let mut native = Native::program(&program, reuse);
            for seed in 0..=255u8 {
                // Alternate the taken and bypassed path, leaving stale RAM in
                // the earlier capture as an additional dominance adversary.
                for choose in [1u32, 0] {
                    put(&mut native, "g", seed.into(), 1);
                    put(&mut native, "h", u32::from(!seed), 1);
                    let expected = if kind == 2 && choose == 0 { 0xD3 } else { seed };
                    assert_eq!(
                        native.call("probe", &[choose]),
                        u32::from(expected),
                        "kind{kind} choose{choose} seed{seed} reuse{reuse}"
                    );
                }
            }
        }
    }
}

#[test]
fn unknown_pointer_writes_and_fills_invalidate_all_overlapping_global_widths() {
    use c99::ir::*;
    for size in [1, 2, 4] {
        for fill in [false, true] {
            let ty = scalar(size);
            let mut ir = IrBuilder::new(&[2, 1]);
            let ptr_arg = ir.address(Address::Local(0));
            let ptr = ir.load(ValueType::WORD, ptr_arg);
            let value_arg = ir.address(Address::Local(1));
            let value = ir.load(ValueType::BYTE, value_arg);
            let g = ir.global("g");
            let before = ir.load(ty, g);
            let out = ir.global("out");
            ir.store(out, before);
            if fill {
                let count = ir.constant(ValueType::WORD, 2);
                ir.instructions.push(Inst::Fill {
                    address: ptr,
                    value,
                    count,
                });
            } else {
                ir.store(ptr, value);
            }
            let after = ir.load(ty, g);
            let program = ir.program(after);
            for reuse in [false, true] {
                let mut native = Native::program(&program, reuse);
                for offset in 0..=5u16 {
                    for value in [0u8, 1, 127, 128, 255] {
                        let mut bytes = [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0];
                        native.region("g", 8).copy_from_slice(&bytes);
                        let pointer = native.labels["g"] + offset;
                        let result = native.call("probe", &[u32::from(pointer), value.into()]);
                        assert_eq!(native.data("out", size as usize), &bytes[..size as usize]);
                        bytes[offset as usize] = value;
                        if fill {
                            bytes[offset as usize + 1] = value;
                        }
                        let expected =
                            u32::from_le_bytes(bytes[..4].try_into().unwrap()) & scalar_mask(size);
                        assert_eq!(
                            result, expected,
                            "size{size} fill{fill} offset{offset} value{value} reuse{reuse}"
                        );
                        assert_eq!(native.data("g", 8), bytes);
                    }
                }
            }
        }
    }
}

#[test]
fn a_reexecuted_loop_definition_is_not_a_permanent_memory_snapshot() {
    use c99::ir::*;
    let mut ir = IrBuilder::new(&[1]);
    let count_address = ir.address(Address::Local(0));
    let count = ir.load(ValueType::BYTE, count_address);
    let g = ir.global("g");
    let h = ir.global("h");
    let out = ir.global("out");
    let one = ir.constant(ValueType::BYTE, 1);
    let sum = ir.constant(ValueType::BYTE, 0);
    ir.instructions.push(Inst::Label(1));
    ir.instructions.push(Inst::Branch {
        condition: count,
        yes: 2,
        no: 3,
    });
    ir.instructions.push(Inst::Label(2));
    let before = ir.load(ValueType::BYTE, g);
    let old_h = ir.load(ValueType::BYTE, h);
    ir.store(h, before);
    let incremented = ir.binary(ValueType::BYTE, Binary::Add, before, one);
    ir.store(g, incremented);
    let current = ir.load(ValueType::BYTE, g);
    ir.instructions.push(Inst::Binary {
        dst: sum,
        op: Binary::Add,
        lhs: sum,
        rhs: old_h,
    });
    ir.instructions.push(Inst::Binary {
        dst: sum,
        op: Binary::Add,
        lhs: sum,
        rhs: current,
    });
    ir.instructions.push(Inst::Binary {
        dst: count,
        op: Binary::Sub,
        lhs: count,
        rhs: one,
    });
    ir.instructions.push(Inst::Jump(1));
    ir.instructions.push(Inst::Label(3));
    ir.store(out, sum);
    let program = ir.program(sum);
    for reuse in [false, true] {
        let mut native = Native::program(&program, reuse);
        for seed in 0..=255u8 {
            for count in [0u8, 1, 2, 3, 7, 31, 255] {
                put(&mut native, "g", seed.into(), 1);
                put(&mut native, "h", u32::from(!seed), 1);
                let (mut g, mut h, mut expected) = (seed, !seed, 0u8);
                for _ in 0..count {
                    let before = g;
                    let old_h = h;
                    h = before;
                    g = g.wrapping_add(1);
                    expected = expected.wrapping_add(old_h).wrapping_add(g);
                }
                assert_eq!(
                    native.call("probe", &[count.into()]),
                    u32::from(expected),
                    "seed{seed} count{count} reuse{reuse}"
                );
                assert_eq!(native.data("g", 1), [g]);
                assert_eq!(native.data("h", 1), [h]);
            }
        }
    }
}

#[test]
fn bypassed_non_rematerialized_pointer_recipes_do_not_prove_global_addresses() {
    use c99::ir::*;
    let mut ir = IrBuilder::new(&[1]);
    let arg = ir.address(Address::Local(0));
    let condition = ir.load(ValueType::BYTE, arg);
    let g = ir.global("g");
    let one = ir.constant(ValueType::WORD, 1);
    let exact = ir.binary(ValueType::WORD, Binary::Add, g, one);
    ir.instructions.push(Inst::Branch {
        condition,
        yes: 1,
        no: 2,
    });
    ir.instructions.push(Inst::Label(1));
    // The commuted expression has the same mathematical address when it runs,
    // but unlike the normal global+constant form it occupies snapshot RAM.
    let pointer = ir.binary(ValueType::WORD, Binary::Add, one, g);
    ir.instructions.push(Inst::Label(2));
    let first = ir.load(ValueType::BYTE, exact);
    let out = ir.global("out");
    ir.store(out, first);
    let second = ir.load(ValueType::BYTE, pointer);
    let program = ir.program(second);
    for reuse in [false, true] {
        let error = z80::backend::emit_with_options(
            &program,
            z80::backend::EmitOptions {
                global_reuse: reuse,
                variable_shifts: false,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("before definition on every path"), "{error}");
    }
}

fn pressure_program(clobber_a: bool) -> (c99::ir::Program, usize, usize) {
    use c99::ir::*;
    let mut ir = IrBuilder::new(&[]);
    let g = ir.global("g");
    let captured = ir.load(ValueType::BYTE, g);
    let out = ir.global("out");
    ir.store(out, captured);
    let h = ir.global("h");
    let four = ir.constant(ValueType::WORD, 4);
    let h4 = ir.binary(ValueType::WORD, Binary::Add, h, four);
    let wide = scalar(4);
    let left = ir.load(wide, h);
    let right = ir.load(wide, h4);
    let sum = ir.binary(wide, Binary::Add, left, right);
    let out4 = ir.binary(ValueType::WORD, Binary::Add, out, four);
    ir.store(out4, sum);
    if clobber_a {
        // A holds g across the pair arithmetic. Force a genuine spill
        // choice by requiring another value in A before the final read.
        let one = ir.constant(ValueType::WORD, 1);
        let out1 = ir.binary(ValueType::WORD, Binary::Add, out, one);
        let marker = ir.constant(ValueType::BYTE, 42);
        ir.store(out1, marker);
    }
    let after = ir.load(ValueType::BYTE, g);
    (ir.program(after), captured, after)
}

#[test]
fn disjoint_stores_can_preserve_a_global_without_a_longer_frame() {
    let (program, _, _) = pressure_program(false);
    let mut baseline = Native::program(&program, false);
    let mut delivered = Native::program(&program, true);
    assert_eq!(delivered.code + 3, baseline.code);
    assert_eq!(delivered.used_ram(), baseline.used_ram());
    for seed in 0..=255u8 {
        for n in [&mut baseline, &mut delivered] {
            n.region("g", 8).fill(seed);
            put(n, "h", u32::from(seed), 4);
            n.region("h", 8)[4..].copy_from_slice(&(!u32::from(seed)).to_le_bytes());
            assert_eq!(n.call("probe", &[]), u32::from(seed));
            assert_eq!(n.data("out", 8)[4..], [255; 4]);
        }
    }
}

#[test]
fn measured_global_reuse_falls_back_when_retained_snapshots_increase_native_cost() {
    use c99::ir::*;
    let (program, captured, after) = pressure_program(true);
    // Explicit candidate is deliberately constructed only to measure the
    // lifetime tradeoff. The delivered pass must decide by native cost.
    let mut candidate = program.clone();
    let load = candidate.functions[0]
        .instructions
        .iter_mut()
        .find(|i| matches!(i,Inst::Load{dst,..}if*dst==after))
        .unwrap();
    *load = Inst::Copy {
        dst: after,
        src: captured,
    };
    let mut baseline = Native::program(&program, false);
    let mut retained = Native::program(&candidate, false);
    let mut delivered = Native::program(&program, true);
    eprintln!(
        "global reuse live-range candidate: CODE {}/{}/{}, RAM {}/{}/{} baseline/candidate/delivered",
        baseline.code, retained.code, delivered.code,
        baseline.used_ram(), retained.used_ram(), delivered.used_ram()
    );
    assert!(
        retained.code > baseline.code || retained.used_ram() > baseline.used_ram(),
        "fixture no longer creates native cost pressure"
    );
    assert_eq!(
        (delivered.code, delivered.used_ram()),
        (baseline.code, baseline.used_ram())
    );
    for seed in [0u32, 1, 127, 128, 255, 0x12345678, u32::MAX] {
        for n in [&mut baseline, &mut retained, &mut delivered] {
            n.region("g", 8).fill(seed as u8);
            put(n, "h", seed, 4);
            n.region("h", 8)[4..].copy_from_slice(&(!seed).to_le_bytes());
            assert_eq!(n.call("probe", &[]), seed & 255);
            assert_eq!(n.data("out", 8)[4..], [255, 255, 255, 255]);
        }
    }
}

#[test]
fn absolute_and_wrapping_rom_based_writes_cannot_keep_stale_global_facts() {
    use c99::ir::*;
    for wrapped in [false, true] {
        for reuse in [false, true] {
            let mut offset = 0u16;
            let mut attempts = 0;
            let mut native = loop {
                let mut ir = IrBuilder::new(&[]);
                let g = ir.global("g");
                let before = ir.load(ValueType::WORD, g);
                let out = ir.global("out");
                ir.store(out, before);
                let constant = ir.constant(ValueType::WORD, offset.into());
                let pointer = if wrapped {
                    let rom = ir.global("rom");
                    ir.binary(ValueType::WORD, Binary::Add, rom, constant)
                } else {
                    constant
                };
                let value = ir.constant(ValueType::BYTE, 0xC3);
                ir.store(pointer, value);
                let after = ir.load(ValueType::WORD, g);
                let mut program = ir.program(after);
                program.objects.push(Object {
                    placement: Default::default(),
                    name: "rom".into(),
                    data: vec![0x77; 8],
                    relocations: vec![],
                    read_only: true,
                    alignment: 1,
                });
                let n = Native::program(&program, reuse);
                let needed = if wrapped {
                    n.labels["g"].wrapping_add(1).wrapping_sub(n.labels["rom"])
                } else {
                    n.labels["g"] + 1
                };
                if offset == needed {
                    break n;
                }
                offset = needed;
                attempts += 1;
                assert!(attempts < 5, "address calibration did not converge");
            };
            for seed in [0u16, 1, 0x7FFF, 0x8000, 0xBEEF, 0xFFFF] {
                put(&mut native, "g", seed.into(), 2);
                assert_eq!(
                    native.call("probe", &[]),
                    u32::from((seed & 255) | 0xC300),
                    "wrapped{wrapped} reuse{reuse}"
                );
                assert_eq!(native.data("out", 2), seed.to_le_bytes());
            }
        }
    }
}

#[test]
fn costly_function_does_not_veto_profitable_global_reuse_in_another_function() {
    let mut program = c99::compile(SOURCE, &[], &["meter".into()], true).unwrap();
    let (pressure, _, _) = pressure_program(true);
    program.objects.extend(pressure.objects);
    program.functions.extend(pressure.functions);
    program.roots.extend(pressure.roots);
    let mut old = Native::program(&program, false);
    let mut new = Native::program(&program, true);
    assert_eq!(
        new.size("probe"),
        old.size("probe"),
        "costly function must retain its baseline body"
    );
    assert!(
        new.size("meter") < old.size("meter"),
        "profitable meter rewrite must survive"
    );
    assert!(new.used_ram() <= old.used_ram());
    assert!(new.code < old.code);
    eprintln!(
        "mixed global reuse CODE {} -> {}; meter {} -> {}, pressure {} -> {}",
        old.code,
        new.code,
        old.size("meter"),
        new.size("meter"),
        old.size("probe"),
        new.size("probe")
    );
    for seed in 0..=255u8 {
        for n in [&mut old, &mut new] {
            n.region("g", 8).fill(seed);
            put(n, "h", u32::from(seed), 4);
            n.region("h", 8)[4..].copy_from_slice(&(!u32::from(seed)).to_le_bytes());
            assert_eq!(n.call("probe", &[]), u32::from(seed));
            assert_eq!(n.data("out", 8)[4..], [255, 255, 255, 255]);
            n.region("disabled", 1)[0] = 0;
            n.region("sample", 1)[0] = seed;
            n.region("command", 1)[0] = 0xE7;
            n.call("meter", &[]);
            let mask = if seed >= 200 {
                16
            } else if seed >= 150 {
                8
            } else if seed >= 100 {
                4
            } else if seed >= 50 {
                2
            } else {
                1
            };
            assert_eq!(n.data("command", 1), [224 | mask]);
        }
    }
}
