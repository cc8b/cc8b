//! Execute actual Z80 bytes, independently from the compiler's emitter.
//! Host programs use fixed-width values and explicit C16-compatible conversions.
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99, z80};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use z80_support::{Access, Cpu};

const SOURCE: &str = include_str!("fixtures/z80_kernels.c");
static NEXT: AtomicUsize = AtomicUsize::new(0);
fn directory(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "z80-native-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&path).unwrap();
    path
}
fn field(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|v| v.trim_end_matches(',').parse().unwrap())
        })
        .unwrap_or_else(|| panic!("missing {name}"))
}
fn labels(path: &Path) -> BTreeMap<String, u16> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            (fields.len() == 3 && fields[0] == "al").then(|| {
                (
                    fields[2].trim_start_matches('.').to_string(),
                    u16::from_str_radix(fields[1], 16).unwrap(),
                )
            })
        })
        .collect()
}
struct Native {
    cpu: Cpu,
    symbols: BTreeMap<String, u16>,
    params: BTreeMap<String, Vec<usize>>,
    results: BTreeMap<String, usize>,
    directory: PathBuf,
    code_bytes: usize,
}
impl Native {
    fn new(roots: &[&str], optimized: bool) -> Self {
        Self::from_source(SOURCE, roots, optimized)
    }
    fn from_source(source: &str, roots: &[&str], optimized: bool) -> Self {
        let roots = roots.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let program = c99::compile(source, &[], &roots, optimized).unwrap();
        Self::from_program(&program, if optimized { "opt" } else { "raw" })
    }
    fn from_program(program: &c99::ir::Program, tag: &str) -> Self {
        Self::from_program_options(program, tag, z80::backend::EmitOptions::default())
    }
    fn from_program_options(
        program: &c99::ir::Program,
        tag: &str,
        options: z80::backend::EmitOptions,
    ) -> Self {
        let assembly = z80::backend::emit_with_options(program, options).unwrap();
        let directory = directory(tag);
        let image = directory.join("program.bin");
        z80::link::build(&assembly, &image, &program.roots).unwrap();
        let manifest = fs::read_to_string(image.with_extension("json")).unwrap();
        let mut cpu = Cpu::new(
            &fs::read(&image).unwrap(),
            field(&manifest, "rom_origin") as u16,
        );
        let ram_start = field(&manifest, "ram_origin");
        let ram_bytes = field(&manifest, "ram_bytes");
        cpu.allow_memory(ram_start as u16, ram_bytes);
        let bss = field(&manifest, "bss_origin");
        let bss_bytes = field(&manifest, "bss_bytes");
        cpu.memory[bss..bss + bss_bytes].fill(0);
        let data = fs::read(image.with_extension("data.bin")).unwrap();
        let start = field(&manifest, "data_origin");
        cpu.memory[start..start + data.len()].copy_from_slice(&data);
        Self {
            cpu,
            symbols: labels(&image.with_extension("lbl")),
            params: program
                .functions
                .iter()
                .map(|f| {
                    (
                        f.name.clone(),
                        f.params
                            .iter()
                            .map(|&i| usize::from(f.locals[i].size))
                            .collect(),
                    )
                })
                .collect(),
            results: program
                .functions
                .iter()
                .map(|f| {
                    (
                        f.name.clone(),
                        f.return_type.map_or(0, |t| usize::from(t.size)),
                    )
                })
                .collect(),
            directory,
            code_bytes: field(&manifest, "code_bytes"),
        }
    }
    fn arguments(&mut self, name: &str, args: &[u32]) {
        assert_eq!(args.len(), self.params[name].len());
        for (i, (&arg, &width)) in args.iter().zip(&self.params[name]).enumerate() {
            let at = usize::from(self.symbols[&format!("{name}__arg{i}")]);
            self.cpu.memory[at..at + width].copy_from_slice(&arg.to_le_bytes()[..width]);
        }
    }
    fn result(&self, name: &str) -> u32 {
        let width = self.results[name];
        if width == 0 {
            return 0;
        }
        let at = usize::from(self.symbols[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..width].copy_from_slice(&self.cpu.memory[at..at + width]);
        u32::from_le_bytes(bytes)
    }
    fn call(&mut self, name: &str, args: &[u32]) -> u32 {
        self.arguments(name, args);
        self.cpu.call(self.symbols[name]).unwrap_or_else(|error| {
            panic!(
                "{name}({args:x?}): {error}; artifacts {}",
                self.directory.display()
            )
        });
        self.result(name)
    }
    fn hand(&mut self, name: &str, args: &[u32]) -> u32 {
        self.arguments(&format!("z_{name}"), args);
        self.cpu
            .call(self.symbols[&format!("hand_{name}")])
            .unwrap();
        self.result(&format!("z_{name}"))
    }
    fn install_hand(&mut self) {
        self.install_hand_source(include_str!("fixtures/z80_handwritten.asm"));
    }
    fn install_hand_source(&mut self, hand_source: &str) {
        let mut assembly = String::from("ORG 0xd000\n");
        for (name, address) in &self.symbols {
            if name.contains("__arg") || name.ends_with("__result") {
                assembly.push_str(&format!("{name} EQU {address}\n"));
            }
        }
        assembly.push_str(hand_source);
        let source = self.directory.join("hand.asm");
        let binary = self.directory.join("hand.bin");
        let symbols = self.directory.join("hand.sym");
        fs::write(&source, assembly).unwrap();
        let output = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
            .arg("--bin")
            .arg(&source)
            .arg(&binary)
            .arg(&symbols)
            .output()
            .expect("pasmo required");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        self.cpu.add_code(&fs::read(binary).unwrap(), 0xd000);
        for line in fs::read_to_string(symbols).unwrap().lines() {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            if fields.len() == 3 && fields[1] == "EQU" {
                self.symbols.insert(
                    fields[0].to_string(),
                    u16::from_str_radix(fields[2].trim_end_matches('H'), 16).unwrap(),
                );
            }
        }
    }
}
fn host_compilers() -> Vec<String> {
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|name| {
            Command::new(name).arg("--version").output().is_ok_and(|o| {
                o.status.success()
                    && !String::from_utf8_lossy(&o.stdout)
                        .to_lowercase()
                        .contains("clang")
            })
        })
        .expect("GNU GCC required with Clang");
    vec!["clang".into(), gcc.into()]
}
fn hosts(main: &str) -> Vec<Vec<u8>> {
    hosts_source(SOURCE, main)
}
fn hosts_source(source_text: &str, main: &str) -> Vec<Vec<u8>> {
    let dir = directory("hosts");
    let source = dir.join("reference.c");
    fs::write(&source, format!("{source_text}\n{main}")).unwrap();
    host_compilers()
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            let binary = dir.join(format!("host{i}"));
            let output = Command::new(name)
                .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
                .arg("-I")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
                .arg(&source)
                .arg("-o")
                .arg(&binary)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let result = Command::new(binary).output().unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            result.stdout
        })
        .collect()
}
fn bcd(left: u32, right: u32, bytes: u8) -> u32 {
    let mut result = 0;
    let mut carry = 0;
    for i in 0..bytes {
        let a = ((left >> (8 * i)) & 255) as u16;
        let b = ((right >> (8 * i)) & 255) as u16;
        let sum = a + b + carry;
        let low = sum & 255;
        let half = (a & 15) + (b & 15) + carry;
        carry = u16::from(sum > 255 || low > 0x99);
        let adjustment =
            if half > 15 || (low & 15) > 9 { 6 } else { 0 } + if carry != 0 { 0x60 } else { 0 };
        result |= u32::from((low + adjustment) as u8) << (8 * i);
    }
    result
}
const BYTES: &[&str] = &[
    "z_add8",
    "z_sub8",
    "z_logic8",
    "z_bcd8",
    "z_product8",
    "z_signed8",
    "z_div8",
    "z_mod8",
    "z_cast8",
];
#[test]
fn fixed_fills_cross_counter_pages_in_order_and_return_the_end_pointer() {
    use c99::ir::Inst;
    let lengths = [
        0u16, 1, 2, 3, 4, 15, 16, 17, 30, 255, 256, 511, 512, 513, 514, 1024, 1028,
    ];
    let mut source = String::from("#include <stdint.h>\nuint8_t buffer[1280];\n");
    let mut names = Vec::new();
    for n in lengths {
        let name = format!("paint{n}");
        source.push_str(&format!(
            "uint8_t *{name}(uint8_t v) {{
                uint8_t *p = buffer + 251u;
                uint16_t count = {n}u;
                while (count) {{ *p++ = v; --count; }}
                return p;
            }}\n"
        ));
        names.push(name);
    }
    let program = c99::compile(&source, &[], &names, true).unwrap();
    assert!(program.functions.iter().any(|f| f.name == "paint1028"
        && f.instructions
            .iter()
            .any(|inst| matches!(inst, Inst::Fill { .. }))));
    let mut image = Native::from_program(&program, "fixed-fill");
    let base = image.symbols["buffer"];
    image.cpu.trace(base, 1280);
    for (name, n) in names.iter().zip(lengths) {
        for value in [0u8, 0x83, 0xff] {
            assert_eq!(image.call(name, &[value.into()]), u32::from(base + 251 + n));
            assert_eq!(image.cpu.accesses.len(), usize::from(n));
            for (offset, access) in (0..n).zip(&image.cpu.accesses) {
                assert_eq!(
                    *access,
                    Access::Write {
                        address: base + 251 + offset,
                        value
                    }
                );
            }
            if n >= 256 && n.is_multiple_of(4) {
                assert!(image.cpu.cycles < u64::from(n) * 17 + 200, "{name}");
            }
        }
    }
}

#[test]
fn isolated_variable_fill_returns_the_postincremented_pointer() {
    let source = r#"
        #include <stdint.h>
        uint8_t buffer[512];
        uint8_t *paint(uint8_t n, uint8_t v) {
            uint8_t *p = buffer + 251u;
            while (n) { *p++ = v; --n; }
            return p;
        }
    "#;
    let program = c99::compile(source, &[], &["paint".into()], true).unwrap();
    let options = z80::backend::EmitOptions {
        outline: true,
        ..Default::default()
    };
    let assembly = z80::backend::emit_with_options(&program, options).unwrap();
    assert!(assembly.contains("djnz "), "{assembly}");
    assert!(!assembly.contains("add hl,"), "{assembly}");
    let mut image = Native::from_program_options(&program, "fill-end", options);
    let start = image.symbols["buffer"] + 251;
    image.cpu.trace(start, 256);
    for n in 0..=255u16 {
        assert_eq!(image.call("paint", &[n.into(), 0xa3]), (start + n).into());
        assert_eq!(image.cpu.accesses.len(), usize::from(n));
        for (offset, access) in (0..n).zip(&image.cpu.accesses) {
            assert_eq!(
                *access,
                Access::Write {
                    address: start + offset,
                    value: 0xa3
                }
            );
        }
    }
}

#[test]
fn bounded_fills_count_bytes_and_pages_without_destination_reads() {
    use c99::ir::Inst;
    let source = r#"
        #include <stdint.h>
        uint8_t data[770];
        void fill(uint16_t n, uint8_t v) {
            uint8_t *p = data + 1;
            while (n) { *p++ = v; --n; }
        }
    "#;
    for (ty, limit, byte_loop) in [
        ("uint8_t", 15u16, true),
        ("uint8_t", 16, true),
        ("uint8_t", 255u16, true),
        ("uint16_t", 256, true),
        ("uint16_t", 257, false),
        ("uint16_t", 512, false),
        ("uint16_t", 768, false),
    ] {
        let source = source.replace("uint16_t n", &format!("{ty} n"));
        let source = if limit == 255 {
            source
        } else {
            source.replace("while (n)", &format!("if (n > {limit}u) return; while (n)"))
        };
        let program = c99::compile(&source, &[], &["fill".into()], true).unwrap();
        assert!(program.functions[0]
            .instructions
            .iter()
            .any(|op| matches!(op, Inst::Fill { .. })));
        let assembly = z80::backend::emit(&program).unwrap();
        assert!(assembly.contains("djnz "), "{assembly}");
        assert_eq!(
            assembly.matches("ld (hl),c").count(),
            if limit < 16 { 1 } else { 2 },
            "{assembly}"
        );
        assert_eq!(
            !assembly.contains("dec de"),
            byte_loop,
            "{limit}: {assembly}"
        );
        let mut image = Native::from_program(&program, "bounded-fill");
        let base = image.symbols["data"];
        image.cpu.trace(base, 770);
        for count in 0..=limit + u16::from(ty == "uint16_t") {
            let value = (count as u8).wrapping_mul(13);
            image.call("fill", &[count.into(), value.into()]);
            let expected = if count <= limit { count } else { 0 };
            assert_eq!(image.cpu.accesses.len(), usize::from(expected), "{count}");
            if expected >= 128 {
                // A pair of sequential stores takes 39 clocks including DJNZ.
                // Allow setup, return, and the branch to the last odd byte.
                assert!(
                    image.cpu.cycles <= 20 * u64::from(expected) + 200,
                    "{assembly}"
                );
            }
            for (i, access) in image.cpu.accesses.iter().enumerate() {
                assert_eq!(
                    *access,
                    Access::Write {
                        address: base + 1 + i as u16,
                        value
                    }
                );
            }
        }
    }
}

