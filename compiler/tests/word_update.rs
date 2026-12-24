//! Direct word/long updates against independent modular arithmetic, two host C
//! compilers, guarded raw/optimized 6502, and identical-ABI handwritten kernels.
mod support;
use eightbit_c::c99::{self, ir::Program};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
const EXTERNAL: usize = 0x8000;
const SOURCE: &str = r#"
#include <stdint.h>
uint16_t words[3];
uint32_t longs[3];
volatile uint16_t device16;
volatile uint32_t device32;
void inc16(void){++words[1];}
void dec16(void){--words[1];}
void inc32(void){++longs[1];}
void dec32(void){--longs[1];}
void edges(void){++words[0];--words[2];++longs[0];--longs[2];}
void commuted16(void){words[1]=1u+words[1];}
void commuted32(void){longs[1]=1ul+longs[1];}
uint16_t preinc16(void){return ++words[1];}
uint16_t postinc16(void){return words[1]++;}
uint16_t predec16(void){return --words[1];}
uint16_t postdec16(void){return words[1]--;}
uint32_t preinc32(void){return ++longs[1];}
uint32_t postinc32(void){return longs[1]++;}
uint32_t predec32(void){return --longs[1];}
uint32_t postdec32(void){return longs[1]--;}
uint16_t saved16(void){uint16_t saved=words[1];++words[1];return saved;}
uint32_t saved32(void){uint32_t saved=longs[1];--longs[1];return saved;}
uint16_t alias16(uint8_t *p){uint16_t saved=words[1];*p=0x5au;words[1]=(uint16_t)(saved+1u);return saved;}
uint32_t alias32(uint8_t *p){uint32_t saved=longs[1];*p=0x5au;longs[1]=saved-1ul;return saved;}
uint16_t branch16(uint8_t n){if(n)++words[1];else --words[1];return words[1];}
uint32_t branch32(uint8_t n){if(n)++longs[1];else --longs[1];return longs[1];}
uint16_t local16(uint16_t n){uint16_t v=n;++v;return v;}
uint32_t local32(uint32_t n){uint32_t v=n;--v;return v;}
uint16_t adjacent16(uint16_t n){++words[1];return (uint16_t)(n+257u);}
uint32_t adjacent32(uint32_t n){--longs[1];return n-0x01010101ul;}
void volatile16(void){++device16;}
void volatile32(void){--device32;}
void loadvolatile16(void){words[1]=(uint16_t)(*(volatile uint16_t *)&words[1]+1u);}
void loadvolatile32(void){longs[1]=*(volatile uint32_t *)&longs[1]-1ul;}
void storevolatile16(void){*(volatile uint16_t *)&words[1]=(uint16_t)(words[1]+1u);}
void storevolatile32(void){*(volatile uint32_t *)&longs[1]=longs[1]-1ul;}
void numeric16(void){++*(uint16_t *)0x8000u;}
void numeric32(void){--*(uint32_t *)0x8000u;}
void indirect16(uint16_t *p){++*p;}
void indirect32(uint32_t *p){--*p;}
void different16(void){words[1]=(uint16_t)(words[0]+1u);}
void different32(void){longs[1]=longs[0]-1ul;}
"#;
fn run(command: &mut Command) -> Vec<u8> {
    let r = command.output().unwrap();
    assert!(
        r.status.success(),
        "{command:?}: {}{}",
        String::from_utf8_lossy(&r.stdout),
        String::from_utf8_lossy(&r.stderr)
    );
    r.stdout
}
fn directory(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "target/word-update-{}-{}-{name}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&p).unwrap();
    p
}
fn number(s: &str, name: &str) -> usize {
    s.lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|n| n.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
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
    assembly: String,
    directory: PathBuf,
}
impl Native {
    fn new(optimized: bool) -> Self {
        Self::program(c99::compile(SOURCE, &[], &[], optimized).unwrap(), None)
    }
    fn program(program: Program, override_assembly: Option<String>) -> Self {
        c99::verify::verify(&program).unwrap();
        let mut assembly =
            override_assembly.unwrap_or_else(|| c99::backend::emit(&program).unwrap());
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
        assembly.push_str("\n.export test_words,test_longs,test_device16,test_device32\ntest_words=__eb_obj_words\ntest_longs=__eb_obj_longs\ntest_device16=__eb_obj_device16\ntest_device32=__eb_obj_device32\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(include_str!("fixtures/word_update_handwritten_6502.s"));
        let directory = directory("native");
        let bin = directory.join("program.bin");
        c99::link::build(&assembly, &bin, &program.roots).unwrap();
        let manifest = fs::read_to_string(bin.with_extension("json")).unwrap();
        let origin = number(&manifest, "rom_origin");
        let symbols = fs::read_to_string(bin.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|l| {
                let f: Vec<_> = l.split_whitespace().collect();
                (f.len() == 3 && f[0] == "al").then(|| {
                    (
                        f[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(f[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let bytes = fs::read(&bin).unwrap();
        assert!(origin + bytes.len() < EXTERNAL);
        let mut cpu = Cpu::new(&bytes, origin as u16);
        cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        cpu.memory[0x200..origin].fill(0);
        let data = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        cpu.allow_user_memory(EXTERNAL as u16, 8).unwrap();
        Self {
            cpu,
            symbols,
            abi,
            assembly,
            directory,
        }
    }
    fn address(&self, name: &str) -> usize {
        usize::from(self.symbols[name])
    }
    fn write(&mut self, address: usize, value: u32, width: usize) {
        self.cpu.memory[address..address + width].copy_from_slice(&value.to_le_bytes()[..width]);
    }
    fn read(&self, address: usize, width: usize) -> u32 {
        let mut b = [0; 4];
        b[..width].copy_from_slice(&self.cpu.memory[address..address + width]);
        u32::from_le_bytes(b)
    }
    fn reset(&mut self, value: u32) {
        let w = self.address("test_words");
        let l = self.address("test_longs");
        for (i, v) in [0xa35a, value & 65535, 0x6c91].into_iter().enumerate() {
            self.write(w + i * 2, v, 2);
        }
        for (i, v) in [0x91e3b75a, value, 0x6cf2478d].into_iter().enumerate() {
            self.write(l + i * 4, v, 4);
        }
        self.write(self.address("test_device16"), value, 2);
        self.write(self.address("test_device32"), value, 4);
        self.write(EXTERNAL, value, 4);
        self.write(EXTERNAL + 4, 0x825eb791, 4);
    }
    fn call(&mut self, name: &str, args: &[u32]) -> u32 {
        let abi = self.abi[name].clone();
        assert_eq!(args.len(), abi.args.len());
        for (i, (&value, &width)) in args.iter().zip(&abi.args).enumerate() {
            self.write(self.address(&format!("{name}__arg{i}")), value, width);
        }
        self.cpu
            .call(self.symbols[name], &[])
            .unwrap_or_else(|e| panic!("{name} {args:?}: {e}; {}", self.directory.display()));
        if abi.result == 0 {
            0
        } else {
            self.read(self.address(&format!("{name}__result")), abi.result)
        }
    }
    fn arrays(&self) -> Vec<u8> {
        let mut b =
            self.cpu.memory[self.address("test_words")..self.address("test_words") + 6].to_vec();
        b.extend_from_slice(
            &self.cpu.memory[self.address("test_longs")..self.address("test_longs") + 12],
        );
        b
    }
    fn body(&self, name: &str) -> &str {
        self.assembly
            .split(&format!("__eb_fn_{name}:\n"))
            .nth(1)
            .unwrap()
            .split("__eb_fn_")
            .next()
            .unwrap()
            .split("\n.export test_words")
            .next()
            .unwrap()
    }
}
fn expected_arrays(value: u32, width: usize, result: u32) -> Vec<u8> {
    let words = if width == 2 { result } else { value & 65535 };
    let longs = if width == 4 { result } else { value };
    [0xa35au16, words as u16, 0x6c91]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .chain(
            [0x91e3b75au32, longs, 0x6cf2478d]
                .into_iter()
                .flat_map(u32::to_le_bytes),
        )
        .collect()
}
fn wide_values() -> Vec<u32> {
    let mut s: BTreeSet<u32> = (0..=65535u32)
        .map(|low| ((low ^ 0xa55a) << 16) | low)
        .collect();
    for shift in [0, 8, 16, 24] {
        for byte in 0..=255u32 {
            let prefix = byte << shift;
            for low in [0, (1u64 << shift).wrapping_sub(1) as u32] {
                s.insert(prefix | low);
                s.insert((prefix | low).wrapping_add(1));
                s.insert((prefix | low).wrapping_sub(1));
            }
        }
    }
    s.extend([0, 1, 0x7fffffff, 0x80000000, u32::MAX]);
    s.into_iter().collect()
}

#[test]
fn unknown_word_guard_keeps_zero_trip_wrap_and_device_write_order() {
    let extra = r#"
        uint16_t walk(uint16_t start, uint16_t end, uint16_t step) {
            while (start < end) {
                *(volatile uint8_t *)0x8000u = (uint8_t)start;
                start += step;
            }
            return start;
        }
    "#;
    let mut native = Native::program(
        c99::compile(&format!("{SOURCE}{extra}"), &[], &[], true).unwrap(),
        None,
    );
    for (mut pos, stop, step) in [
        (17u16, 17, 3),
        (0x100, 0xff, 1),
        (0xff, 0x100, 1),
        (0xfe, 0x512, 19),
        (7, 0x702, 256),
        (0xfffe, 0xffff, 0xaaab),
    ] {
        native.cpu.trace_user_memory(true);
        let actual = native.call("walk", &[pos.into(), stop.into(), step.into()]);
        let mut writes = Vec::new();
        while pos < stop {
            writes.push(MemoryAccess::Write {
                address: EXTERNAL as u16,
                value: pos as u8,
            });
            pos = pos.wrapping_add(step);
        }
        let accesses = native
            .cpu
            .memory_accesses()
            .iter()
            .copied()
            .filter(|op| match op {
                MemoryAccess::Read { address, .. } | MemoryAccess::Write { address, .. } => {
                    usize::from(*address) == EXTERNAL
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(accesses, writes);
        assert_eq!(actual, u32::from(pos));
        native.cpu.trace_user_memory(false);
    }
}

#[test]
fn aligned_adjustments_copy_low_lanes_and_keep_later_carries() {
    let extra = r#"
        uint32_t bank_add(uint32_t v) { return 0x00430000ul + v; }
        uint32_t bank_sub(uint32_t v) { return v - 0x00430000ul; }
        uint32_t interior_zero(uint32_t v) { return v + 0x34000100ul; }
        uint32_t reversed(uint32_t v) { return 0x00430000ul - v; }
        static uint8_t window(uint16_t v) {
            if (v < 0x3400u || v >= 0x3810u) return 11u;
            return (uint8_t)(v ^ (v >> 8));
        }
        uint8_t dispatch(uint16_t v) { return window((uint16_t)(v + 0x400u)); }
    "#;
    let p = c99::compile(&format!("{SOURCE}{extra}"), &[], &[], true).unwrap();
    let mut native = Native::program(p, None);
    for (name, op) in [("bank_add", "adc "), ("bank_sub", "sbc ")] {
        let body = native.body(name);
        assert!(body.matches(op).count() <= 2, "{name} {body}");
    }
    for v in wide_values() {
        assert_eq!(native.call("bank_add", &[v]), v.wrapping_add(0x00430000));
        assert_eq!(native.call("bank_sub", &[v]), v.wrapping_sub(0x00430000));
        assert_eq!(
            native.call("interior_zero", &[v]),
            v.wrapping_add(0x34000100)
        );
        assert_eq!(native.call("reversed", &[v]), 0x00430000u32.wrapping_sub(v));
    }
    for hi in 0..=255u16 {
        for lo in [0, 15, 16, 255] {
            let v = (hi << 8) | lo;
            let w = v.wrapping_add(0x400);
            let expected = if (0x3400..0x3810).contains(&w) {
                (w ^ (w >> 8)) & 255
            } else {
                11
            };
            assert_eq!(native.call("dispatch", &[v.into()]), u32::from(expected));
        }
    }
}

#[test]
fn top_lane_steps_wrap_without_touching_the_lower_bytes() {
    let extra = r#"
        void up_page(void) { words[1] += 256u; }
        void down_page(void) { words[1] -= 256u; }
        void up_bank(void) { longs[1] = 0x01000000ul + longs[1]; }
        void down_bank(void) { longs[1] -= 0x01000000ul; }
        void device_page(void) { device16 += 256u; }
        void device_bank(void) { device32 -= 0x01000000ul; }
        void not_page(void) { words[1] += 257u; }
    "#;
    let p = c99::compile(&format!("{SOURCE}{extra}"), &[], &[], true).unwrap();
    let mut native = Native::program(p, None);
    for (name, slot, size, add) in [
        ("up_page", "test_words", 2, true),
        ("down_page", "test_words", 2, false),
        ("up_bank", "test_longs", 4, true),
        ("down_bank", "test_longs", 4, false),
    ] {
        let opcode = if add { "inc " } else { "dec " };
        assert!(native.body(name).contains(opcode), "{}", native.body(name));
        let at = native.address(slot) + size;
        let shift = 8 * (size - 1);
        for hi in 0u32..=255 {
            for lo in [0, 1, 0x55, 0xaa, 0xff] {
                let lower = (lo * 0x010101) & ((1 << shift) - 1);
                native.write(at, (hi << shift) | lower, size);
                native.call(name, &[]);
                let expected = ((hi + if add { 1 } else { 255 }) & 255) << shift;
                assert_eq!(native.read(at, size), expected | lower, "{name} {hi} {lo}");
            }
        }
    }
    for name in ["device_page", "device_bank"] {
        let body = native.body(name);
        assert!(!body.contains("inc ") && !body.contains("dec "), "{body}");
    }
    let at = native.address("test_words") + 2;
    native.write(at, 0x12ff, 2);
    native.call("not_page", &[]);
    assert_eq!(native.read(at, 2), 0x1400);
}

#[test]
fn word_and_long_updates_preserve_all_values_snapshots_and_adjacent_arithmetic() {
    let wide = wide_values();
    let mut calls = 0;
    for optimized in [false, true] {
        let mut n = Native::new(optimized);
        for (width, values) in [(2, (0..=65535).collect::<Vec<_>>()), (4, wide.clone())] {
            let bits = width * 8;
            let mask = if width == 2 { 65535 } else { u32::MAX };
            for value in values {
                let inc = value.wrapping_add(1) & mask;
                let dec = value.wrapping_sub(1) & mask;
                for (prefix, change, returned) in [
                    ("inc", inc, 0),
                    ("dec", dec, 0),
                    ("commuted", inc, 0),
                    ("preinc", inc, inc),
                    ("postinc", inc, value),
                    ("predec", dec, dec),
                    ("postdec", dec, value),
                    ("saved", if width == 2 { inc } else { dec }, value),
                ] {
                    let name = format!("{prefix}{bits}");
                    n.reset(value);
                    assert_eq!(n.call(&name, &[]), returned, "{name} {value:08x}");
                    assert_eq!(n.arrays(), expected_arrays(value, width, change));
                    calls += 1;
                }
                for branch in [0, 1] {
                    n.reset(value);
                    let wanted = if branch == 0 { dec } else { inc };
                    assert_eq!(n.call(&format!("branch{bits}"), &[branch]), wanted);
                    assert_eq!(n.arrays(), expected_arrays(value, width, wanted));
                    calls += 1;
                }
                n.reset(value);
                assert_eq!(
                    n.call(&format!("local{bits}"), &[value]),
                    if width == 2 { inc } else { dec }
                );
                assert_eq!(n.arrays(), expected_arrays(value, width, value));
                calls += 1;
                n.reset(value);
                let wanted = if width == 2 {
                    value.wrapping_add(257) & mask
                } else {
                    value.wrapping_sub(0x01010101)
                };
                assert_eq!(n.call(&format!("adjacent{bits}"), &[value]), wanted);
                assert_eq!(
                    n.arrays(),
                    expected_arrays(value, width, if width == 2 { inc } else { dec })
                );
                calls += 1;
            }
        }
        n.reset(0x12345678);
        n.call("edges", &[]);
        assert_eq!(n.read(n.address("test_words"), 2), 0xa35b);
        assert_eq!(n.read(n.address("test_words") + 4, 2), 0x6c90);
        assert_eq!(n.read(n.address("test_longs"), 4), 0x91e3b75b);
        assert_eq!(n.read(n.address("test_longs") + 8, 4), 0x6cf2478c);
    }
    println!("{calls} guarded raw/optimized update/result/branch/local/adjacent cases; all65536 word values and{} long values",wide.len());
}
#[test]
fn aliases_volatile_numeric_and_indirect_paths_keep_snapshots_and_access_order() {
    for optimized in [false, true] {
        let mut n = Native::new(optimized);
        for value in [
            0,
            1,
            0xfe,
            0xff,
            0x100,
            0xfffe,
            0xffff,
            0x10000,
            0xffffff,
            0x80000000,
            u32::MAX,
        ] {
            for width in [2, 4] {
                let bits = width * 8;
                let mask = if width == 2 { 65535 } else { u32::MAX };
                let value = value & mask;
                let changed = if width == 2 {
                    value.wrapping_add(1) & mask
                } else {
                    value.wrapping_sub(1)
                };
                let base = n.address(if width == 2 {
                    "test_words"
                } else {
                    "test_longs"
                });
                for offset in 0..width * 3 {
                    n.reset(value);
                    let mut expected = n.arrays();
                    let array_offset = if width == 2 { 0 } else { 6 };
                    expected[array_offset + offset] = 0x5a;
                    expected[array_offset + width..array_offset + 2 * width]
                        .copy_from_slice(&changed.to_le_bytes()[..width]);
                    assert_eq!(
                        n.call(&format!("alias{bits}"), &[(base + offset) as u32]),
                        value
                    );
                    assert_eq!(n.arrays(), expected);
                }
                for prefix in [
                    "volatile",
                    "loadvolatile",
                    "storevolatile",
                    "numeric",
                    "indirect",
                ] {
                    let name = format!("{prefix}{bits}");
                    n.reset(value);
                    let at = match prefix {
                        "volatile" => n.address(&format!("test_device{bits}")),
                        "numeric" | "indirect" => EXTERNAL,
                        _ => base + width,
                    };
                    n.cpu.trace_user_memory(true);
                    n.call(
                        &name,
                        if prefix == "indirect" {
                            &[EXTERNAL as u32]
                        } else {
                            &[]
                        },
                    );
                    let trace: Vec<_> = n
                        .cpu
                        .memory_accesses()
                        .iter()
                        .copied()
                        .filter(|a| match a {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => {
                                (at..at + width).contains(&usize::from(*address))
                            }
                        })
                        .collect();
                    let mut expected: Vec<_> = (0..width)
                        .map(|i| MemoryAccess::Read {
                            address: (at + i) as u16,
                            value: value.to_le_bytes()[i],
                        })
                        .collect();
                    expected.extend((0..width).map(|i| MemoryAccess::Write {
                        address: (at + i) as u16,
                        value: changed.to_le_bytes()[i],
                    }));
                    assert_eq!(trace, expected, "{name} opt{optimized}");
                    assert_eq!(n.read(at, width), changed);
                    n.cpu.trace_user_memory(false);
                    assert!(
                        !n.body(&name).contains("    inc ") && !n.body(&name).contains("    dec "),
                        "{name}"
                    );
                }
                n.reset(value);
                let target = if width == 2 { 0xa35b } else { 0x91e3b759 };
                n.call(&format!("different{bits}"), &[]);
                assert_eq!(n.read(base + width, width), target);
                assert!(
                    !n.body(&format!("different{bits}")).contains("    inc ")
                        && !n.body(&format!("different{bits}")).contains("    dec ")
                );
            }
        }
    }
}
#[test]
fn full_extent_readonly_signed_and_repeated_definitions_are_not_fused() {
    use c99::ir::Inst;
    let source="#include <stdint.h>\nuint8_t small[4];const uint32_t ro[2]={0};int16_t signed16;int32_t signed32;\nvoid partial16(void){++*(uint16_t *)&small[3];}\nvoid partial32(void){--*(uint32_t *)&small[1];}\nvoid negative(void){++*((uint16_t *)&small-1);}\nvoid readonly(void){++*(uint32_t *)&ro;}\nvoid sign16(void){++signed16;}void sign32(void){--signed32;}\n";
    let p = c99::compile(source, &[], &[], true).unwrap();
    let a = c99::backend::emit(&p).unwrap();
    assert!(!a.contains("    inc ") && !a.contains("    dec "));
    for name in ["inc16", "dec32"] {
        let mut p = c99::compile(SOURCE, &[], &[], true).unwrap();
        let f = p.functions.iter_mut().find(|f| f.name == name).unwrap();
        let arithmetic = f
            .instructions
            .iter()
            .rev()
            .find(|i| matches!(i, Inst::Binary { .. }))
            .unwrap()
            .clone();
        let Inst::Binary { lhs, .. } = arithmetic else {
            unreachable!()
        };
        let load = f
            .instructions
            .iter()
            .find(|i| matches!(i,Inst::Load{dst,..}if *dst==lhs))
            .unwrap()
            .clone();
        let store = f
            .instructions
            .iter()
            .find(|i| matches!(i, Inst::Store { .. }))
            .unwrap()
            .clone();
        let end = f.instructions.len() - 1;
        f.instructions.splice(end..end, [load, arithmetic, store]);
        let mut n = Native::program(p, None);
        assert!(!n.body(name).contains("    inc ") && !n.body(name).contains("    dec "));
        for v in [0, 1, 0xff, 0xffff, 0xffffff, u32::MAX] {
            n.reset(v);
            n.call(name, &[]);
            let width = if name == "inc16" { 2 } else { 4 };
            let wanted = if width == 2 {
                v.wrapping_add(2) & 65535
            } else {
                v.wrapping_sub(2)
            };
            assert_eq!(n.arrays(), expected_arrays(v, width, wanted));
        }
    }
}
#[test]
fn handwritten_word_updates_match_exact_abi_bytes_and_dynamic_costs() {
    let mut n = Native::new(true);
    let mut baseline = std::env::var_os("EIGHTBIT_WORD_UPDATE_BASELINE_COMPILER").map(|compiler| {
        let d = directory("baseline");
        let source = d.join("source.c");
        let assembly = d.join("program.s");
        fs::write(&source, SOURCE).unwrap();
        run(Command::new(compiler)
            .arg("--whole-program")
            .arg(&source)
            .arg(&assembly));
        Native::program(
            c99::compile(SOURCE, &[], &[], true).unwrap(),
            Some(fs::read_to_string(assembly).unwrap()),
        )
    });
    for (name, next, width, bytes) in [
        ("inc16", "dec16", 2, 9),
        ("dec16", "inc32", 2, 12),
        ("inc32", "dec32", 4, 19),
        ("dec32", "edges", 4, 28),
    ] {
        let hand = format!("hand_{name}");
        assert_eq!(n.symbols[next] - n.symbols[name], bytes);
        assert_eq!(n.symbols[&format!("{hand}_end")] - n.symbols[&hand], bytes);
        let mut min = u64::MAX;
        let mut max = 0;
        let mut old_min = u64::MAX;
        let mut old_max = 0;
        for value in if width == 2 {
            (0..=65535).collect()
        } else {
            wide_values()
        } {
            let mask = if width == 2 { 65535 } else { u32::MAX };
            let wanted = if name.starts_with("inc") {
                value.wrapping_add(1) & mask
            } else {
                value.wrapping_sub(1) & mask
            };
            n.reset(value);
            n.call(name, &[]);
            let cycles = n.cpu.last_cycles();
            assert_eq!(n.arrays(), expected_arrays(value, width, wanted));
            n.reset(value);
            n.cpu.call(n.symbols[&hand], &[]).unwrap();
            assert_eq!(n.arrays(), expected_arrays(value, width, wanted));
            assert_eq!(cycles, n.cpu.last_cycles(), "{name} {value:08x}");
            min = min.min(cycles);
            max = max.max(cycles);
            if let Some(b) = &mut baseline {
                b.reset(value);
                b.call(name, &[]);
                assert_eq!(b.arrays(), expected_arrays(value, width, wanted));
                old_min = old_min.min(b.cpu.last_cycles());
                old_max = old_max.max(b.cpu.last_cycles());
            }
        }
        assert_eq!(
            (min, max),
            match name {
                "inc16" => (15, 20),
                "dec16" => (19, 24),
                "inc32" => (15, 36),
                _ => (19, 48),
            }
        );
        println!("{name}: generated/handwritten {bytes}bytes, {min}..{max}cycles includingRTS");
        if let Some(b) = &baseline {
            println!(
                "{name}: pinned compiler {}bytes, {old_min}..{old_max}cycles includingRTS",
                b.symbols[next] - b.symbols[name]
            );
        }
    }
}
#[test]
fn clang_and_gcc_match_independent_word_and_long_streams() {
    let d = directory("host");
    let file = d.join("source.c");
    let driver = r#"
#include <stdio.h>
static void emit(uint32_t value,unsigned width){while(width--){putchar((int)(value&255u));value>>=8;}}
int main(void){uint32_t v;for(v=0;v<=65535ul;++v){uint32_t x=((v^0xa55aul)<<16)|v;words[1]=(uint16_t)v;inc16();emit(words[1],2);dec16();emit(words[1],2);emit(postinc16(),2);emit(predec16(),2);longs[1]=x;dec32();emit(longs[1],4);inc32();emit(longs[1],4);emit(postinc32(),4);emit(predec32(),4);}return 0;}
"#;
    fs::write(&file, format!("{SOURCE}\n{driver}")).unwrap();
    let mut expected = Vec::new();
    for v in 0..=65535u32 {
        let x = ((v ^ 0xa55a) << 16) | v;
        for result in [(v + 1) & 65535, v, v, v] {
            expected.extend_from_slice(&(result as u16).to_le_bytes());
        }
        for result in [x.wrapping_sub(1), x, x, x] {
            expected.extend_from_slice(&result.to_le_bytes());
        }
    }
    let gcc = ["gcc-16", "gcc-15", "gcc-14", "gcc"]
        .into_iter()
        .find(|cc| {
            Command::new(cc).arg("--version").output().is_ok_and(|r| {
                r.status.success()
                    && !String::from_utf8_lossy(&r.stdout)
                        .to_lowercase()
                        .contains("clang")
            })
        })
        .expect("GNU GCC required alongside Clang");
    for cc in ["clang", gcc] {
        for opt in ["-O0", "-O2"] {
            let exe = d.join(format!("{cc}{opt}"));
            run(Command::new(cc)
                .args(["-std=c99", opt, "-Wall", "-Wextra", "-Werror"])
                .arg(&file)
                .arg("-o")
                .arg(&exe));
            assert_eq!(run(&mut Command::new(exe)), expected);
        }
    }
    println!(
        "Clang/GCC O0/O2:65536 eight-result records each,{}bytes",
        expected.len()
    );
}
