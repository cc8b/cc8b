//! Independent native and host oracles for unsigned byte widening products.
mod support;

use eightbit_c::c99::{self, ir::*};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};

static NEXT: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone)]
struct Abi {
    arguments: Vec<usize>,
    result: usize,
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    abi: HashMap<String, Abi>,
    directory: PathBuf,
    assembly: String,
}

fn compile(source: &str, optimized: bool, debug: bool) -> Result<Program, String> {
    c99::compile_with_options(source, &[], None, optimized, debug)
}
fn field(manifest: &str, name: &str) -> usize {
    manifest
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|value| value.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
impl Native {
    fn new(source: &str, optimized: bool, debug: bool) -> Self {
        Self::program(compile(source, optimized, debug).unwrap(), "")
    }
    fn program(program: Program, extra: &str) -> Self {
        let assembly = c99::backend::emit(&program).unwrap();
        Self::assembly(program, assembly, extra)
    }
    fn assembly(program: Program, mut assembly: String, extra: &str) -> Self {
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(extra);
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "widening-mul-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&directory).unwrap();
        let abi = program
            .functions
            .iter()
            .map(|function| {
                (
                    function.name.clone(),
                    Abi {
                        arguments: function
                            .params
                            .iter()
                            .map(|&local| usize::from(function.locals[local].size))
                            .collect(),
                        result: function.return_type.map_or(0, |ty| usize::from(ty.size)),
                    },
                )
            })
            .collect();
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots)
            .unwrap_or_else(|error| panic!("{error}; artifacts {}", directory.display()));
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let symbols = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                (fields.len() == 3 && fields[0] == "al").then(|| {
                    (
                        fields[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(fields[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let mut cpu = Cpu::new(&fs::read(&binary).unwrap(), origin as u16);
        cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        cpu.memory[0x200..origin].fill(0);
        let data = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        Self {
            cpu,
            symbols,
            abi,
            directory,
            assembly,
        }
    }
    fn execute(&mut self, entry: &str, abi_name: &str, args: &[u32]) -> Result<u32, String> {
        let abi = &self.abi[abi_name];
        assert_eq!(args.len(), abi.arguments.len());
        for (index, (&value, &width)) in args.iter().zip(&abi.arguments).enumerate() {
            let address = usize::from(self.symbols[&format!("{abi_name}__arg{index}")]);
            self.cpu.memory[address..address + width]
                .copy_from_slice(&value.to_le_bytes()[..width]);
        }
        self.cpu.call(self.symbols[entry], &[])?;
        let address = usize::from(self.symbols[&format!("{abi_name}__result")]);
        let mut bytes = [0; 4];
        bytes[..abi.result].copy_from_slice(&self.cpu.memory[address..address + abi.result]);
        Ok(u32::from_le_bytes(bytes))
    }
    fn call(&mut self, name: &str, args: &[u32]) -> u32 {
        self.execute(name, name, args)
            .unwrap_or_else(|error| panic!("{name}({args:?}): {error}"))
    }
    fn write_word(&mut self, name: &str, value: u16) {
        let address = usize::from(self.symbols[name]);
        self.cpu.memory[address..address + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn read_word(&self, name: &str) -> u16 {
        let address = usize::from(self.symbols[name]);
        u16::from_le_bytes(self.cpu.memory[address..address + 2].try_into().unwrap())
    }
    fn trap(&mut self, name: &str, args: &[u32]) -> u16 {
        let error = self
            .execute(name, name, args)
            .expect_err("contract failure must not return");
        assert!(
            error.contains("unsupported opcode $00"),
            "expected native BRK, got {error}"
        );
        let stopped = u16::from_str_radix(error.rsplit('$').next().unwrap(), 16).unwrap();
        let at = usize::from(stopped);
        assert_eq!(&self.cpu.memory[at..at + 3], &[0x00, 0xea, 0x4c]);
        assert_eq!(
            u16::from_le_bytes(self.cpu.memory[at + 3..at + 5].try_into().unwrap()),
            stopped
        );
        let site = self.read_word("__eb_contract_site");
        assert_ne!(site, 0, "failure records a nonzero source site");
        site
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "Retained widening multiplication artifacts: {}",
                self.directory.display()
            );
        } else {
            fs::remove_dir_all(&self.directory).unwrap();
        }
    }
}

const MEASURE: &str =
    "#include <stdint.h>\nuint16_t measure(uint8_t a,uint8_t b) {return (uint16_t)a*(uint16_t)b;}";
const HAND: &str = include_str!("fixtures/widening_mul_handwritten_6502.s");

#[test]
fn private_square_calls_read_each_argument_once_in_both_layouts() {
    let source = r#"#include <stdint.h>
        volatile uint8_t port;
        static uint16_t square(uint8_t a) { return (uint16_t)a*a; }
        uint16_t sum(uint8_t n) { return square(n) + square(port); }
    "#;
    let p = c99::compile(source, &[], &["sum".into()], true).unwrap();
    for outline in [true, false] {
        let assembly = c99::backend::emit_with_options(
            &p,
            c99::backend::EmitOptions {
                register_allocation: true,
                outline,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            assembly.matches("__eb_square_lo:").count(),
            usize::from(!outline)
        );
        let mut native = Native::assembly(p.clone(), assembly, "");
        let port = native.symbols["port"];
        for n in 0..=255u32 {
            let x = (n * 113 + 71) & 255;
            native.cpu.memory[usize::from(port)] = x as u8;
            native.cpu.trace_user_memory(true);
            assert_eq!(native.call("sum", &[n]), (n * n + x * x) & 0xffff);
            assert_eq!(native.cpu.memory_accesses().iter().filter(|event| matches!(event, MemoryAccess::Read { address, .. } if *address == port)).count(),1);
            native.cpu.trace_user_memory(false);
        }
    }
}

#[test]
fn speed_squares_share_read_only_data_and_preserve_distinct_volatile_inputs() {
    let source = r#"
        #include <stdint.h>
        volatile uint8_t port;
        uint16_t square(uint8_t x) { return (uint16_t)x*x; }
        uint16_t adjacent(uint8_t x) { ++x; return 1u+(uint16_t)x*x; }
        uint16_t samples(void) {
            uint8_t a = port;
            uint8_t b = port;
            return (uint16_t)a*b;
        }
    "#;
    let p = compile(source, true, false).unwrap();
    for (allocate, outline) in [(false, false), (true, true), (true, false)] {
        let options = c99::backend::EmitOptions {
            register_allocation: allocate,
            outline,
            ..Default::default()
        };
        let asm = c99::backend::emit_with_options(&p, options).unwrap();
        let speed = allocate && !outline;
        for name in ["__eb_square_lo", "__eb_square_hi"] {
            assert_eq!(asm.matches(&format!("{name}:")).count(), usize::from(speed));
            assert_eq!(
                asm.matches(&format!("{name},y")).count(),
                if speed { 2 } else { 0 }
            );
        }
        let mut native = Native::assembly(p.clone(), asm, "");
        let port = native.symbols["port"];
        for x in 0u32..=255 {
            let next = (x + 1) & 255;
            assert_eq!(native.call("square", &[x]), x * x);
            assert_eq!(native.call("adjacent", &[x]), 1 + next * next);
            native.cpu.memory[usize::from(port)] = x as u8;
            native.cpu.trace_user_memory(true);
            assert_eq!(native.call("samples", &[]), x * x);
            assert_eq!(
                native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .filter(|event| {
                        matches!(event, MemoryAccess::Read { address, .. } if *address == port)
                    })
                    .count(),
                2
            );
            native.cpu.trace_user_memory(false);
        }
    }
}

#[test]
fn every_unsigned_byte_pair_matches_full_word_and_dword_products_in_both_modes() {
    let source = r#"
        #include <stdint.h>
        uint16_t product(uint8_t a,uint8_t b) {return (uint16_t)a*(uint16_t)b;}
        uint16_t commuted(uint8_t a,uint8_t b) {return (uint16_t)b*(uint16_t)a;}
        uint16_t square(uint8_t a) {return (uint16_t)a*(uint16_t)a;}
        uint32_t wide(uint8_t a,uint8_t b) {return (uint32_t)a*(uint32_t)b;}
        int16_t signed_bytes(int8_t a,int8_t b) {return a*b;}
    "#;
    for optimized in [false, true] {
        let mut native = Native::new(source, optimized, false);
        for a in 0u32..=255 {
            for b in 0u32..=255 {
                let expected = a * b;
                assert_eq!(native.call("product", &[a, b]), expected);
                assert_eq!(native.call("commuted", &[a, b]), expected);
                assert_eq!(native.call("wide", &[a, b]), expected);
                let signed = i16::from(a as i8) * i16::from(b as i8);
                assert_eq!(
                    native.call("signed_bytes", &[a, b]),
                    u32::from(signed as u16)
                );
            }
            assert_eq!(native.call("square", &[a]), a * a);
        }
    }
}

#[test]
fn widening_product_matches_handwritten_code_and_records_saved_baseline_costs() {
    let program = compile(MEASURE, true, false).unwrap();
    let mut native = Native::program(program.clone(), HAND);
    let generated_bytes = native.symbols["generated_end"] - native.symbols["measure"];
    assert!(
        !native.assembly.contains("jsr __eb_mul2"),
        "a proven byte-pair product must not call the full-word helper"
    );
    let hand_bytes = native.symbols["hand_widening_mul_end"] - native.symbols["hand_widening_mul"];
    assert_eq!(hand_bytes, 30);
    let mut baseline =
        std::env::var_os("EIGHTBIT_WIDENING_BASELINE_COMPILER").map(|baseline_compiler| {
            assert!(
                Path::new(&baseline_compiler).is_file(),
                "EIGHTBIT_WIDENING_BASELINE_COMPILER does not name a compiler file"
            );
            let source = native.directory.join("measure.c");
            let assembly = native.directory.join("baseline.s");
            fs::write(&source, MEASURE).unwrap();
            let result = Command::new(baseline_compiler)
                .arg("--whole-program")
                .arg(&source)
                .arg(&assembly)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            Native::assembly(program, fs::read_to_string(assembly).unwrap(), "")
        });
    let mut cycles = [0u64; 3];
    let mut minimum = [u64::MAX; 3];
    let mut maximum = [0u64; 3];
    for a in 0u32..=255 {
        for b in 0u32..=255 {
            let expected = a * b;
            assert_eq!(native.call("measure", &[a, b]), expected);
            let generated = native.cpu.last_cycles();
            assert_eq!(
                native
                    .execute("hand_widening_mul", "measure", &[a, b])
                    .unwrap(),
                expected
            );
            let hand = native.cpu.last_cycles();
            assert_eq!(hand, 155 + 5 * u64::from(b.count_ones()));
            for (index, cost) in [generated, hand].into_iter().enumerate() {
                cycles[index] += cost;
                minimum[index] = minimum[index].min(cost);
                maximum[index] = maximum[index].max(cost);
            }
            if let Some(baseline) = &mut baseline {
                assert_eq!(baseline.call("measure", &[a, b]), expected);
                let cost = baseline.cpu.last_cycles();
                cycles[2] += cost;
                minimum[2] = minimum[2].min(cost);
                maximum[2] = maximum[2].max(cost);
            }
        }
    }
    let mut report = format!("variant,code_bytes,minimum_cycles,mean_cycles,maximum_cycles\ncurrent,{generated_bytes},{},{},{}\nhandwritten,{hand_bytes},{},{},{}\n",
        minimum[0],cycles[0]/65536,maximum[0],minimum[1],cycles[1]/65536,maximum[1]);
    if let Some(baseline) = &baseline {
        let bytes = baseline.symbols["generated_end"] - baseline.symbols["measure"];
        report.push_str(&format!(
            "saved_baseline,{bytes},{},{},{}\n",
            minimum[2],
            cycles[2] / 65536,
            maximum[2]
        ));
        assert!(
            generated_bytes < bytes,
            "widening multiplication must improve saved full-width code size"
        );
        assert!(
            cycles[0] < cycles[2],
            "widening multiplication must improve saved full-width cycles"
        );
    }
    eprintln!("{report}");
    fs::write(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/widening-mul-costs.csv"),
        report,
    )
    .unwrap();
}

#[test]
fn high_word_inputs_signed_defined_products_and_source_mutations_preserve_semantics() {
    let source = r#"
        #include <stdint.h>
        uint16_t full(uint16_t a,uint16_t b) {return a*b;}
        uint32_t full32(uint16_t a,uint16_t b) {return (uint32_t)a*(uint32_t)b;}
        int16_t promoted(uint8_t a,uint8_t b) {return a*b;}
        uint16_t changed(uint8_t a,uint8_t b) {
            uint16_t result=(uint16_t)a*(uint16_t)b;
            a=17;b=23;
            return result+(uint16_t)a*(uint16_t)b;
        }
        uint16_t self_assign(uint8_t a,uint8_t b) {
            uint16_t result=a;
            result=result*b;
            return result;
        }
        uint16_t alias(uint8_t a,uint8_t b) {
            uint16_t result=a;
            uint16_t *p=&result;
            *p=*p*b;
            return result;
        }
    "#;
    let boundaries = [
        0, 1, 2, 127, 128, 255, 256, 257, 511, 512, 32767, 32768, 65534, 65535,
    ];
    for optimized in [false, true] {
        let mut native = Native::new(source, optimized, false);
        for &a in &boundaries {
            for &b in &boundaries {
                assert_eq!(native.call("full", &[a, b]), (a * b) & 65535);
                assert_eq!(native.call("full32", &[a, b]), a * b);
            }
        }
        for a in 0u32..=255 {
            for b in 0u32..=255 {
                if a * b <= 32767 {
                    assert_eq!(native.call("promoted", &[a, b]), a * b);
                }
            }
            for b in [0, 1, 127, 128, 254, 255] {
                assert_eq!(native.call("changed", &[a, b]), (a * b + 391) & 65535);
                assert_eq!(native.call("self_assign", &[a, b]), a * b);
                assert_eq!(native.call("alias", &[a, b]), a * b);
            }
        }
    }
}

#[test]
fn calls_and_volatile_reads_stay_in_source_order() {
    let source = r#"
        #include <stdint.h>
        volatile uint8_t left_port,right_port,sequence;
        uint8_t left(void) {sequence=(uint8_t)((sequence<<2)|1u);return left_port;}
        uint8_t right(void) {sequence=(uint8_t)((sequence<<2)|2u);return right_port;}
        uint16_t calls(void) {sequence=0;uint8_t a=left();uint8_t b=right();return (uint16_t)a*b;}
        uint16_t reads(void) {uint8_t a=left_port;uint8_t b=right_port;return (uint16_t)a*b;}
    "#;
    for optimized in [false, true] {
        let mut native = Native::new(source, optimized, false);
        let left = native.symbols["left_port"];
        let right = native.symbols["right_port"];
        let sequence = native.symbols["sequence"];
        for a in [0, 1, 127, 128, 255] {
            for b in [0, 1, 127, 128, 255] {
                for function in ["calls", "reads"] {
                    native.cpu.memory[usize::from(left)] = a;
                    native.cpu.memory[usize::from(right)] = b;
                    native.cpu.trace_user_memory(true);
                    assert_eq!(native.call(function, &[]), u32::from(a) * u32::from(b));
                    let reads: Vec<_> = native
                        .cpu
                        .memory_accesses()
                        .iter()
                        .filter_map(|event| match event {
                            MemoryAccess::Read { address, value }
                                if *address == left || *address == right =>
                            {
                                Some((*address, *value))
                            }
                            _ => None,
                        })
                        .collect();
                    assert_eq!(reads, [(left, a), (right, b)]);
                    if function == "calls" {
                        let writes: Vec<_> = native
                            .cpu
                            .memory_accesses()
                            .iter()
                            .filter_map(|event| match event {
                                MemoryAccess::Write { address, value } if *address == sequence => {
                                    Some(*value)
                                }
                                _ => None,
                            })
                            .collect();
                        assert_eq!(writes, [0, 1, 6]);
                    }
                    native.cpu.trace_user_memory(false);
                }
            }
        }
    }
}

#[test]
fn debug_contracts_guard_original_words_before_narrowing_multiplication() {
    let source = r#"
        #include <stdint.h>
        uint16_t observed;
        uint16_t bounded(uint16_t a,uint16_t b) {
            __eightbit_assume(a<256u && b<256u);
            observed=a*b;
            return observed;
        }
        uint16_t overwritten(uint16_t a,uint16_t b) {
            __eightbit_assume(a<256u && b<256u);
            uint16_t product=a*b;
            a=0;b=0;
            observed=product+a+b;
            return observed;
        }
    "#;
    for optimized in [false, true] {
        let mut native = Native::new(source, optimized, true);
        for function in ["bounded", "overwritten"] {
            for args in [[256, 1], [1, 256], [0x8000, 255], [255, 0xffff]] {
                native.write_word("observed", 0xa55a);
                assert_eq!(
                    native.trap(function, &args),
                    if function == "bounded" { 1 } else { 2 }
                );
                assert_eq!(native.read_word("observed"), 0xa55a);
            }
            for a in 0..=255 {
                for b in [0, 1, 127, 128, 254, 255] {
                    assert_eq!(native.call(function, &[a, b]), a * b);
                }
            }
        }
    }
}

#[test]
fn ordinary_clang_and_gcc_sources_match_all_native_unsigned_products() {
    let mut native = Native::new(MEASURE, true, false);
    let mut expected = Vec::with_capacity(131072);
    for a in 0..=255 {
        for b in 0..=255 {
            expected.extend_from_slice(&(native.call("measure", &[a, b]) as u16).to_le_bytes());
        }
    }
    let source = native.directory.join("host.c");
    fs::write(
        &source,
        format!(
            r#"{MEASURE}
        #include <stdio.h>
        int main(void) {{
            for (uint16_t a=0;a<256;++a) for (uint16_t b=0;b<256;++b) {{
                uint16_t product=measure((uint8_t)a,(uint8_t)b);
                putchar((uint8_t)product);putchar((uint8_t)(product>>8));
            }}
            return 0;
        }}"#
        ),
    )
    .unwrap();
    let mut compilers = vec!["clang"];
    for candidate in ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"] {
        if let Ok(version) = Command::new(candidate).arg("--version").output() {
            if version.status.success()
                && !String::from_utf8_lossy(&version.stdout)
                    .to_lowercase()
                    .contains("clang")
            {
                compilers.push(candidate);
                break;
            }
        }
    }
    for compiler in compilers {
        let binary = native.directory.join(format!("host-{compiler}"));
        let build = Command::new(compiler)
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
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{compiler}: {}",
            String::from_utf8_lossy(&build.stderr)
        );
        let run = Command::new(&binary).output().unwrap();
        assert!(run.status.success());
        assert_eq!(
            run.stdout, expected,
            "{compiler} differs from native6502 byte products"
        );
    }
}

#[test]
fn reused_mutable_ir_operands_keep_earlier_products_and_colored_slots_intact() {
    let function = Function {
        name: "reuse".into(),
        params: vec![0, 1],
        return_type: Some(ValueType::WORD),
        locals: vec![
            Local {
                name: "a".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            },
            Local {
                name: "b".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            },
        ],
        values: vec![
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::WORD,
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
            Inst::Address {
                dst: 2,
                address: Address::Local(1),
            },
            // Volatile loads force real saved bytes rather than deferred
            // loads from argument storage. Frame coloring may then reuse
            // last-use operand storage for a product destination.
            Inst::Load {
                dst: 1,
                address: 0,
                volatile: true,
            },
            Inst::Load {
                dst: 3,
                address: 2,
                volatile: true,
            },
            Inst::WideningMul {
                dst: 4,
                lhs: 1,
                rhs: 3,
            },
            Inst::Const { dst: 1, value: 17 },
            Inst::WideningMul {
                dst: 5,
                lhs: 1,
                rhs: 3,
            },
            Inst::Binary {
                dst: 6,
                op: Binary::Add,
                lhs: 4,
                rhs: 5,
            },
            Inst::Return(Some(6)),
        ],
    };
    let mut copied = function.clone();
    copied.name = "copy_snapshot".into();
    copied.values.push(ValueType::BYTE);
    copied.instructions = vec![
        Inst::Address {
            dst: 0,
            address: Address::Local(0),
        },
        Inst::Address {
            dst: 2,
            address: Address::Local(1),
        },
        Inst::Load {
            dst: 1,
            address: 0,
            volatile: true,
        },
        Inst::Load {
            dst: 3,
            address: 2,
            volatile: true,
        },
        Inst::Copy { dst: 7, src: 1 },
        Inst::Const { dst: 1, value: 17 },
        // The copied byte is the old operand even though source ID1 now
        // contains17. Copy forwarding must stop at that redefinition.
        Inst::WideningMul {
            dst: 4,
            lhs: 7,
            rhs: 3,
        },
        Inst::WideningMul {
            dst: 5,
            lhs: 1,
            rhs: 3,
        },
        Inst::Binary {
            dst: 6,
            op: Binary::Add,
            lhs: 4,
            rhs: 5,
        },
        Inst::Return(Some(6)),
    ];
    let program = Program {
        objects: vec![],
        functions: vec![function, copied],
        roots: vec!["reuse".into(), "copy_snapshot".into()],
    };
    for optimized in [false, true] {
        let mut program = program.clone();
        c99::verify::verify(&program).unwrap();
        if optimized {
            c99::opt::optimize(&mut program).unwrap();
        }
        let mut native = Native::program(program, "");
        for a in 0..=255 {
            for b in 0..=255 {
                for name in ["reuse", "copy_snapshot"] {
                    assert_eq!(native.call(name, &[a, b]), ((a + 17) * b) & 65535);
                }
            }
        }
    }
}

#[test]
fn bounded_scale_keeps_the_ninth_bit_at_the_first_overflowing_index() {
    let source = r#"
        #include <stdint.h>
        uint16_t small(uint8_t i) { if (i > 85u) return 0; return 3u * i; }
        uint16_t large(uint8_t i) { if (i > 86u) return 0; return i * 3u; }
        uint16_t joined(uint8_t i, uint8_t keep) {
            if (i > 85u) return 0;
            if (!keep) i = 86;
            return 3u * i;
        }
    "#;
    let mut native = Native::new(source, true, false);
    for i in 0..=255 {
        assert_eq!(native.call("small", &[i]), if i <= 85 { i * 3 } else { 0 });
        assert_eq!(native.call("large", &[i]), if i <= 86 { i * 3 } else { 0 });
        for keep in 0..=1 {
            let expected = if i > 85 {
                0
            } else if keep == 0 {
                258
            } else {
                i * 3
            };
            assert_eq!(native.call("joined", &[i, keep]), expected);
        }
    }
    let size = |start: &str, end: &str| native.symbols[end] - native.symbols[start];
    assert!(size("small", "large") < size("large", "joined"));
}

#[test]
fn every_byte_scale_preserves_products_on_both_sides_of_the_widening_boundary() {
    // Keep each native link small. Every coefficient has two functions, one
    // that proves a byte result and one admitting the first larger product.
    for first in (2..=255).step_by(16) {
        let scales = first..=(first + 15).min(255);
        let mut source = String::from("#include <stdint.h>\n");
        for scale in scales.clone() {
            let last = 255 / scale;
            let next = last + 1;
            source.push_str(&format!(
                "uint16_t fit{scale}(uint8_t i) {{ if (i > {last}u) return 0; return i * {scale}u; }}
                 uint16_t wide{scale}(uint8_t i) {{ if (i > {next}u) return 0; return {scale}u * i; }}\n"
            ));
        }
        let mut native = Native::new(&source, true, false);
        for scale in scales {
            let last = 255 / scale;
            for (name, limit) in [("fit", last), ("wide", last + 1)] {
                let entry = format!("{name}{scale}");
                for i in 0..=255 {
                    let expected = if i <= limit { i * scale } else { 0 };
                    assert_eq!(native.call(&entry, &[i]), expected, "{entry}({i})");
                }
            }
        }
    }
}

#[path = "support/scaled_index.rs"]
mod scaled_index;

#[test]
fn scaled_index_keeps_the_ninth_bit_without_losing_an_earlier_carry() {
    let mut native = Native::new(scaled_index::SOURCE, true, false);
    for case in scaled_index::CASES {
        scaled_index::exercise(case, |i, base| native.call(case.0, &[i, base]));
    }
    let quad = Native::new(
        "#include <stdint.h>\nuint16_t quad(uint8_t i) { if (i > 127u) return 0; return i * 4u; }",
        true,
        false,
    );
    assert_eq!(
        quad.assembly.matches("asl a").count(),
        2,
        "{}",
        quad.assembly
    );
    assert_eq!(
        quad.assembly.matches("rol a").count(),
        1,
        "{}",
        quad.assembly
    );
}

#[test]
fn bounded_shift_add_uses_the_carry_cleared_by_each_shift() {
    let native = Native::new(
        "#include <stdint.h>\nuint16_t scale(uint8_t i) { if (i > 12u) return 0; return i * 21u; }",
        true,
        false,
    );
    let code = &native.assembly;
    assert_eq!(code.matches("asl a").count(), 4, "{code}");
    assert_eq!(code.matches("adc ").count(), 2, "{code}");
    assert!(!code.contains("sta __eb_tmp"), "{code}");
    assert!(!code.contains("clc") && !code.contains("ror"), "{code}");
}

#[test]
fn multiple_byte_products_share_one_expansion_limit() {
    for count in [1u32, 4, 16] {
        let source = format!(
            "#include <stdint.h>\nuint16_t sum(uint8_t a,uint8_t b){{uint16_t s=0u; {} return s;}}",
            "s += (uint16_t)a*(uint16_t)b; ++a;".repeat(count as usize)
        );
        let program = c99::compile(&source, &[], &["sum".into()], true).unwrap();
        for allocate in [true, false] {
            let options = c99::backend::EmitOptions {
                register_allocation: allocate,
                outline: false,
                ..Default::default()
            };
            let asm = c99::backend::emit_with_options(&program, options).unwrap();
            let rounds = asm.matches("ror __eb_r").count() as u32;
            // One round must remain per product. At most five extra
            // rounds of nine bytes fit the shared speed allowance.
            assert_eq!(
                rounds,
                count
                    + if allocate {
                        if count == 1 {
                            3
                        } else {
                            5
                        }
                    } else {
                        0
                    },
                "{asm}"
            );
            let mut native = Native::assembly(program.clone(), asm, "");
            for a in 0..=255 {
                for b in [0, 1, 127, 128, 255] {
                    let total = (0..count).map(|i| ((a + i) & 255) * b).sum::<u32>();
                    assert_eq!(native.call("sum", &[a, b]), total & 0xffff);
                }
            }
        }
    }
}

#[test]
fn repeated_loop_products_follow_wrapped_byte_updates() {
    let source = r#"
        #include <stdint.h>
        uint16_t repeated(uint8_t a,uint8_t b,uint8_t count) {
            uint16_t result=0;
            while(count) {
                result+=(uint16_t)a*(uint16_t)b;
                ++a;
                b=(uint8_t)(b-3);
                --count;
            }
            return result;
        }
    "#;
    for optimized in [false, true] {
        let mut native = Native::new(source, optimized, false);
        for a in [0, 1, 127, 128, 254, 255] {
            for b in [0, 1, 2, 127, 128, 254, 255] {
                for count in [0, 1, 2, 3, 7, 8, 17, 31] {
                    let (mut left, mut right) = (a as u8, b as u8);
                    let mut expected = 0u16;
                    for _ in 0..count {
                        expected = expected.wrapping_add(u16::from(left) * u16::from(right));
                        left = left.wrapping_add(1);
                        right = right.wrapping_sub(3);
                    }
                    assert_eq!(native.call("repeated", &[a, b, count]), u32::from(expected));
                }
            }
        }
    }
}

#[path = "support/packed_fields.rs"]
mod packed_fields;

#[test]
fn disjoint_fields_keep_the_exact_upper_bound_after_instruction_selection() {
    // The low nine bits and the top bit of this ten-bit result can all
    // vary. Known bits alone would give 1023 instead of 591.
    for op in ["+", "|", "^"] {
        let source = format!(
            "#include <stdint.h>
             uint16_t index_of(uint8_t row, uint8_t column) {{
                 if (row >= 37u) return 0u;
                 uint16_t index = (16u * row) {op} (column & 15u);
                 /*@ prove(index < 592u); @*/
                 return index;
             }}"
        );
        compile(&source, true, false).unwrap();
        let too_low = source.replace("592u", "591u");
        assert!(matches!(compile(&too_low, true, false),
            Err(message) if message.contains("could not prove")));
    }
}

#[test]
fn only_disjoint_packed_fields_can_drop_word_carry() {
    let program = compile(packed_fields::SOURCE, true, false).unwrap();
    for name in packed_fields::NAMES {
        let f = program.functions.iter().find(|f| f.name == name).unwrap();
        let count = |op| {
            f.instructions
                .iter()
                .filter(|i| matches!(i, Inst::Binary { op: found, .. } if *found == op))
                .count()
        };
        assert_eq!(
            count(Binary::Or),
            usize::from(name != "overlap"),
            "{name}: {f:?}"
        );
        assert_eq!(count(Binary::Add), usize::from(name == "overlap"), "{name}");
    }
    let mut native = Native::new(packed_fields::SOURCE, true, false);
    for name in packed_fields::NAMES {
        packed_fields::exercise(name, |a, b| native.call(name, &[a, b]));
    }
}