#[test]
fn loop_entry_does_not_prove_a_constant_trip_count() {
    let source = r#"
        #include <cc8b.h>
        volatile uint8_t ticks;
        uint8_t shrinking(void) {
            uint8_t i;
            ticks = 0;
            for (i = 0; i < (uint8_t)(10u - i); ++i) ++ticks;
            return ticks;
        }
        uint8_t growing(void) {
            uint8_t i;
            ticks = 0;
            for (i = 0; i < (uint8_t)(10u + (i >> 1)); ++i) ++ticks;
            return ticks;
        }
        uint8_t meeting(void) {
            uint8_t i;
            ticks = 0;
            for (i = 0; i != (uint8_t)(10u - i); ++i) ++ticks;
            return ticks;
        }
    "#;
    let roots = ["shrinking", "growing", "meeting"].map(String::from);
    let program = c99::compile(source, &[], &roots, true).unwrap();
    for outline in [false, true] {
        let options = z80::backend::EmitOptions {
            outline,
            ..Default::default()
        };
        let mut native = Native::from_program_options(&program, "variable-bound", options);
        assert_eq!(native.call("shrinking", &[]), 5);
        assert_eq!(native.call("growing", &[]), 19);
        assert_eq!(native.call("meeting", &[]), 5);
    }
}

#[test]
fn indirect_write_can_change_the_initial_loop_counter() {
    use c99::ir::{Address, Inst, ValueType};

    let source = r#"
        #include <stdint.h>
        volatile uint8_t ticks;
        uint8_t count(void) {
            uint8_t i;
            for (i = 0; i < 10; ++i) ++ticks;
            return ticks;
        }
    "#;
    let mut program = c99::compile(source, &[], &["count".into()], true).unwrap();
    let f = &mut program.functions[0];
    // Mutate the initial zero via its address before storing it in i.
    let (at, init) = f
        .instructions
        .iter()
        .enumerate()
        .find_map(|(at, inst)| match inst {
            Inst::Store {
                src,
                volatile: false,
                ..
            } => Some((at, *src)),
            _ => None,
        })
        .unwrap();
    assert_eq!(f.values[init], ValueType::BYTE);
    let address = f.values.len();
    let limit = address + 1;
    f.values.extend([ValueType::WORD, ValueType::BYTE]);
    f.instructions.splice(
        at..at,
        [
            Inst::Address {
                dst: address,
                address: Address::Value(init),
            },
            Inst::Const {
                dst: limit,
                value: 10,
            },
            Inst::Store {
                address,
                src: limit,
                volatile: false,
            },
        ],
    );
    c99::verify::verify(&program).unwrap();
    let mut native = Native::from_program(&program, "indirect-loop-init");
    assert_eq!(native.call("count", &[]), 0);
}

#[test]
fn strided_loop_keeps_the_base_selected_by_each_predecessor() {
    use c99::ir::{Address, Inst, ValueType};

    let source = r#"
        #include <cc8b.h>
        uint8_t left[24], right[24];
        uint8_t fill(uint8_t choose_left) {
            uint8_t i;
            for (i = 0; i < 12; ++i) left[2*i] = 42;
            return right[22];
        }
    "#;
    let mut program = c99::compile(source, &[], &["fill".into()], true).unwrap();
    let f = &mut program.functions[0];
    // Model the legal mutable IR for (choose_left ? left : right)[2*i].
    // Both paths assign the same temporary before entering the loop.
    let site = f.instructions.iter().position(|inst| {
        matches!(inst, Inst::Address { address: Address::Global(name), .. } if name == "left")
    }).unwrap();
    let Inst::Address { dst, .. } = f.instructions.remove(site) else {
        unreachable!()
    };
    let label = f
        .instructions
        .iter()
        .filter_map(|inst| match inst {
            Inst::Label(n) => Some(*n),
            _ => None,
        })
        .max()
        .unwrap()
        + 1;
    let address = f.values.len();
    let condition = address + 1;
    f.values.extend([ValueType::WORD, ValueType::BYTE]);
    f.instructions.splice(
        0..0,
        [
            Inst::Address {
                dst: address,
                address: Address::Local(f.params[0]),
            },
            Inst::Load {
                dst: condition,
                address,
                volatile: false,
            },
            Inst::Branch {
                condition,
                yes: label,
                no: label + 1,
            },
            Inst::Label(label),
            Inst::Address {
                dst,
                address: Address::Global("left".into()),
            },
            Inst::Jump(label + 2),
            Inst::Label(label + 1),
            Inst::Address {
                dst,
                address: Address::Global("right".into()),
            },
            Inst::Label(label + 2),
        ],
    );
    c99::verify::verify(&program).unwrap();
    let mut native = Native::from_program(&program, "loop-base");
    for choose_left in [1, 0] {
        let left = usize::from(native.symbols["__eb_obj_left"]);
        let right = usize::from(native.symbols["__eb_obj_right"]);
        native.cpu.memory[left..left + 24].fill(0);
        native.cpu.memory[right..right + 24].fill(0);
        native.call("fill", &[choose_left]);
        for (base, chosen) in [(left, choose_left == 1), (right, choose_left == 0)] {
            for i in 0..24 {
                let expected = if chosen && i % 2 == 0 { 42 } else { 0 };
                assert_eq!(native.cpu.memory[base + i], expected, "offset {i}");
            }
        }
    }
}

#[test]
fn every_byte_pair_matches_hosts_handwritten_and_both_ir_profiles() {
    let mut raw = Native::new(BYTES, false);
    let mut opt = Native::new(BYTES, true);
    opt.install_hand();
    let mut expected = Vec::new();
    let mut generated_cycles = [0u64; 5];
    let mut hand_cycles = [0u64; 5];
    for a in 0..=255u32 {
        for b in 0..=255u32 {
            let left = a as i8;
            let right = b as i8;
            let compare = u32::from(left < right)
                | (u32::from(left <= right) << 1)
                | (u32::from(left > right) << 2)
                | (u32::from(left >= right) << 3)
                | (u32::from(left == right) << 4)
                | (u32::from(left != right) << 5);
            let values = [
                (a + b) & 255,
                a.wrapping_sub(b) & 255,
                a ^ b,
                bcd(a, b, 1),
                a * b,
                compare,
                if b == 0 { 0 } else { a / b },
                if b == 0 { 0 } else { a % b },
                u32::from(a as i8 as i16 as u16),
            ];
            for (i, (&name, &value)) in BYTES.iter().zip(&values).enumerate() {
                let args = if name == "z_cast8" {
                    vec![a]
                } else {
                    vec![a, b]
                };
                assert_eq!(raw.call(name, &args), value, "raw {name} {a} {b}");
                assert_eq!(opt.call(name, &args), value, "opt {name} {a} {b}");
                expected.extend_from_slice(&(value as u16).to_le_bytes());
                if i < 5 {
                    generated_cycles[i] += opt.cpu.cycles;
                    assert_eq!(opt.hand(&name[2..], &args), value);
                    hand_cycles[i] += opt.cpu.cycles;
                }
            }
        }
    }
    let main = r#"
#include <stdio.h>
static void putword(uint16_t v){ putchar((uint8_t)v); putchar((uint8_t)(v>>8)); }
int main(void){ uint16_t a,b; for(a=0;a<256u;++a){for(b=0;b<256u;++b){
putword(z_add8((uint8_t)a,(uint8_t)b));putword(z_sub8((uint8_t)a,(uint8_t)b));
putword(z_logic8((uint8_t)a,(uint8_t)b));putword(z_bcd8((uint8_t)a,(uint8_t)b));
putword(z_product8((uint8_t)a,(uint8_t)b));putword(z_signed8((int8_t)a,(int8_t)b));
putword(z_div8((uint8_t)a,(uint8_t)b));putword(z_mod8((uint8_t)a,(uint8_t)b));putword(z_cast8((int8_t)a));}} return 0; }
"#;
    for host in hosts(main) {
        assert_eq!(host, expected);
    }
    assert_eq!(opt.symbols["hand_add8_end"] - opt.symbols["hand_add8"], 12);
    assert_eq!(hand_cycles[0], 57 * 65536);
    assert_eq!(hand_cycles[3], 61 * 65536);
    eprintln!("Z80 bytes: 589824 source cases, raw CODE {}, optimized CODE {}; selected generated/hand cycles {:?}/{:?}",raw.code_bytes,opt.code_bytes,generated_cycles,hand_cycles);
}

const EDGES: &[u32] = &[
    0, 1, 2, 7, 8, 15, 16, 31, 32, 127, 128, 255, 256, 0x7fff, 0x8000, 0xffff, 0x10000, 0x7fffffff,
    0x80000000, 0xffffffff,
];
const COUNTS: &[u32] = &[0, 1, 7, 8, 15, 16, 23, 24, 31, 255];
fn comparison<T: PartialOrd>(a: T, b: T) -> u32 {
    u32::from(a < b)
        | (u32::from(a <= b) << 1)
        | (u32::from(a > b) << 2)
        | (u32::from(a >= b) << 3)
        | (u32::from(a == b) << 4)
        | (u32::from(a != b) << 5)
}
fn word_expected(a: u16, b: u16, op: u32, count: u32) -> u32 {
    u32::from(match op {
        0 => a.wrapping_add(b),
        1 => a.wrapping_sub(b),
        2 => a.wrapping_mul(b),
        3 => {
            if b == 0 {
                0
            } else {
                a / b
            }
        }
        4 => {
            if b == 0 {
                0
            } else {
                a % b
            }
        }
        5 => a & b,
        6 => a | b,
        7 => a ^ b,
        8 => a.wrapping_shl(count & 15),
        9 => a >> (count & 15),
        10 => ((a as i16) >> (count & 15)) as u16,
        11 => a.rotate_left(7),
        12 => bcd(a.into(), b.into(), 2) as u16,
        13 => comparison(a, b) as u16,
        14 => (comparison(a as i16, b as i16) & 15) as u16,
        15 => u16::from(a == 0),
        _ => a.wrapping_neg(),
    })
}
fn dword_expected(a: u32, b: u32, op: u32, count: u32) -> u32 {
    match op {
        0 => a.wrapping_add(b),
        1 => a.wrapping_sub(b),
        2 => a.wrapping_mul(b),
        3 => {
            if b == 0 {
                0
            } else {
                a / b
            }
        }
        4 => {
            if b == 0 {
                0
            } else {
                a % b
            }
        }
        5 => a & b,
        6 => a | b,
        7 => a ^ b,
        8 => a.wrapping_shl(count & 31),
        9 => a >> (count & 31),
        10 => ((a as i32) >> (count & 31)) as u32,
        11 => a.rotate_left(13),
        12 => bcd(a, b, 3),
        13 => bcd(a, b, 4),
        14 => comparison(a, b),
        15 => comparison(a as i32, b as i32) & 15,
        16 => u32::from(a == 0),
        _ => a.wrapping_neg(),
    }
}
#[test]
fn word_dword_operations_match_hosts_and_handwritten_edge_corpus() {
    let roots = [
        "z_word",
        "z_dword",
        "z_signed_div",
        "z_signed_mod",
        "z_signed_cast",
    ];
    let mut raw = Native::new(&roots, false);
    let mut opt = Native::new(&roots, true);
    opt.install_hand_source(include_str!("fixtures/z80_handwritten_wide.asm"));
    let mut expected = Vec::new();
    let mut cases = 0usize;
    for &a in EDGES {
        for &b in EDGES {
            for &count in COUNTS {
                for op in 0..17 {
                    let want = word_expected(a as u16, b as u16, op, count);
                    let args = [a, b, op, count];
                    assert_eq!(raw.call("z_word", &args), want, "raw word {args:x?}");
                    assert_eq!(opt.call("z_word", &args), want, "opt word {args:x?}");
                    expected.extend_from_slice(&want.to_le_bytes());
                    cases += 1;
                    let hand = match op {
                        0 => Some("hand_add16"),
                        1 => Some("hand_sub16"),
                        12 => Some("hand_bcd16"),
                        _ => None,
                    };
                    if let Some(hand) = hand {
                        opt.arguments("z_word", &args);
                        opt.cpu.call(opt.symbols[hand]).unwrap();
                        assert_eq!(opt.result("z_word"), want, "{hand}");
                    }
                }
                for op in 0..18 {
                    let want = dword_expected(a, b, op, count);
                    let args = [a, b, op, count];
                    assert_eq!(raw.call("z_dword", &args), want, "raw dword {args:x?}");
                    assert_eq!(opt.call("z_dword", &args), want, "opt dword {args:x?}");
                    expected.extend_from_slice(&want.to_le_bytes());
                    cases += 1;
                    let hand = match op {
                        0 => Some("hand_add32"),
                        13 => Some("hand_bcd32"),
                        _ => None,
                    };
                    if let Some(hand) = hand {
                        opt.arguments("z_dword", &args);
                        opt.cpu.call(opt.symbols[hand]).unwrap();
                        assert_eq!(opt.result("z_dword"), want, "{hand}");
                    }
                }
            }
        }
    }
    for &a in EDGES {
        for &b in EDGES {
            let left = a as i32;
            let right = b as i32;
            if right != 0 && !(left == i32::MIN && right == -1) {
                for (name, value) in [
                    ("z_signed_div", left / right),
                    ("z_signed_mod", left % right),
                ] {
                    for native in [&mut raw, &mut opt] {
                        assert_eq!(
                            native.call(name, &[a, b]),
                            value as u32,
                            "{name} {left}/{right}"
                        );
                    }
                    expected.extend_from_slice(&(value as u32).to_le_bytes());
                    cases += 1;
                }
            }
            for select in 0..2 {
                let want = if select == 0 {
                    a as i16 as i32 as u32
                } else {
                    b as i8 as i32 as u32
                };
                for native in [&mut raw, &mut opt] {
                    assert_eq!(native.call("z_signed_cast", &[b, a, select]), want);
                }
                expected.extend_from_slice(&want.to_le_bytes());
                cases += 1;
            }
        }
    }
    let values = EDGES
        .iter()
        .map(|v| format!("{v}UL"))
        .collect::<Vec<_>>()
        .join(",");
    let counts = COUNTS
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let main = format!(
        r#"
#include <stdio.h>
static const uint32_t values[]={{ {values} }};
static const uint8_t counts[]={{ {counts} }};
static void putvalue(uint32_t v){{uint8_t i;for(i=0;i<4u;++i){{putchar((uint8_t)v);v>>=8;}}}}
int main(void){{uint8_t i,j,k,op;int32_t a,b;
for(i=0;i<20u;++i){{for(j=0;j<20u;++j){{for(k=0;k<10u;++k){{
for(op=0;op<17u;++op)putvalue(z_word((uint16_t)values[i],(uint16_t)values[j],op,counts[k]));
for(op=0;op<18u;++op)putvalue(z_dword(values[i],values[j],op,counts[k]));}}}}}}
for(i=0;i<20u;++i){{for(j=0;j<20u;++j){{a=(int32_t)values[i];b=(int32_t)values[j];
if(b!=0&&!(a==INT32_MIN&&b== -1)){{putvalue((uint32_t)z_signed_div(a,b));putvalue((uint32_t)z_signed_mod(a,b));}}
putvalue(z_signed_cast((int8_t)values[j],(int16_t)values[i],0));putvalue(z_signed_cast((int8_t)values[j],(int16_t)values[i],1));}}}}
return 0;}}
"#
    );
    for host in hosts(&main) {
        assert_eq!(host, expected);
    }
    eprintln!("Z80 wide: {cases} defined word/dword cases, raw CODE {}, optimized CODE {}; hand add16 {} bytes, hand add32 {} bytes",raw.code_bytes,opt.code_bytes,opt.symbols["hand_add16_end"]-opt.symbols["hand_add16"],opt.symbols["hand_add32_end"]-opt.symbols["hand_add32"]);
}

fn memory_expected(memory: &mut [u8; 64], p: usize, q: usize, count: u8, op: u8) -> u32 {
    match op {
        0 => {
            let a = memory[p];
            memory[q] = memory[p + 1];
            u32::from(a) + u32::from(memory[p])
        }
        1 => {
            let a = memory[p + 2];
            memory[q] = memory[q].wrapping_add(count);
            memory[q + 1] ^= 0x55;
            let b = memory[q].wrapping_add(memory[q + 1]);
            u32::from(a) + u32::from(b) + u32::from(memory[p + 2])
        }
        2 => {
            let mut block = [0u8; 8];
            block.copy_from_slice(&memory[p..p + 8]);
            block[1] ^= 0x33;
            block[6] = block[6].wrapping_add(9);
            memory[q..q + 8].copy_from_slice(&block);
            u32::from(memory[p + 1]) + u32::from(memory[q + 6])
        }
        3 => {
            memory[q..q + usize::from(count)].fill(0x7b);
            memory[q + usize::from(count)].into()
        }
        4 => {
            let a = memory[p];
            memory[q] = a.wrapping_add(3);
            u32::from(a) + u32::from(memory[p])
        }
        5 => count.into(),
        6 => {
            for n in (1..=count).rev() {
                if n & 1 != 0 {
                    memory[p] = memory[p].wrapping_add(memory[q]);
                } else {
                    memory[q] = memory[q].wrapping_sub(1);
                }
            }
            u32::from(memory[p]) | (u32::from(memory[q]) << 8)
        }
        7 => 18 + [19, 23, 29, 31][usize::from(count & 3)],
        _ => unreachable!(),
    }
}
#[test]
fn memory_alias_calls_aggregate_snapshots_bitfields_volatile_and_zero_counts() {
    let roots = ["z_memory_probe", "z_guard"];
    let mut raw = Native::new(&roots, false);
    let mut opt = Native::new(&roots, true);
    let mut expected = Vec::new();
    let mut cases = 0;
    for seed in [0u8, 1, 127, 128, 255] {
        for p in [0usize, 1, 3, 8] {
            for q in [0usize, 1, 2, 8, 16, 32] {
                for count in 0..18u8 {
                    for op in 0..8u8 {
                        let mut initial = [0u8; 64];
                        for (i, byte) in initial.iter_mut().enumerate() {
                            *byte = (i as u8).wrapping_mul(17).wrapping_add(seed);
                        }
                        let mut want = initial;
                        let result = memory_expected(&mut want, p, q, count, op);
                        for native in [&mut raw, &mut opt] {
                            let at = native.symbols["z_memory"];
                            let start = usize::from(at);
                            native.cpu.memory[start..start + 64].copy_from_slice(&initial);
                            native.cpu.clear_trace();
                            if op == 4 {
                                native.cpu.trace(at, 64);
                            }
                            assert_eq!(
                                native.call(
                                    "z_memory_probe",
                                    &[
                                        u32::from(at) + p as u32,
                                        u32::from(at) + q as u32,
                                        count.into(),
                                        op.into()
                                    ]
                                ),
                                result,
                                "seed {seed} p{p} q{q} count{count} op{op}"
                            );
                            assert_eq!(
                                &native.cpu.memory[start..start + 64],
                                &want,
                                "seed {seed} p{p} q{q} count{count} op{op}"
                            );
                            if op == 4 {
                                assert_eq!(
                                    native.cpu.accesses,
                                    vec![
                                        Access::Read {
                                            address: at + p as u16,
                                            value: initial[p]
                                        },
                                        Access::Write {
                                            address: at + q as u16,
                                            value: initial[p].wrapping_add(3)
                                        },
                                        Access::Read {
                                            address: at + p as u16,
                                            value: want[p]
                                        }
                                    ]
                                );
                            }
                        }
                        expected.extend_from_slice(&(result as u16).to_le_bytes());
                        expected.extend_from_slice(&want);
                        cases += 1;
                    }
                }
            }
        }
    }
    let main = r#"
#include <stdio.h>
static const uint8_t seeds[]={0,1,127,128,255};
static const uint8_t ps[]={0,1,3,8};
static const uint8_t qs[]={0,1,2,8,16,32};
int main(void){uint8_t s,p,q,count,op,i;uint16_t value;
for(s=0;s<5u;++s){for(p=0;p<4u;++p){for(q=0;q<6u;++q){for(count=0;count<18u;++count){for(op=0;op<8u;++op){
for(i=0;i<64u;++i){z_memory[i]=(uint8_t)((uint8_t)(i*17u)+seeds[s]);}
value=z_memory_probe(z_memory+ps[p],z_memory+qs[q],count,op);putchar((uint8_t)value);putchar((uint8_t)(value>>8));
for(i=0;i<64u;++i){putchar(z_memory[i]);}
}}}}}return 0;}
"#;
    for host in hosts(main) {
        assert_eq!(host, expected);
    }
    eprintln!(
        "Z80 memory: {cases} alias/call/aggregate/volatile cases; raw CODE {}, optimized CODE {}",
        raw.code_bytes, opt.code_bytes
    );
}
#[test]
fn runtime_contracts_halt_before_out_of_range_memory_access() {
    for optimized in [false, true] {
        let mut native = Native::new(&["z_guard"], optimized);
        let base = native.symbols["z_memory"];
        native.cpu.trace(base, 64);
        for index in 0..16u32 {
            assert_eq!(native.call("z_guard", &[index]), index + 1);
            assert!(native.cpu.accesses.iter().any(|access| *access
                == Access::Write {
                    address: base + index as u16,
                    value: index as u8 + 1
                }));
        }
        for index in 16..256u32 {
            native.arguments("z_guard", &[index]);
            let error = native.cpu.call(native.symbols["z_guard"]).unwrap_err();
            assert!(error.contains("HALT"), "{error}");
            assert!(
                native.cpu.accesses.is_empty(),
                "guard touched application memory for {index}"
            );
        }
    }
}

#[test]
fn escaped_nonzero_field_addresses_relocations_and_page_crossing_dword_aliases() {
    let roots = [
        "z_field_address",
        "z_address_worker",
        "z_global_address_probe",
        "z_dword_access",
    ];
    let mut raw = Native::new(&roots, false);
    let mut opt = Native::new(&roots, true);
    let mut expected = Vec::new();
    for select in 0..2u32 {
        for increment in 0..256u32 {
            for native in [&mut raw, &mut opt] {
                let container = native.symbols["z_container"];
                let memory = native.symbols["z_memory"];
                native.cpu.memory[usize::from(container) + 4] = 4;
                native.cpu.memory[usize::from(memory) + 3] = 17;
                let pointer = if select == 0 {
                    memory + 3
                } else {
                    container + 4
                };
                assert_eq!(
                    native.call("z_field_address", &[select]),
                    u32::from(pointer)
                );
                let value = if select == 0 { 17u8 } else { 4u8 }.wrapping_add(increment as u8);
                let field = if select == 0 { 4u8 } else { value };
                let result = u32::from(value) + u32::from(field);
                assert_eq!(
                    native.call("z_global_address_probe", &[increment, select]),
                    result
                );
                assert_eq!(native.cpu.memory[usize::from(pointer)], value);
            }
            let value = if select == 0 { 17u8 } else { 4u8 }.wrapping_add(increment as u8);
            let field = if select == 0 { 4 } else { value };
            expected.extend_from_slice(&(u16::from(value) + u16::from(field)).to_le_bytes());
        }
    }
    for native in [&mut raw, &mut opt] {
        native.cpu.allow_memory(0x9000, 512);
    }
    // Z80 has byte alignment: the dword beginning at $90fe crosses a page.
    // Host objects remain naturally aligned; only equal/disjoint objects alias.
    for alias in [false, true] {
        for &a in EDGES {
            for &b in EDGES {
                let want = if alias { a ^ b } else { 0 };
                for native in [&mut raw, &mut opt] {
                    let p = 0x90feusize;
                    let q = if alias { p } else { p + 8 };
                    native.cpu.memory[p..p + 4].copy_from_slice(&a.to_le_bytes());
                    native.cpu.memory[p + 8..p + 12].copy_from_slice(&0x12345678u32.to_le_bytes());
                    assert_eq!(
                        native.call("z_dword_access", &[p as u32, q as u32, b]),
                        want,
                        "wide alias={alias} {a:x} {b:x}"
                    );
                    assert_eq!(&native.cpu.memory[q..q + 4], &b.to_le_bytes());
                }
                expected.extend_from_slice(&want.to_le_bytes());
            }
        }
    }
    let values = EDGES
        .iter()
        .map(|v| format!("{v}UL"))
        .collect::<Vec<_>>()
        .join(",");
    let main = format!(
        r#"
#include <stdio.h>
static const uint32_t values[]={{ {values} }};
static void putvalue(uint32_t value,uint8_t bytes){{uint8_t k;for(k=0;k<bytes;++k){{putchar((uint8_t)value);value>>=8;}}}}
int main(void){{uint16_t increment;uint8_t select,alias,i,j;uint32_t memory[3];
for(select=0;select<2u;++select){{for(increment=0;increment<256u;++increment){{z_container.bytes[3]=4;z_memory[3]=17;putvalue(z_global_address_probe((uint8_t)increment,select),2);}}}}
for(alias=0;alias<2u;++alias){{for(i=0;i<20u;++i){{for(j=0;j<20u;++j){{memory[0]=values[i];memory[2]=0x12345678UL;putvalue(z_dword_access(memory,alias?memory:memory+2,values[j]),4);}}}}}}
return 0;}}
"#
    );
    for host in hosts(&main) {
        assert_eq!(host, expected);
    }
}

#[test]
fn globals_with_temporary_like_names_keep_all_volatile_accesses_across_calls() {
    let roots = ["z_volatile_set", "z_volatile_get", "z_volatile_probe"];
    for optimized in [false, true] {
        let mut native = Native::new(&roots, optimized);
        let at = native.symbols["status_value1"];
        native.cpu.trace(at, 1);
        for value in 0..=255u8 {
            native.call("z_volatile_set", &[value.into()]);
            assert_eq!(
                native.cpu.accesses,
                vec![Access::Write { address: at, value }]
            );
            assert_eq!(native.call("z_volatile_get", &[]), u32::from(value));
            assert_eq!(
                native.cpu.accesses,
                vec![Access::Read { address: at, value }]
            );
            let incremented = value.wrapping_add(1);
            assert_eq!(
                native.call("z_volatile_probe", &[value.into()]),
                u32::from(incremented) * 2
            );
            assert_eq!(
                native.cpu.accesses,
                vec![
                    Access::Write { address: at, value },
                    Access::Read { address: at, value },
                    Access::Write {
                        address: at,
                        value: incremented
                    },
                    Access::Read {
                        address: at,
                        value: incremented
                    },
                    Access::Read {
                        address: at,
                        value: incremented
                    }
                ]
            );
        }
    }
}

#[test]
fn mutable_ir_shift_destinations_may_alias_either_source_snapshot() {
    use c99::ir::{Address, Binary, Function, Inst, Local, Program, ValueType};
    let mut program = Program::default();
    let mut cases = Vec::new();
    for width in [1u16, 2, 4] {
        for signed in [false, true] {
            for right in [false, true] {
                for dst in [2usize, 3, 4] {
                    let name = format!(
                        "shift_alias_{width}_{}_{}_{dst}",
                        u8::from(signed),
                        u8::from(right)
                    );
                    let ty = ValueType {
                        size: width,
                        signed,
                    };
                    let function = Function {
                        name: name.clone(),
                        params: vec![0, 1],
                        return_type: Some(ty),
                        locals: ["a", "count"]
                            .map(|name| Local {
                                name: name.into(),
                                size: width,
                                alignment: 1,
                                volatile: false,
                            })
                            .to_vec(),
                        values: vec![ValueType::WORD, ValueType::WORD, ty, ty, ty],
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
                                address: 0,
                                volatile: false,
                            },
                            Inst::Load {
                                dst: 3,
                                address: 1,
                                volatile: false,
                            },
                            Inst::Binary {
                                dst,
                                op: if right { Binary::Shr } else { Binary::Shl },
                                lhs: 2,
                                rhs: 3,
                            },
                            Inst::Return(Some(dst)),
                        ],
                    };
                    cases.push((name.clone(), width, signed, right));
                    program.roots.push(name);
                    program.functions.push(function);
                }
            }
        }
    }
    let mut native = Native::from_program(&program, "mutable-shifts");
    for (name, width, signed, right) in cases {
        let bits = u32::from(width) * 8;
        let mask = if bits == 32 {
            u32::MAX
        } else {
            (1u32 << bits) - 1
        };
        for &value in EDGES {
            let value = value & mask;
            for count in 0..bits {
                let want = if !right {
                    value.wrapping_shl(count) & mask
                } else if signed {
                    let signed_value = match width {
                        1 => value as i8 as i32,
                        2 => value as i16 as i32,
                        _ => value as i32,
                    };
                    (signed_value >> count) as u32 & mask
                } else {
                    value >> count
                };
                assert_eq!(
                    native.call(&name, &[value, count]),
                    want,
                    "{name} value{value:x} count{count}"
                );
            }
        }
    }
}

#[test]
fn deterministic_wide_corpus_exercises_non_boundary_divisors_and_bcd_digits() {
    let mut raw = Native::new(&["z_word", "z_dword"], false);
    let mut opt = Native::new(&["z_word", "z_dword"], true);
    let mut state = 0x243f6a88u32;
    let mut expected = Vec::new();
    let mut next = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        state
    };
    for _ in 0..2000 {
        let a = next();
        let b = next();
        let count = next() & 31;
        for op in 0..17 {
            let want = word_expected(a as u16, b as u16, op, count);
            let args = [a, b, op, count];
            for native in [&mut raw, &mut opt] {
                assert_eq!(native.call("z_word", &args), want, "random word {args:x?}");
            }
            expected.extend_from_slice(&want.to_le_bytes());
        }
        for op in 0..18 {
            let want = dword_expected(a, b, op, count);
            let args = [a, b, op, count];
            for native in [&mut raw, &mut opt] {
                assert_eq!(
                    native.call("z_dword", &args),
                    want,
                    "random dword {args:x?}"
                );
            }
            expected.extend_from_slice(&want.to_le_bytes());
        }
    }
    let main = r#"
#include <stdio.h>
static uint32_t state=0x243f6a88UL;
static uint32_t next(void){state=(uint32_t)(state*1664525UL+1013904223UL);return state;}
static void putvalue(uint32_t value){uint8_t i;for(i=0;i<4u;++i){putchar((uint8_t)value);value>>=8;}}
int main(void){uint16_t i;uint8_t op,count;uint32_t a,b;
for(i=0;i<2000u;++i){a=next();b=next();count=(uint8_t)(next()&31u);
for(op=0;op<17u;++op){putvalue(z_word((uint16_t)a,(uint16_t)b,op,count));}
for(op=0;op<18u;++op){putvalue(z_dword(a,b,op,count));}
}return 0;}
"#;
    for host in hosts(main) {
        assert_eq!(host, expected);
    }
}

#[test]
fn shifted_bytes_take_bits_from_both_source_bytes_without_a_word_loop() {
    let mut source = String::from("#include <stdint.h>\n");
    let mut cases = Vec::new();
    for (ty, offset) in [
        ("uint16_t", 0),
        ("int16_t", 0),
        ("uint32_t", 8),
        ("int32_t", 16),
    ] {
        for bits in 1..8 {
            let count = offset + bits;
            let name = format!("extract_{ty}_{count}");
            source.push_str(&format!(
                "uint8_t {name}({ty} v) {{ return (uint8_t)(v >> {count}); }}\n"
            ));
            cases.push((name, offset, count));
        }
    }
    let roots = cases
        .iter()
        .map(|(name, _, _)| name.clone())
        .collect::<Vec<_>>();
    let program = c99::compile(&source, &[], &roots, true).unwrap();
    let assembly = z80::backend::emit(&program).unwrap();
    assert!(!assembly.contains("djnz"), "{assembly}");
    let mut native = Native::from_program(&program, "byte-slices");
    for (name, offset, count) in cases {
        for word in 0..=u32::from(u16::MAX) {
            let input = (word << offset) | (0xa55a_3cc3 & !(0xffff << offset));
            let expected = (input >> count) & 255;
            assert_eq!(native.call(&name, &[input]), expected, "{name}({input:#x})");
        }
    }
}

#[test]
fn shifts_used_as_booleans_or_kept_at_full_width_retain_the_high_bits() {
    let source = r#"
        #include <stdint.h>
        uint8_t any_set(uint16_t x) { return (_Bool)(x >> 4); }
        uint16_t both(uint16_t x) {
            uint16_t v = x >> 4;
            uint8_t lo = (uint8_t)v;
            return v + lo;
        }
    "#;
    let mut native = Native::from_source(source, &["any_set", "both"], true);
    for x in 0..=u32::from(u16::MAX) {
        let v = x >> 4;
        assert_eq!(native.call("any_set", &[x]), u32::from(v != 0));
        assert_eq!(native.call("both", &[x]), v + (v & 255));
    }
}

#[test]
fn constant_shift_lowerings_match_hosts_for_each_width_and_in_place_result() {
    use c99::ir::{Address, Binary, Function, Inst, Local, Program, ValueType};
    const SHIFTS: &[u8] = &[0, 1, 7, 8, 9, 15, 16, 24, 31];
    let mut program = Program::default();
    let mut cases = Vec::new();
    for width in [1u16, 2, 4] {
        for signed in [false, true] {
            for right in [false, true] {
                for &count in SHIFTS {
                    if u16::from(count) >= width * 8 {
                        continue;
                    }
                    for dst in [1usize, 3] {
                        let name = format!(
                            "constant_shift_{width}_{}_{}_{count}_{dst}",
                            u8::from(signed),
                            u8::from(right)
                        );
                        let ty = ValueType {
                            size: width,
                            signed,
                        };
                        program.functions.push(Function {
                            name: name.clone(),
                            params: vec![0],
                            return_type: Some(ty),
                            locals: vec![Local {
                                name: "value".into(),
                                size: width,
                                alignment: 1,
                                volatile: false,
                            }],
                            values: vec![ValueType::WORD, ty, ty, ty],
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
                                Inst::Const {
                                    dst: 2,
                                    value: count.into(),
                                },
                                Inst::Binary {
                                    dst,
                                    op: if right { Binary::Shr } else { Binary::Shl },
                                    lhs: 1,
                                    rhs: 2,
                                },
                                Inst::Return(Some(dst)),
                            ],
                        });
                        program.roots.push(name.clone());
                        cases.push((name, width, signed, right, count));
                    }
                }
            }
        }
    }
    let mut native = Native::from_program(&program, "constant-shifts");
    let mut expected = Vec::new();
    for (name, width, signed, right, count) in cases {
        let bits = u32::from(width) * 8;
        let mask = if bits == 32 {
            u32::MAX
        } else {
            (1u32 << bits) - 1
        };
        for &value in EDGES {
            let value = value & mask;
            let want = if !right {
                value.wrapping_shl(count.into()) & mask
            } else if signed {
                let v = match width {
                    1 => value as i8 as i32,
                    2 => value as i16 as i32,
                    _ => value as i32,
                };
                (v >> count) as u32 & mask
            } else {
                value >> count
            };
            assert_eq!(native.call(&name, &[value]), want, "{name} {value:x}");
            expected.extend_from_slice(&want.to_le_bytes());
        }
    }
    let values = EDGES
        .iter()
        .map(|v| format!("{v}UL"))
        .collect::<Vec<_>>()
        .join(",");
    let main = format!(
        r#"
#include <stdio.h>
static const uint32_t values[]={{ {values} }};
static const uint8_t widths[]={{1,2,4}},counts[]={{0,1,7,8,9,15,16,24,31}};
static void putvalue(uint32_t value){{uint8_t i;for(i=0;i<4u;++i){{putchar((uint8_t)value);value>>=8;}}}}
int main(void){{uint8_t w,signed_mode,right,k,copy,i,count;uint32_t value,result,mask;int32_t sign_value;
for(w=0;w<3u;++w){{for(signed_mode=0;signed_mode<2u;++signed_mode){{for(right=0;right<2u;++right){{for(k=0;k<9u;++k){{count=counts[k];if(count>=widths[w]*8u){{continue;}}for(copy=0;copy<2u;++copy){{for(i=0;i<20u;++i){{
mask=w==0u?0xffUL:w==1u?0xffffUL:UINT32_MAX;value=values[i]&mask;
if(right==0u){{result=(value<<count)&mask;}}else if(signed_mode!=0u){{sign_value=w==0u?(int32_t)(int8_t)value:w==1u?(int32_t)(int16_t)value:(int32_t)value;result=(uint32_t)(sign_value>>count)&mask;}}else{{result=value>>count;}}putvalue(result);
}}}}}}}}}}}}return 0;}}
"#
    );
    for host in hosts(&main) {
        assert_eq!(host, expected);
    }
}

#[test]
fn zero_equality_branches_test_every_byte_in_either_operand_order() {
    use c99::ir::{Address, Binary, Function, Inst, Local, Program, ValueType};
    let mut program = Program::default();
    let mut cases = Vec::new();
    for width in [1u16, 2, 4] {
        for equal in [false, true] {
            for reverse in [false, true] {
                let name = format!(
                    "zero_compare_{width}_{}_{}",
                    u8::from(equal),
                    u8::from(reverse)
                );
                let ty = ValueType {
                    size: width,
                    signed: false,
                };
                program.functions.push(Function {
                    name: name.clone(),
                    params: vec![0],
                    return_type: Some(ValueType::BYTE),
                    locals: vec![Local {
                        name: "value".into(),
                        size: width,
                        alignment: 1,
                        volatile: false,
                    }],
                    values: vec![ValueType::WORD, ty, ty, ValueType::BYTE, ValueType::BYTE],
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
                        Inst::Const { dst: 2, value: 0 },
                        Inst::Binary {
                            dst: 3,
                            op: if equal { Binary::Eq } else { Binary::Ne },
                            lhs: if reverse { 2 } else { 1 },
                            rhs: if reverse { 1 } else { 2 },
                        },
                        Inst::Branch {
                            condition: 3,
                            yes: 0,
                            no: 1,
                        },
                        Inst::Label(0),
                        Inst::Const {
                            dst: 4,
                            value: 0x31,
                        },
                        Inst::Return(Some(4)),
                        Inst::Label(1),
                        Inst::Const {
                            dst: 4,
                            value: 0xc7,
                        },
                        Inst::Return(Some(4)),
                    ],
                });
                program.roots.push(name.clone());
                cases.push((name, width, equal));
            }
        }
    }
    let mut native = Native::from_program(&program, "zero-branches");
    let mut expected = Vec::new();
    let values = (0u32..256)
        .chain(EDGES.iter().copied())
        .chain([0x100, 0x10000, 0x1000000, 0xdead0000])
        .collect::<Vec<_>>();
    for (name, width, equal) in cases {
        let mask = match width {
            1 => 0xff,
            2 => 0xffff,
            _ => u32::MAX,
        };
        for &value in &values {
            let want = if ((value & mask) == 0) == equal {
                0x31
            } else {
                0xc7
            };
            assert_eq!(native.call(&name, &[value]), want, "{name} {value:x}");
            expected.push(want as u8);
        }
    }
    let values = values
        .iter()
        .map(|v| format!("{v}UL"))
        .collect::<Vec<_>>()
        .join(",");
    let main = format!(
        r#"
#include <stdio.h>
static const uint32_t values[]={{ {values} }};
int main(void){{uint8_t width,equal,reverse,condition;uint16_t i;uint32_t value,mask;
for(width=0;width<3u;++width){{for(equal=0;equal<2u;++equal){{for(reverse=0;reverse<2u;++reverse){{for(i=0;i<280u;++i){{
mask=width==0u?0xffUL:width==1u?0xffffUL:UINT32_MAX;value=values[i]&mask;
condition=equal!=0u?(reverse!=0u?0UL==value:value==0UL):(reverse!=0u?0UL!=value:value!=0UL);putchar(condition!=0u?0x31:0xc7);
}}}}}}}}return 0;}}
"#
    );
    for host in hosts(&main) {
        assert_eq!(host, expected);
    }
}

#[test]
fn every_rotate_distance_preserves_mixed_bytes_with_in_place_destinations() {
    use c99::ir::{Address, Function, Inst, Local, Program, ValueType};
    let values = (0u32..256)
        .chain(EDGES.iter().copied())
        .chain([0x1234, 0xa57b, 0x12345678, 0x9abcdef0, 0xdeadbeef])
        .collect::<Vec<_>>();
    let mut program = Program::default();
    let mut cases = Vec::new();
    for width in [1u16, 2, 4] {
        for count in 1..(width * 8) as u8 {
            for dst in [1usize, 2] {
                let name = format!("rotate_{width}_{count}_{dst}");
                let ty = ValueType {
                    size: width,
                    signed: false,
                };
                program.functions.push(Function {
                    name: name.clone(),
                    params: vec![0],
                    return_type: Some(ty),
                    locals: vec![Local {
                        name: "value".into(),
                        size: width,
                        alignment: 1,
                        volatile: false,
                    }],
                    values: vec![ValueType::WORD, ty, ty],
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
                        Inst::Rotate {
                            dst,
                            src: 1,
                            left: count,
                        },
                        Inst::Return(Some(dst)),
                    ],
                });
                program.roots.push(name.clone());
                cases.push((name, width, count));
            }
        }
    }
    let mut native = Native::from_program(&program, "rotates");
    let mut expected = Vec::new();
    for (name, width, count) in cases {
        let bits = u32::from(width) * 8;
        let mask = if bits == 32 {
            u32::MAX
        } else {
            (1u32 << bits) - 1
        };
        for &value in &values {
            let value = value & mask;
            let want = ((value << count) | (value >> (bits - u32::from(count)))) & mask;
            assert_eq!(native.call(&name, &[value]), want, "{name} {value:x}");
            expected.extend_from_slice(&want.to_le_bytes());
        }
    }
    let values = values
        .iter()
        .map(|v| format!("{v}UL"))
        .collect::<Vec<_>>()
        .join(",");
    let main = format!(
        r#"
#include <stdio.h>
static const uint32_t values[]={{ {values} }};
static const uint8_t widths[]={{1,2,4}};
static void putvalue(uint32_t value){{uint8_t j;for(j=0;j<4u;++j){{putchar((uint8_t)value);value>>=8;}}}}
int main(void){{uint8_t width,count,alias,bits;uint16_t i;uint32_t value,mask;
for(width=0;width<3u;++width){{bits=(uint8_t)(widths[width]*8u);mask=width==0u?0xffUL:width==1u?0xffffUL:UINT32_MAX;
for(count=1;count<bits;++count){{for(alias=0;alias<2u;++alias){{for(i=0;i<281u;++i){{value=values[i]&mask;putvalue(((value<<count)|(value>>(bits-count)))&mask);}}}}}}}}return 0;}}
"#
    );
    for host in hosts(&main) {
        assert_eq!(host, expected);
    }
}

#[test]
fn constant_arithmetic_identities_preserve_aliases_carries_and_high_bytes() {
    use c99::ir::{Address, Binary, Function, Inst, Local, Program, ValueType};
    const CONSTANTS: &[u32] = &[
        0, 1, 2, 3, 5, 16, 32, 0x7f, 0x80, 0xff, 0x100, 0x8000, 0xffff, 0x10000, 0xffffffff,
    ];
    let values = (0u32..256)
        .chain(EDGES.iter().copied())
        .chain([0x1234, 0xa57b, 0x12345678, 0x9abcdef0, 0xdeadbeef])
        .collect::<Vec<_>>();
    let mut expected = Vec::new();
    for width in [1u16, 2, 4] {
        let mut program = Program::default();
        let mut cases = Vec::new();
        let mask = match width {
            1 => 0xff,
            2 => 0xffff,
            _ => u32::MAX,
        };
        for (op_number, op) in [
            Binary::Add,
            Binary::Sub,
            Binary::And,
            Binary::Or,
            Binary::Xor,
            Binary::Mul,
        ]
        .into_iter()
        .enumerate()
        {
            for &constant in CONSTANTS {
                for reverse in [false, true] {
                    for dst in [1usize, 2, 3] {
                        let name = format!(
                            "constant_arithmetic_{width}_{op_number}_{constant}_{}_{dst}",
                            u8::from(reverse)
                        );
                        let ty = ValueType {
                            size: width,
                            signed: false,
                        };
                        program.functions.push(Function {
                            name: name.clone(),
                            params: vec![0],
                            return_type: Some(ty),
                            locals: vec![Local {
                                name: "value".into(),
                                size: width,
                                alignment: 1,
                                volatile: false,
                            }],
                            values: vec![ValueType::WORD, ty, ty, ty],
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
                                Inst::Const {
                                    dst: 2,
                                    value: constant & mask,
                                },
                                Inst::Binary {
                                    dst,
                                    op,
                                    lhs: if reverse { 2 } else { 1 },
                                    rhs: if reverse { 1 } else { 2 },
                                },
                                Inst::Return(Some(dst)),
                            ],
                        });
                        program.roots.push(name.clone());
                        cases.push((name, op_number, constant & mask, reverse));
                    }
                }
            }
        }
        let mut native = Native::from_program(&program, "constant-arithmetic");
        for (name, op, constant, reverse) in cases {
            for &value in &values {
                let value = value & mask;
                let (a, b) = if reverse {
                    (constant, value)
                } else {
                    (value, constant)
                };
                let want = match op {
                    0 => a.wrapping_add(b),
                    1 => a.wrapping_sub(b),
                    2 => a & b,
                    3 => a | b,
                    4 => a ^ b,
                    _ => a.wrapping_mul(b),
                } & mask;
                assert_eq!(native.call(&name, &[value]), want, "{name} {value:x}");
                expected.extend_from_slice(&want.to_le_bytes());
            }
        }
    }
    let values = values
        .iter()
        .map(|v| format!("{v}UL"))
        .collect::<Vec<_>>()
        .join(",");
    let constants = CONSTANTS
        .iter()
        .map(|v| format!("{v}UL"))
        .collect::<Vec<_>>()
        .join(",");
    let main = format!(
        r#"
#include <stdio.h>
static const uint32_t values[]={{ {values} }},constants[]={{ {constants} }};
static void putvalue(uint32_t value){{uint8_t j;for(j=0;j<4u;++j){{putchar((uint8_t)value);value>>=8;}}}}
int main(void){{uint8_t width,op,k,reverse,alias;uint16_t i;uint32_t value,constant,a,b,result,mask;
for(width=0;width<3u;++width){{mask=width==0u?0xffUL:width==1u?0xffffUL:UINT32_MAX;
for(op=0;op<6u;++op){{for(k=0;k<15u;++k){{constant=constants[k]&mask;for(reverse=0;reverse<2u;++reverse){{for(alias=0;alias<3u;++alias){{for(i=0;i<281u;++i){{
value=values[i]&mask;a=reverse!=0u?constant:value;b=reverse!=0u?value:constant;
switch(op){{case 0:result=a+b;break;case 1:result=a-b;break;case 2:result=a&b;break;case 3:result=a|b;break;case 4:result=a^b;break;default:result=a*b;break;}}putvalue(result&mask);
}}}}}}}}}}}}return 0;}}
"#
    );
    for host in hosts(&main) {
        assert_eq!(host, expected);
    }
}

#[test]
fn bounded_stride_products_preserve_the_first_high_bit() {
    for (mask, stride, fits) in [
        (15, 17, true), // Exactly 255.
        (15, 18, false),
        (31, 8, true),
        (63, 8, false),
        (7, 35, true),
        (15, 35, false),
    ] {
        let source = format!(
            "#include <stdint.h>\nuint16_t offset(uint8_t x) {{ return (uint16_t)(x & {mask}u) * {stride}u; }}"
        );
        let p = c99::compile(&source, &[], &["offset".into()], true).unwrap();
        let mut image = Native::from_program(&p, "narrow");
        let mut baseline = Native::from_program_options(
            &p,
            "wide",
            z80::backend::EmitOptions {
                address_retention: false,
                ..Default::default()
            },
        );
        let mut clocks = [0u64; 2];
        for x in 0..=255u32 {
            let expected = (x & mask) * stride;
            for (slot, native) in [&mut image, &mut baseline].into_iter().enumerate() {
                assert_eq!(native.call("offset", &[x]), expected, "{source} ({x})");
                clocks[slot] += native.cpu.cycles;
            }
        }
        if fits && !stride.is_power_of_two() {
            assert!(clocks[0] < clocks[1], "{source}: {clocks:?}");
            assert!(image.code_bytes <= baseline.code_bytes);
        } else {
            // A shift may already be the best byte sequence. Going beyond
            // 255 must preserve the high product bits on every input.
            assert!(clocks[0] <= clocks[1], "{source}: {clocks:?}");
        }
    }
}

#[test]
fn exact_widening_multiply_constants_keep_every_high_product_bit() {
    use c99::ir::{Address, Function, Inst, Local, Program, ValueType};
    const CONSTANTS: &[u8] = &[0, 1, 2, 3, 5, 16, 32, 127, 128, 255];
    let mut program = Program::default();
    let mut cases = Vec::new();
    for &constant in CONSTANTS {
        for reverse in [false, true] {
            let name = format!("widen_constant_{constant}_{}", u8::from(reverse));
            program.functions.push(Function {
                name: name.clone(),
                params: vec![0],
                return_type: Some(ValueType::WORD),
                locals: vec![Local {
                    name: "value".into(),
                    size: 1,
                    alignment: 1,
                    volatile: false,
                }],
                values: vec![
                    ValueType::WORD,
                    ValueType::BYTE,
                    ValueType::BYTE,
                    ValueType::WORD,
                ],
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
                    Inst::Const {
                        dst: 2,
                        value: constant.into(),
                    },
                    Inst::WideningMul {
                        dst: 3,
                        lhs: if reverse { 2 } else { 1 },
                        rhs: if reverse { 1 } else { 2 },
                    },
                    Inst::Return(Some(3)),
                ],
            });
            program.roots.push(name.clone());
            cases.push((name, constant));
        }
    }
    let mut native = Native::from_program(&program, "constant-widening");
    let mut expected = Vec::new();
    for (name, constant) in cases {
        for value in 0..256u32 {
            let want = u32::from(constant) * value;
            assert_eq!(native.call(&name, &[value]), want, "{name} {value}");
            expected.extend_from_slice(&(want as u16).to_le_bytes());
        }
    }
    let main = r#"
#include <stdio.h>
static const uint8_t constants[]={0,1,2,3,5,16,32,127,128,255};
int main(void){uint8_t k,reverse;uint16_t value,result;
for(k=0;k<10u;++k){for(reverse=0;reverse<2u;++reverse){for(value=0;value<256u;++value){result=reverse!=0u?(uint16_t)(constants[k]*value):(uint16_t)(value*constants[k]);putchar((uint8_t)result);putchar((uint8_t)(result>>8));}}}return 0;}
"#;
    for host in hosts(main) {
        assert_eq!(host, expected);
    }
}

#[test]
fn addressed_ir_values_keep_each_volatile_read_even_when_the_register_matches() {
    use c99::ir::{Address, Binary, Function, Inst, Local, Program, ValueType};
    let program = Program {
        roots: vec!["volatile_snapshot".into()],
        functions: vec![Function {
            name: "volatile_snapshot".into(),
            params: vec![0],
            return_type: Some(ValueType::WORD),
            locals: vec![Local {
                name: "value".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            }],
            values: vec![
                ValueType::WORD,
                ValueType::BYTE,
                ValueType::WORD,
                ValueType::BYTE,
                ValueType::BYTE,
                ValueType::WORD,
                ValueType::WORD,
                ValueType::WORD,
            ],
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
                Inst::Address {
                    dst: 2,
                    address: Address::Value(1),
                },
                Inst::Load {
                    dst: 3,
                    address: 2,
                    volatile: true,
                },
                Inst::Load {
                    dst: 4,
                    address: 2,
                    volatile: true,
                },
                Inst::Cast {
                    dst: 5,
                    src: 3,
                    boolean: false,
                },
                Inst::Cast {
                    dst: 6,
                    src: 4,
                    boolean: false,
                },
                Inst::Binary {
                    dst: 7,
                    op: Binary::Add,
                    lhs: 5,
                    rhs: 6,
                },
                Inst::Return(Some(7)),
            ],
        }],
        ..Program::default()
    };
    let mut native = Native::from_program(&program, "escaped-volatile");
    let at = native.symbols["__eb_value_volatile_snapshot_1"];
    native.cpu.trace(at, 1);
    for value in 0..=255u8 {
        assert_eq!(
            native.call("volatile_snapshot", &[value.into()]),
            u32::from(value) * 2
        );
        assert_eq!(
            native.cpu.accesses,
            vec![
                Access::Write { address: at, value },
                Access::Read { address: at, value },
                Access::Read { address: at, value }
            ]
        );
    }
}

const CALL_SOURCE: &str = include_str!("fixtures/z80_calls.c");
fn call_byte(value: u8, salt: u8) -> u8 {
    if value & 1 != 0 {
        (value ^ salt).wrapping_add(3)
    } else {
        value.wrapping_add(salt) ^ 0x55
    }
}
fn call_word(value: u16, salt: u8) -> u16 {
    if value & 0x100 != 0 {
        value.wrapping_add(0x1234) ^ u16::from(salt)
    } else {
        value.wrapping_sub(0x101).wrapping_add(u16::from(salt) << 8)
    }
}
fn call_dword(value: u32, salt: u16) -> u32 {
    if value & 1 != 0 {
        (value ^ (u32::from(salt) << 16)).wrapping_add(0x12345678)
    } else {
        value.rotate_left(13) ^ u32::from(salt)
    }
}
fn call_mix(a: u8, b: u16, c: u32) -> u32 {
    let first = call_dword(c, b);
    let second = call_byte(a, c as u8);
    let third = call_word(b, second);
    let fourth = call_dword(c ^ first, third);
    let nested_a = call_byte(second, third as u8);
    let nested_b = call_word(third, nested_a);
    let nested = call_dword(fourth, nested_b) ^ (u32::from(nested_b) << 8) ^ u32::from(nested_a);
    first ^ fourth ^ nested ^ (u32::from(third) << 8) ^ u32::from(second)
}
fn call_mutate(value: u16, delta: u8) -> u16 {
    if delta & 1 != 0 {
        value.wrapping_add(u16::from(delta) + 1)
    } else {
        value ^ (u16::from(delta) << 8)
    }
}
fn call_local_pointer(value: u16, delta: u8) -> u32 {
    let local = call_mutate(value, delta);
    let second = local.wrapping_mul(2) ^ call_mutate(local, delta.wrapping_add(1));
    (u32::from(value ^ second ^ local) << 16) | u32::from(call_mutate(local, delta.wrapping_add(2)))
}
fn call_public(a: u16, b: u8) -> u16 {
    if b & 1 != 0 {
        a.wrapping_add(b.into())
    } else {
        a ^ (u16::from(b) << 8)
    }
}
fn call_volatile(a: u16, b: u8) -> u16 {
    let later = a.wrapping_add(b.into());
    if b & 1 != 0 {
        a ^ later
    } else {
        a.wrapping_add(later)
    }
}
fn call_signed(a: u32, b: i16, c: i8) -> u32 {
    let first = if c < 0 {
        c.wrapping_add(3)
    } else {
        c.wrapping_sub(5)
    };
    let second = if first & 1 != 0 {
        b >> ((first as u8) & 15)
    } else {
        (b as u16 ^ 0x8a5a) as i16
    };
    let third = if first < 0 {
        ((a as i32) >> 8) as u32 ^ (first as i32 as u32)
    } else {
        a ^ (u32::from(first as u8) << 24)
    };
    third ^ (u32::from(second as u16) << 8) ^ (first as i32 as u32)
}

#[test]
fn nested_byte_calls_preserve_previous_results_against_handwritten_and_hosts() {
    let mut raw = Native::from_source(CALL_SOURCE, &["z_hand_nested"], false);
    let mut opt = Native::from_source(CALL_SOURCE, &["z_hand_nested"], true);
    opt.install_hand_source(include_str!("fixtures/z80_calls_hand.asm"));
    let mut expected = Vec::new();
    for a in 0..256u32 {
        for b in 0..256u32 {
            let want = (u32::from(call_byte(a as u8, b as u8)) << 8)
                | u32::from(call_byte(b as u8, a as u8));
            for native in [&mut raw, &mut opt] {
                assert_eq!(
                    native.call("z_hand_nested", &[a, b]),
                    want,
                    "nested {a} {b}"
                );
            }
            opt.arguments("z_hand_nested", &[a, b]);
            opt.cpu.call(opt.symbols["hand_nested"]).unwrap();
            assert_eq!(opt.result("z_hand_nested"), want);
            expected.extend_from_slice(&(want as u16).to_le_bytes());
        }
    }
    let main = r#"
#include <stdio.h>
int main(void){uint16_t a,b,result;for(a=0;a<256u;++a){for(b=0;b<256u;++b){result=z_hand_nested((uint8_t)a,(uint8_t)b);putchar((uint8_t)result);putchar((uint8_t)(result>>8));}}return 0;}
"#;
    for host in hosts_source(CALL_SOURCE, main) {
        assert_eq!(host, expected);
    }
}

#[test]
fn nested_calls_keep_wide_results_parameters_signed_values_and_local_pointers() {
    let roots = [
        "z_call_mix",
        "z_call_local_pointer",
        "z_public_word",
        "z_call_public",
        "z_call_volatile",
        "z_call_signed",
        "z_call_volatile_one",
        "z_call_volatile_unused",
        "z_call_tail_pointer",
    ];
    let mut raw = Native::from_source(CALL_SOURCE, &roots, false);
    let mut opt = Native::from_source(CALL_SOURCE, &roots, true);
    let mut expected = Vec::new();
    for &a in EDGES {
        for &b in EDGES {
            for salt in [0u8, 1, 7, 127, 128, 255] {
                let c = a.rotate_left(13) ^ b;
                let word = b as u16;
                let first = call_volatile(word, salt);
                let second = call_volatile(word ^ 0x5555, salt.wrapping_add(1));
                let unused = if word & 1 != 0 { 1 } else { 2 };
                let cases = [
                    (
                        "z_call_mix",
                        vec![a & 255, b, c],
                        call_mix(a as u8, word, c),
                    ),
                    (
                        "z_call_local_pointer",
                        vec![b, u32::from(salt)],
                        call_local_pointer(word, salt),
                    ),
                    (
                        "z_public_word",
                        vec![b, u32::from(salt)],
                        u32::from(call_public(word, salt)),
                    ),
                    (
                        "z_call_public",
                        vec![b, u32::from(salt)],
                        (u32::from(call_public(word, salt)) << 16)
                            | u32::from(call_public(word ^ 0x5aa5, salt.wrapping_add(1))),
                    ),
                    (
                        "z_call_volatile",
                        vec![b, u32::from(salt)],
                        (u32::from(first) << 16) | u32::from(second ^ unused),
                    ),
                    (
                        "z_call_signed",
                        vec![c, b, u32::from(salt)],
                        call_signed(c, word as i16, salt as i8),
                    ),
                    (
                        "z_call_tail_pointer",
                        vec![b, u32::from(salt)],
                        u32::from(word ^ call_mutate(word, salt)),
                    ),
                ];
                for (name, args, want) in cases {
                    for native in [&mut raw, &mut opt] {
                        assert_eq!(native.call(name, &args), want, "{name} {args:x?}");
                    }
                    expected.extend_from_slice(&want.to_le_bytes());
                }
            }
        }
    }
    // The callee's volatile parameter object must be materialized, and each
    // source read is a physical little-endian transfer even across two calls.
    for native in [&mut raw, &mut opt] {
        let at = native.symbols["__eb_local_private_volatile_0"];
        let unused_at = native.symbols["__eb_local_private_unused_volatile_0"];
        for a in [0u16, 1, 255, 256, 0x7fff, 0x8000, 0xffff] {
            for b in [0u8, 1, 7, 127, 128, 255] {
                native.cpu.clear_trace();
                native.cpu.trace(at, 2);
                let want = (u32::from(call_volatile(a, b)) << 16)
                    | u32::from(call_volatile(a ^ 0x5555, b.wrapping_add(1)));
                assert_eq!(
                    native.call("z_call_volatile_one", &[u32::from(a), u32::from(b)]),
                    want
                );
                let mut trace = Vec::new();
                for (value, step) in [(a, b), (a ^ 0x5555, b.wrapping_add(1))] {
                    let later = value.wrapping_add(step.into());
                    for (write, number) in [
                        (true, value),
                        (false, value),
                        (false, value),
                        (true, later),
                        (false, later),
                    ] {
                        for (byte, value) in number.to_le_bytes().into_iter().enumerate() {
                            trace.push(if write {
                                Access::Write {
                                    address: at + byte as u16,
                                    value,
                                }
                            } else {
                                Access::Read {
                                    address: at + byte as u16,
                                    value,
                                }
                            });
                        }
                    }
                }
                assert_eq!(native.cpu.accesses, trace);
                native.cpu.clear_trace();
                native.cpu.trace(unused_at, 1);
                assert_eq!(
                    native.call("z_call_volatile_unused", &[u32::from(b), u32::from(a & 1)]),
                    if a & 1 != 0 { 1 } else { 2 }
                );
                assert_eq!(
                    native.cpu.accesses,
                    vec![Access::Write {
                        address: unused_at,
                        value: b
                    }]
                );
            }
        }
        native.cpu.clear_trace();
    }
    let values = EDGES
        .iter()
        .map(|v| format!("{v}UL"))
        .collect::<Vec<_>>()
        .join(",");
    let main = format!(
        r#"
#include <stdio.h>
static const uint32_t values[]={{ {values} }};static const uint8_t salts[]={{0,1,7,127,128,255}};
static void putvalue(uint32_t value){{uint8_t k;for(k=0;k<4u;++k){{putchar((uint8_t)value);value>>=8;}}}}
int main(void){{uint8_t i,j,k,salt;uint32_t a,b,c;for(i=0;i<20u;++i){{for(j=0;j<20u;++j){{for(k=0;k<6u;++k){{a=values[i];b=values[j];c=((a<<13)|(a>>19))^b;salt=salts[k];
putvalue(z_call_mix((uint8_t)a,(uint16_t)b,c));putvalue(z_call_local_pointer((uint16_t)b,salt));putvalue(z_public_word((uint16_t)b,salt));putvalue(z_call_public((uint16_t)b,salt));putvalue(z_call_volatile((uint16_t)b,salt));putvalue(z_call_signed(c,(int16_t)b,(int8_t)salt));putvalue(z_call_tail_pointer((uint16_t)b,salt));
}}}}}}return 0;}}
"#
    );
    for host in hosts_source(CALL_SOURCE, &main) {
        assert_eq!(host, expected);
    }
}

fn call_snapshot(memory: &mut [u8; 64], index: u8) -> u16 {
    let at = usize::from(index & 31);
    let first = memory[at];
    let mut result = 0;
    for shift in [8u8, 0] {
        memory[at] = if memory[at] & 1 != 0 {
            memory[at].wrapping_add(7)
        } else {
            memory[at] ^ 0x55
        };
        result |= u16::from(first.wrapping_add(memory[at])) << shift;
    }
    result
}
fn call_loop(memory: &mut [u8; 64], seed: u8, base: u16, count: u8, selector: u8) -> u16 {
    let mut p = usize::from(selector & 7);
    let mut sum = base;
    for i in 0..count {
        let saved = memory[p];
        let value = if (i ^ selector) & 1 != 0 {
            call_byte(saved, seed)
        } else {
            call_byte(seed, saved)
        };
        let q = if value & 0x80 != 0 { p + 1 } else { p };
        memory[q] = value.wrapping_add(i);
        sum = sum.wrapping_add(u16::from(saved) + u16::from(memory[p]));
        if i & 3 == 2 {
            sum = call_word(sum, memory[q]);
        }
        p = (p + 1) & 31;
    }
    sum ^ (u16::from(memory[usize::from(selector & 31)]) << 8)
}
#[test]
fn call_barriers_and_loop_joins_preserve_captured_bytes_and_induction_addresses() {
    let roots = ["z_call_snapshot", "z_call_loop"];
    let mut raw = Native::from_source(CALL_SOURCE, &roots, false);
    let mut opt = Native::from_source(CALL_SOURCE, &roots, true);
    let mut expected = Vec::new();
    for seed in [0u8, 1, 127, 128, 255] {
        for index in 0..256u16 {
            let initial = std::array::from_fn(|i| (i as u8).wrapping_mul(13).wrapping_add(seed));
            let mut want = initial;
            let result = call_snapshot(&mut want, index as u8);
            for native in [&mut raw, &mut opt] {
                let at = usize::from(native.symbols["call_memory"]);
                native.cpu.memory[at..at + 64].copy_from_slice(&initial);
                assert_eq!(
                    native.call("z_call_snapshot", &[index.into()]),
                    u32::from(result)
                );
                assert_eq!(&native.cpu.memory[at..at + 64], &want);
            }
            expected.extend_from_slice(&result.to_le_bytes());
            expected.extend_from_slice(&want);
        }
    }
    for seed in [0u8, 1, 127, 128, 255] {
        for selector in 0..32u8 {
            for count in [0u8, 1, 2, 3, 4, 7, 15, 31, 32, 33, 63] {
                let initial =
                    std::array::from_fn(|i| (i as u8).wrapping_mul(13).wrapping_add(seed));
                let base = 0xf017u16.wrapping_add(u16::from(selector) * 257);
                let mut want = initial;
                let result = call_loop(&mut want, seed, base, count, selector);
                for native in [&mut raw, &mut opt] {
                    let at = usize::from(native.symbols["call_memory"]);
                    native.cpu.memory[at..at + 64].copy_from_slice(&initial);
                    assert_eq!(
                        native.call(
                            "z_call_loop",
                            &[
                                u32::from(seed),
                                u32::from(base),
                                u32::from(count),
                                u32::from(selector)
                            ]
                        ),
                        u32::from(result),
                        "loop seed{seed} selector{selector} count{count}"
                    );
                    assert_eq!(&native.cpu.memory[at..at + 64], &want);
                }
                expected.extend_from_slice(&result.to_le_bytes());
                expected.extend_from_slice(&want);
            }
        }
    }
    let main = r#"
#include <stdio.h>
static const uint8_t seeds[]={0,1,127,128,255},counts[]={0,1,2,3,4,7,15,31,32,33,63};
static void reset(uint8_t seed){uint8_t i;for(i=0;i<64u;++i){call_memory[i]=(uint8_t)(i*13u+seed);}}
static void output(uint16_t value){uint8_t i;putchar((uint8_t)value);putchar((uint8_t)(value>>8));for(i=0;i<64u;++i){putchar(call_memory[i]);}}
int main(void){uint8_t s,selector,k;uint16_t index,base;
for(s=0;s<5u;++s){for(index=0;index<256u;++index){reset(seeds[s]);output(z_call_snapshot((uint8_t)index));}}
for(s=0;s<5u;++s){for(selector=0;selector<32u;++selector){for(k=0;k<11u;++k){reset(seeds[s]);base=(uint16_t)(0xf017u+(uint16_t)selector*257u);output(z_call_loop(seeds[s],base,counts[k],selector));}}}return 0;}
"#;
    for host in hosts_source(CALL_SOURCE, main) {
        assert_eq!(host, expected);
    }
}

fn packed_call_program(escaped: bool) -> c99::ir::Program {
    use c99::ir::{Address, Binary, Function, Inst, Local, Object, Program, Relocation, ValueType};
    let dword = ValueType {
        size: 4,
        signed: false,
    };
    let locals = || {
        [1u16, 2, 4]
            .into_iter()
            .enumerate()
            .map(|(i, size)| Local {
                name: format!("arg{i}"),
                size,
                alignment: 1,
                volatile: false,
            })
            .collect::<Vec<_>>()
    };
    let initial = || {
        vec![
            Inst::Address {
                dst: 0,
                address: Address::Local(0),
            },
            Inst::Address {
                dst: 1,
                address: Address::Local(1),
            },
            Inst::Address {
                dst: 2,
                address: Address::Local(2),
            },
            Inst::Load {
                dst: 3,
                address: 0,
                volatile: false,
            },
            Inst::Load {
                dst: 4,
                address: 1,
                volatile: false,
            },
            Inst::Load {
                dst: 5,
                address: 2,
                volatile: false,
            },
        ]
    };
    let mut helper = Function {
        name: "packed_helper".into(),
        params: vec![0, 1, 2],
        return_type: Some(dword),
        locals: locals(),
        values: vec![
            ValueType::WORD,
            ValueType::WORD,
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::WORD,
            dword,
            dword,
            dword,
            dword,
            dword,
            dword,
            dword,
        ],
        instructions: initial(),
    };
    helper.instructions.extend([
        Inst::Cast {
            dst: 6,
            src: 3,
            boolean: false,
        },
        Inst::Cast {
            dst: 7,
            src: 4,
            boolean: false,
        },
        Inst::Const { dst: 8, value: 8 },
        Inst::Binary {
            dst: 9,
            op: Binary::Shl,
            lhs: 7,
            rhs: 8,
        },
        Inst::Binary {
            dst: 10,
            op: Binary::Add,
            lhs: 5,
            rhs: 9,
        },
        Inst::Binary {
            dst: 11,
            op: Binary::Xor,
            lhs: 10,
            rhs: 6,
        },
        Inst::Return(Some(11)),
    ]);
    let mut root = Function {
        name: "packed_root".into(),
        params: vec![0, 1, 2],
        return_type: Some(dword),
        locals: locals(),
        values: vec![
            ValueType::WORD,
            ValueType::WORD,
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::WORD,
            dword,
            dword,
            ValueType::BYTE,
            ValueType::WORD,
            dword,
        ],
        instructions: initial(),
    };
    root.instructions.extend([
        Inst::Call {
            dst: Some(5),
            function: "packed_helper".into(),
            args: vec![3, 4, 5],
        },
        Inst::Copy { dst: 6, src: 5 },
        Inst::Const {
            dst: 7,
            value: 0x5a,
        },
        Inst::Const {
            dst: 8,
            value: 0x1234,
        },
        Inst::Binary {
            dst: 3,
            op: Binary::Xor,
            lhs: 3,
            rhs: 7,
        },
        Inst::Binary {
            dst: 4,
            op: Binary::Add,
            lhs: 4,
            rhs: 8,
        },
        Inst::Call {
            dst: Some(5),
            function: "packed_helper".into(),
            args: vec![3, 4, 5],
        },
        Inst::Binary {
            dst: 9,
            op: Binary::Xor,
            lhs: 5,
            rhs: 6,
        },
        Inst::Return(Some(9)),
    ]);
    let mut program = Program {
        functions: vec![helper, root],
        roots: vec!["packed_root".into()],
        ..Program::default()
    };
    if escaped {
        program.objects.push(Object {
            placement: Default::default(),
            name: "escaped_function".into(),
            data: vec![0, 0],
            relocations: vec![Relocation {
                offset: 0,
                symbol: "packed_helper".into(),
                addend: 0,
            }],
            read_only: true,
            alignment: 1,
        });
        program.functions.push(Function {
            name: "packed_address".into(),
            params: vec![],
            return_type: Some(ValueType::WORD),
            locals: vec![],
            values: vec![ValueType::WORD],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Global("packed_helper".into()),
                },
                Inst::Return(Some(0)),
            ],
        });
        program.roots.push("packed_address".into());
    }
    program
}
#[test]
fn mutable_ir_call_arguments_and_old_results_survive_packed_registers_and_escape_abi() {
    let mut expected = Vec::new();
    for escaped in [false, true] {
        let program = packed_call_program(escaped);
        for register_abi in [false, true] {
            for cfg_registers in [false, true] {
                let mut native = Native::from_program_options(
                    &program,
                    "packed-calls",
                    z80::backend::EmitOptions {
                        register_abi,
                        cfg_registers,
                        ..Default::default()
                    },
                );
                if escaped {
                    let address = native.symbols["__eb_fn_packed_helper"];
                    assert_eq!(native.call("packed_address", &[]), u32::from(address));
                    native.symbols.insert("packed_helper".into(), address);
                }
                for &a in EDGES {
                    for &b in EDGES {
                        let c = a.rotate_left(17) ^ b;
                        let first = c.wrapping_add((b as u16 as u32) << 8) ^ (a as u8 as u32);
                        let second = first
                            .wrapping_add(u32::from((b as u16).wrapping_add(0x1234)) << 8)
                            ^ u32::from(a as u8 ^ 0x5a);
                        let want = first ^ second;
                        assert_eq!(
                            native.call("packed_root", &[a, b, c]),
                            want,
                            "escaped{escaped} {a:x} {b:x}"
                        );
                        expected.extend_from_slice(&want.to_le_bytes());
                        if escaped {
                            assert_eq!(native.call("packed_helper", &[a, b, c]), first);
                        }
                    }
                }
            }
        }
    }
    let values = EDGES
        .iter()
        .map(|v| format!("{v}UL"))
        .collect::<Vec<_>>()
        .join(",");
    let main = format!(
        r#"
#include <stdio.h>
static const uint32_t values[]={{ {values} }};
static uint32_t reference_helper(uint8_t a,uint16_t b,uint32_t c){{return (c+((uint32_t)b<<8))^a;}}
static uint32_t reference_root(uint8_t a,uint16_t b,uint32_t c){{uint32_t first=reference_helper(a,b,c);c=reference_helper((uint8_t)(a^0x5au),(uint16_t)(b+0x1234u),first);return c^first;}}
int main(void){{uint8_t escaped,i,j,k;uint32_t a,b,c,value;for(escaped=0;escaped<8u;++escaped){{for(i=0;i<20u;++i){{for(j=0;j<20u;++j){{a=values[i];b=values[j];c=((a<<17)|(a>>15))^b;value=reference_root((uint8_t)a,(uint16_t)b,c);for(k=0;k<4u;++k){{putchar((uint8_t)value);value>>=8;}}}}}}}}return 0;}}
"#
    );
    for host in hosts_source(CALL_SOURCE, &main) {
        assert_eq!(host, expected);
    }
}

#[test]
fn private_register_returns_preserve_zero_and_sign_extension_across_nested_calls() {
    use c99::ir::{Address, Binary, Function, Inst, Local, Program, ValueType};
    let mut program = Program::default();
    let mut cases = Vec::new();
    for (source_width, result_width) in [(1u16, 2u16), (1, 4), (2, 4)] {
        for signed in [false, true] {
            let stem = format!(
                "call_extend_{source_width}_{result_width}_{}",
                u8::from(signed)
            );
            let helper = format!("{stem}_helper");
            let source = ValueType {
                size: source_width,
                signed,
            };
            let result = ValueType {
                size: result_width,
                signed: false,
            };
            let locals = || {
                vec![Local {
                    name: "input".into(),
                    size: source_width,
                    alignment: 1,
                    volatile: false,
                }]
            };
            program.functions.push(Function {
                name: helper.clone(),
                params: vec![0],
                return_type: Some(result),
                locals: locals(),
                values: vec![ValueType::WORD, source, result],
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
                    Inst::Cast {
                        dst: 2,
                        src: 1,
                        boolean: false,
                    },
                    Inst::Return(Some(2)),
                ],
            });
            program.functions.push(Function {
                name: stem.clone(),
                params: vec![0],
                return_type: Some(result),
                locals: locals(),
                values: vec![
                    ValueType::WORD,
                    source,
                    result,
                    result,
                    source,
                    source,
                    result,
                    result,
                    result,
                ],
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
                    Inst::Call {
                        dst: Some(2),
                        function: helper.clone(),
                        args: vec![1],
                    },
                    Inst::Copy { dst: 3, src: 2 },
                    Inst::Const {
                        dst: 4,
                        value: if source_width == 1 { 0x51 } else { 0x8151 },
                    },
                    Inst::Binary {
                        dst: 5,
                        op: Binary::Xor,
                        lhs: 1,
                        rhs: 4,
                    },
                    Inst::Call {
                        dst: Some(6),
                        function: helper,
                        args: vec![5],
                    },
                    Inst::Rotate {
                        dst: 7,
                        src: 6,
                        left: 3,
                    },
                    Inst::Binary {
                        dst: 8,
                        op: Binary::Xor,
                        lhs: 3,
                        rhs: 7,
                    },
                    Inst::Return(Some(8)),
                ],
            });
            program.roots.push(stem.clone());
            cases.push((stem, source_width, result_width, signed));
        }
    }
    let values = (0u32..256).chain(EDGES.iter().copied()).collect::<Vec<_>>();
    let mut expected = Vec::new();
    for register_abi in [false, true] {
        for cfg_registers in [false, true] {
            let mut native = Native::from_program_options(
                &program,
                "call-extensions",
                z80::backend::EmitOptions {
                    register_abi,
                    cfg_registers,
                    ..Default::default()
                },
            );
            for (name, source_width, result_width, signed) in &cases {
                let result_mask = if *result_width == 2 { 0xffff } else { u32::MAX };
                let extend = |value: u32| {
                    if *signed {
                        if *source_width == 1 {
                            value as i8 as i32 as u32
                        } else {
                            value as i16 as i32 as u32
                        }
                    } else if *source_width == 1 {
                        value & 255
                    } else {
                        value & 65535
                    }
                };
                for &value in &values {
                    let first = extend(value) & result_mask;
                    let second = extend(value ^ if *source_width == 1 { 0x51 } else { 0x8151 })
                        & result_mask;
                    let rotated = if *result_width == 2 {
                        u32::from((second as u16).rotate_left(3))
                    } else {
                        second.rotate_left(3)
                    };
                    let want = first ^ rotated;
                    assert_eq!(
                        native.call(name, &[value]),
                        want,
                        "{name} value{value:x} abi{register_abi} cfg{cfg_registers}"
                    );
                    expected.extend_from_slice(&want.to_le_bytes());
                }
            }
        }
    }
    let values = values
        .iter()
        .map(|v| format!("{v}UL"))
        .collect::<Vec<_>>()
        .join(",");
    let main = format!(
        r#"
#include <stdio.h>
static const uint32_t values[]={{ {values} }};
static const uint8_t sources[]={{1,1,2}},results[]={{2,4,4}};
static uint32_t extend(uint32_t value,uint8_t source,uint8_t signed_mode){{if(signed_mode!=0u){{return source==1u?(uint32_t)(int32_t)(int8_t)value:(uint32_t)(int32_t)(int16_t)value;}}return source==1u?value&255UL:value&65535UL;}}
int main(void){{uint8_t variant,kind,signed_mode,k,bits;uint16_t i;uint32_t first,second,want,mask;for(variant=0;variant<4u;++variant){{for(kind=0;kind<3u;++kind){{for(signed_mode=0;signed_mode<2u;++signed_mode){{for(i=0;i<276u;++i){{
mask=results[kind]==2u?65535UL:UINT32_MAX;bits=(uint8_t)(results[kind]*8u);first=extend(values[i],sources[kind],signed_mode)&mask;second=extend(values[i]^(sources[kind]==1u?0x51UL:0x8151UL),sources[kind],signed_mode)&mask;want=first^(((second<<3)|(second>>(bits-3u)))&mask);
for(k=0;k<4u;++k){{putchar((uint8_t)want);want>>=8;}}
}}}}}}}}return 0;}}
"#
    );
    for host in hosts_source(CALL_SOURCE, &main) {
        assert_eq!(host, expected);
    }
}

#[test]
fn private_tail_chains_return_all_scalar_widths_with_escaped_leaf_fallback() {
    use c99::ir::{Address, Binary, Function, Inst, Local, Object, Program, Relocation, ValueType};
    let values = (0u32..256).chain(EDGES.iter().copied()).collect::<Vec<_>>();
    let mut expected = Vec::new();
    for width in [1u16, 2, 4] {
        for escaped in [false, true] {
            let ty = ValueType {
                size: width,
                signed: false,
            };
            let mask = match width {
                1 => 255,
                2 => 65535,
                _ => u32::MAX,
            };
            let mut program = Program::default();
            for level in 0..5 {
                let name = format!("tail_level{level}");
                let mut function = Function {
                    name: name.clone(),
                    params: vec![0],
                    return_type: Some(ty),
                    locals: vec![Local {
                        name: "value".into(),
                        size: width,
                        alignment: 1,
                        volatile: false,
                    }],
                    values: vec![ValueType::WORD, ty, ty, ty],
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
                    ],
                };
                if level == 4 {
                    function.instructions.extend([
                        Inst::Const {
                            dst: 2,
                            value: 0x5aa55aa5 & mask,
                        },
                        Inst::Binary {
                            dst: 3,
                            op: Binary::Xor,
                            lhs: 1,
                            rhs: 2,
                        },
                        Inst::Return(Some(3)),
                    ]);
                } else {
                    function.instructions.extend([
                        Inst::Call {
                            dst: Some(2),
                            function: format!("tail_level{}", level + 1),
                            args: vec![1],
                        },
                        Inst::Return(Some(2)),
                    ]);
                }
                program.functions.push(function);
            }
            program.roots.push("tail_level0".into());
            if escaped {
                program.objects.push(Object {
                    placement: Default::default(),
                    name: "tail_entry".into(),
                    data: vec![0, 0],
                    relocations: vec![Relocation {
                        offset: 0,
                        symbol: "tail_level4".into(),
                        addend: 0,
                    }],
                    read_only: true,
                    alignment: 1,
                });
            }
            for register_abi in [false, true] {
                for cfg_registers in [false, true] {
                    let mut native = Native::from_program_options(
                        &program,
                        "tail-chains",
                        z80::backend::EmitOptions {
                            register_abi,
                            cfg_registers,
                            ..Default::default()
                        },
                    );
                    native.cpu.trace(0xff00, 256);
                    for &value in &values {
                        let want = (value ^ 0x5aa55aa5) & mask;
                        assert_eq!(native.call("tail_level0",&[value]),want,"width{width} escaped{escaped} abi{register_abi} cfg{cfg_registers} input{value:x}");
                        expected.extend_from_slice(&want.to_le_bytes());
                        let lowest = native
                            .cpu
                            .accesses
                            .iter()
                            .filter_map(|access| {
                                if let Access::Write { address, .. } = access {
                                    Some(*address)
                                } else {
                                    None
                                }
                            })
                            .min()
                            .unwrap();
                        let expected_depth = if !register_abi {
                            10
                        } else if escaped {
                            6
                        } else {
                            4
                        };
                        assert_eq!(0xfffe-lowest,expected_depth,"tail stack depth width{width} escaped{escaped} abi{register_abi} cfg{cfg_registers}");
                    }
                }
            }
        }
    }
    let values = values
        .iter()
        .map(|v| format!("{v}UL"))
        .collect::<Vec<_>>()
        .join(",");
    let main = format!(
        r#"
#include <stdio.h>
static const uint32_t values[]={{ {values} }};
static uint32_t leaf(uint32_t value){{return value^0x5aa55aa5UL;}}
static uint32_t level3(uint32_t value){{return leaf(value);}}
static uint32_t level2(uint32_t value){{return level3(value);}}
static uint32_t level1(uint32_t value){{return level2(value);}}
int main(void){{uint8_t width,variant,k;uint16_t i;uint32_t value,mask;for(width=0;width<3u;++width){{mask=width==0u?255UL:width==1u?65535UL:UINT32_MAX;for(variant=0;variant<8u;++variant){{for(i=0;i<276u;++i){{value=level1(values[i])&mask;for(k=0;k<4u;++k){{putchar((uint8_t)value);value>>=8;}}}}}}}}return 0;}}
"#
    );
    for host in hosts_source(CALL_SOURCE, &main) {
        assert_eq!(host, expected);
    }
}

#[test]
fn oversized_byte_calls_preserve_the_frame_prefix_and_register_suffix() {
    let source = r#"
        #include <stdint.h>
        uint8_t result[18];
        static void capture(uint8_t a, uint8_t b, uint8_t c, uint8_t d, uint8_t e,
                            uint8_t f, uint8_t g, uint8_t h, uint8_t i) {
            uint8_t *p = result;
            if (a) p += 9;
            p[0]=a; p[1]=b; p[2]=c; p[3]=d; p[4]=e; p[5]=f; p[6]=g; p[7]=h; p[8]=i;
        }
        void run(uint8_t x) {
            capture(0u,x,2u,3u,x+4u,5u,6u,7u,x^8u);
            capture(9u,8u,x,6u,5u,x+4u,3u,x^2u,1u);
        }
    "#;
    let program = c99::compile(source, &[], &["run".to_owned()], true).unwrap();
    for register_abi in [false, true] {
        let mut native = Native::from_program_options(
            &program,
            "byte-suffix",
            z80::backend::EmitOptions {
                register_abi,
                ..Default::default()
            },
        );
        for x in 0..=255u8 {
            native.call("run", &[x.into()]);
            let y = x.wrapping_add(4);
            let start = usize::from(native.symbols["result"]);
            assert_eq!(
                &native.cpu.memory[start..start + 18],
                [0, x, 2, 3, y, 5, 6, 7, x ^ 8, 9, 8, x, 6, 5, y, 3, x ^ 2, 1],
                "input {x}, register ABI {register_abi}"
            );
        }
    }
}

#[test]
fn indexed_argument_reads_keep_order_and_feed_the_register_tuple() {
    let source = r#"
        #include <stdint.h>
        typedef struct { uint8_t flags, payload[13]; } Row;
        Row rows[4];
        uint8_t header[4], result[8];
        static void send(uint8_t a, uint8_t b, uint8_t c, uint8_t d,
                         uint8_t e, uint8_t f, uint8_t g, uint8_t h) {
            result[0]=a; result[1]=b; result[2]=c; result[3]=d;
            result[4]=e; result[5]=f; result[6]=g; result[7]=h;
        }
        void run(uint8_t i) {
            Row *r;
            if (i >= 4u) return;
            r = &rows[i];
            if (r->flags)
                send(header[0], header[1], header[2], header[3],
                     r->payload[1], r->payload[5], r->payload[7], r->payload[12]);
            else
                send(header[3], header[2], header[1], header[0],
                     r->payload[12], r->payload[7], r->payload[5], r->payload[1]);
        }
    "#;
    let program = c99::compile(source, &[], &["run".to_owned()], true).unwrap();
    let mut trial = Native::from_program(&program, "fields");
    let mut control = Native::from_program_options(
        &program,
        "fields-memory",
        z80::backend::EmitOptions {
            indexed_addressing: false,
            ..Default::default()
        },
    );
    let asm = z80::backend::emit(&program).unwrap();
    assert!(
        asm.contains("ld d,(ix+2)") && asm.contains("ld b,(ix+8)"),
        "{asm}"
    );
    assert!(trial.code_bytes < control.code_bytes);
    for native in [&mut trial, &mut control] {
        native.cpu.trace(native.symbols["rows"], 56);
    }
    for seed in 0..=u8::MAX {
        let i = usize::from(seed >> 6);
        let mut data = [0; 56];
        for (k, x) in data.iter_mut().enumerate() {
            *x = seed.wrapping_add(37u8.wrapping_mul(k as u8));
        }
        data[14 * i] = seed & 1;
        let header = [seed, !seed, seed ^ 0x55, seed ^ 0xaa];
        let row = &data[14 * i..];
        let mut payload = [row[2], row[6], row[8], row[13]];
        let mut expected = header;
        if row[0] == 0 {
            payload.reverse();
            expected.reverse();
        }
        for native in [&mut trial, &mut control] {
            let start = usize::from(native.symbols["rows"]);
            let h = usize::from(native.symbols["header"]);
            let out = usize::from(native.symbols["result"]);
            native.cpu.memory[start..start + 56].copy_from_slice(&data);
            native.cpu.memory[h..h + 4].copy_from_slice(&header);
            native.call("run", &[i as u32]);
            assert_eq!(native.cpu.memory[out..out + 4], expected);
            assert_eq!(native.cpu.memory[out + 4..out + 8], payload);
        }
        assert_eq!(trial.cpu.accesses, control.cpu.accesses, "seed {seed}");
        assert!(trial.cpu.cycles < control.cpu.cycles);
    }
}

#[path = "support/parameter_copy.rs"]
mod parameter_copy;

#[test]
fn forward_copy_preserves_overlap_and_returns_the_final_index() {
    let p = c99::compile(parameter_copy::SOURCE, &[], &["move_bytes".into()], true).unwrap();
    let assembly = z80::backend::emit(&p).unwrap();
    assert!(assembly.contains("    ldir\n"), "{assembly}");
    let mut image = Native::from_program(&p, "parameter-copy");
    let base = image.symbols["stream"];
    image.cpu.trace(base, 512);
    let clocks = parameter_copy::exercise(|start, data, expected| {
        image.cpu.memory[base as usize..][..data.len()].copy_from_slice(data);
        assert_eq!(image.call("move_bytes", &[start.into()]), 48);
        let accesses = image.cpu.accesses.iter().map(|&op| match op {
            Access::Read { address, value } => ('R', address - base, value),
            Access::Write { address, value } => ('W', address - base, value),
        });
        assert!(accesses.eq(expected.iter().copied()), "start {start}");
        image.cpu.cycles
    });
    assert!(image.code_bytes <= 24 && clocks < 290_000);
    println!(
        "Z80 forward copy, {} bytes, {clocks} clocks",
        image.code_bytes
    );
}
