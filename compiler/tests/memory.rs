//! Native volatile memory primitives, shared-memory interpretation, and portable
//! host C. Logical access traces use the 6502's little-endian word order; the
//! separate evaluator tests exercise big endian without changing SSA integers.
mod support;

use eightbit_c::{cfg, compile, ir, mos6502, parser};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
use MemoryAccess::{Read, Write};

const SOURCE: &str = r#"
#include <stdint.h>
#include <eightbit.h>
uint8_t byte_io(uint16_t address,uint16_t value) {
    poke(address,value); return peek(address);
}
uint16_t word_io(uint16_t address,uint16_t value) {
    pokew(address,value); return peekw(address);
}
uint16_t parts(uint16_t address,uint16_t low,uint16_t high) {
    pokel(address,low); pokeh(address,high);
    return ((uint16_t)peekh(address)<<8)|peekl(address);
}
uint16_t high_only(uint16_t address,uint16_t value) {
    pokeh(address,value); return peekw(address);
}
uint16_t low_only(uint16_t address,uint16_t value) {
    pokel(address,value); return peekw(address);
}
uint16_t alias(uint16_t address,uint16_t value) {
    pokew(address,value); pokeh(address,peekl(address)); return peekw(address);
}
uint8_t unused_reads(uint16_t address) {
    peek(address); peekh(address); peekl(address); peekw(address); return 7;
}
uint8_t conditional(uint16_t address,uint8_t flag) {
    if(flag && peek(address)) { poke(address,9); return 1; } return 0;
}
uint16_t constant_word(uint16_t value) { pokew(65535u,value); return peekw(65535u); }
uint8_t constant_byte(uint8_t value) { poke(0u,value); return peek(0u); }
"#;
const ADDRESSES: [u16; 6] = [0, 0x4000, 0x4001, 0x40fe, 0x40ff, 0xffff];
const REGIONS: [(u16, usize); 3] = [(0, 2), (0x4000, 0x102), (0xffff, 1)];
static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "memory-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Retained memory test artifacts: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn run(tool: &str, args: &[&Path]) -> Vec<u8> {
    let output = Command::new(tool).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}
struct Executable {
    original: ir::Program,
    program: ir::Program,
    original_memory: Box<[u8; 65536]>,
    optimized_memory: Box<[u8; 65536]>,
    cpu: Cpu,
    labels: HashMap<String, u16>,
    stats: HashMap<String, mos6502::FunctionStats>,
    _workspace: Workspace,
}
impl Executable {
    fn new(source: &str, optimize: bool) -> Self {
        let original = parser::parse(source).unwrap();
        let program = compile(source, optimize).unwrap();
        let output = mos6502::emit_program_with_selection(
            &program,
            optimize,
            if optimize {
                mos6502::SelectionPolicy::Best
            } else {
                mos6502::SelectionPolicy::Generic
            },
        )
        .unwrap();
        assert!(
            !output.assembly.contains("eightbit_memory"),
            "target memory uses fixed zero base, not a host arena symbol"
        );
        assert!(
            !output.assembly.contains(".import"),
            "primitives lower directly without runtime imports"
        );
        let workspace = Workspace::new();
        fs::write(workspace.file("source.c"), source).unwrap();
        let asm = workspace.file("program.s");
        let object = workspace.file("program.o");
        let binary = workspace.file("program.bin");
        let labels = workspace.file("program.lbl");
        let config = workspace.file("link.cfg");
        fs::write(&asm, &output.assembly).unwrap();
        fs::write(&config,"MEMORY { RAM: start=$8000, size=$7FFE, file=%O; }\nSEGMENTS { CODE: load=RAM, type=ro; }\n").unwrap();
        run("ca65", &[&asm, Path::new("-o"), &object]);
        run(
            "ld65",
            &[
                Path::new("-C"),
                &config,
                Path::new("-o"),
                &binary,
                Path::new("-Ln"),
                &labels,
                &object,
            ],
        );
        let bytes = fs::read(binary).unwrap();
        assert_eq!(
            bytes.len() as u32,
            output.functions.iter().map(|s| s.code_bytes).sum::<u32>()
        );
        let labels = fs::read_to_string(labels)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let parts = line.split_whitespace().collect::<Vec<_>>();
                if parts.len() != 3 || parts[0] != "al" {
                    return None;
                }
                Some((
                    parts[2].trim_start_matches('.').to_owned(),
                    u16::from_str_radix(parts[1], 16).unwrap(),
                ))
            })
            .collect();
        let mut cpu = Cpu::new(&bytes, 0x8000);
        for (start, len) in REGIONS {
            cpu.allow_user_memory(start, len).unwrap();
            cpu.memory[usize::from(start)..usize::from(start) + len].fill(0);
        }
        cpu.trace_user_memory(true);
        Self {
            original,
            program,
            original_memory: Box::new([0; 65536]),
            optimized_memory: Box::new([0; 65536]),
            cpu,
            labels,
            stats: output
                .functions
                .into_iter()
                .map(|s| (s.name.clone(), s))
                .collect(),
            _workspace: workspace,
        }
    }
    fn set(&mut self, address: u16, value: u8) {
        self.original_memory[usize::from(address)] = value;
        self.optimized_memory[usize::from(address)] = value;
        self.cpu.memory[usize::from(address)] = value;
    }
    fn word(&mut self, address: u16, value: u16) {
        self.set(address, value as u8);
        self.set(address.wrapping_add(1), (value >> 8) as u8);
    }
    fn check(&mut self, name: &str, args: &[u16], trace: &[MemoryAccess]) -> u16 {
        let original =
            cfg::execute_program_with_memory(&self.original, name, args, &mut self.original_memory)
                .unwrap();
        let transformed =
            cfg::execute_program_with_memory(&self.program, name, args, &mut self.optimized_memory)
                .unwrap();
        assert_eq!(
            transformed.return_value, original.return_value,
            "transformed {name}{args:?}"
        );
        assert_eq!(transformed.output, original.output);
        assert!(original.output.is_empty());
        let function = self
            .original
            .functions
            .iter()
            .find(|f| f.name == name)
            .unwrap();
        let mut encoded = Vec::new();
        for (value, parameter) in args.iter().zip(&function.params) {
            encoded.push(*value as u8);
            if parameter.ty.bits() == 16 {
                encoded.push((value >> 8) as u8);
            }
        }
        let result = self
            .cpu
            .call_guarded(
                self.labels[&format!("_{name}")],
                &encoded,
                self.stats[name].scratch_bytes,
            )
            .unwrap_or_else(|error| panic!("{name}{args:?}: {error}"));
        let actual = result.0 & function.return_type.mask();
        assert_eq!(actual, original.return_value, "native {name}{args:?}");
        assert_eq!(
            self.cpu.memory_accesses(),
            trace,
            "volatile access order {name}{args:?}"
        );
        for (start, len) in REGIONS {
            let range = usize::from(start)..usize::from(start) + len;
            assert_eq!(
                &self.cpu.memory[range.clone()],
                &self.original_memory[range.clone()],
                "native memory {name}{args:?}"
            );
            assert_eq!(
                &self.optimized_memory[range.clone()],
                &self.original_memory[range],
                "transformed memory {name}{args:?}"
            );
        }
        actual
    }
}
fn word_trace(address: u16, value: u16) -> [MemoryAccess; 4] {
    let next = address.wrapping_add(1);
    let low = value as u8;
    let high = (value >> 8) as u8;
    [
        Write {
            address,
            value: low,
        },
        Write {
            address: next,
            value: high,
        },
        Read {
            address,
            value: low,
        },
        Read {
            address: next,
            value: high,
        },
    ]
}

#[test]
fn all_byte_values_truncate_and_preserve_each_volatile_access() {
    for optimize in [false, true] {
        let mut executable = Executable::new(SOURCE, optimize);
        for address in ADDRESSES {
            for value in 0..=255u16 {
                let trace = [
                    Write {
                        address,
                        value: value as u8,
                    },
                    Read {
                        address,
                        value: value as u8,
                    },
                ];
                assert_eq!(
                    executable.check("byte_io", &[address, 0xab00 | value], &trace),
                    value
                );
            }
        }
        for value in 0..=255u16 {
            let trace = [
                Write {
                    address: 0,
                    value: value as u8,
                },
                Read {
                    address: 0,
                    value: value as u8,
                },
            ];
            assert_eq!(executable.check("constant_byte", &[value], &trace), value);
        }
    }
}

#[test]
fn every_word_value_roundtrips_at_aligned_unaligned_and_wrapping_addresses() {
    for optimize in [false, true] {
        let mut executable = Executable::new(SOURCE, optimize);
        for address in [0x4000, 0x40ff, 0xffff] {
            for value in 0..=65535u16 {
                assert_eq!(
                    executable.check("word_io", &[address, value], &word_trace(address, value)),
                    value
                );
            }
        }
        for value in [0, 1, 255, 256, 32767, 32768, 0xabcd, 65535] {
            assert_eq!(
                executable.check("constant_word", &[value], &word_trace(0xffff, value)),
                value
            );
        }
    }
}

#[test]
fn high_low_helpers_access_only_the_selected_byte_of_a_word_base() {
    for optimize in [false, true] {
        let mut executable = Executable::new(SOURCE, optimize);
        for address in ADDRESSES {
            for value in 0..=255u16 {
                let next = address.wrapping_add(1);
                executable.word(address, 0x1234);
                let trace = [
                    Write {
                        address: next,
                        value: value as u8,
                    },
                    Read {
                        address,
                        value: 0x34,
                    },
                    Read {
                        address: next,
                        value: value as u8,
                    },
                ];
                assert_eq!(
                    executable.check("high_only", &[address, 0xab00 | value], &trace),
                    (value << 8) | 0x34
                );
                executable.word(address, 0x1234);
                let trace = [
                    Write {
                        address,
                        value: value as u8,
                    },
                    Read {
                        address,
                        value: value as u8,
                    },
                    Read {
                        address: next,
                        value: 0x12,
                    },
                ];
                assert_eq!(
                    executable.check("low_only", &[address, 0xab00 | value], &trace),
                    0x1200 | value
                );
            }
        }
        for address in ADDRESSES {
            for low in [0, 1, 127, 128, 255] {
                for high in [0, 1, 127, 128, 255] {
                    let next = address.wrapping_add(1);
                    let trace = [
                        Write {
                            address,
                            value: low as u8,
                        },
                        Write {
                            address: next,
                            value: high as u8,
                        },
                        Read {
                            address: next,
                            value: high as u8,
                        },
                        Read {
                            address,
                            value: low as u8,
                        },
                    ];
                    assert_eq!(
                        executable.check("parts", &[address, low, high], &trace),
                        (high << 8) | low
                    );
                }
            }
        }
    }
}

#[test]
fn unused_volatile_reads_aliasing_and_short_circuit_order_are_preserved() {
    for optimize in [false, true] {
        let mut executable = Executable::new(SOURCE, optimize);
        for address in ADDRESSES {
            let next = address.wrapping_add(1);
            executable.word(address, 0xabcd);
            let trace = [
                Read {
                    address,
                    value: 0xcd,
                },
                Read {
                    address: next,
                    value: 0xab,
                },
                Read {
                    address,
                    value: 0xcd,
                },
                Read {
                    address,
                    value: 0xcd,
                },
                Read {
                    address: next,
                    value: 0xab,
                },
            ];
            assert_eq!(executable.check("unused_reads", &[address], &trace), 7);
            let trace = [
                Write {
                    address,
                    value: 0x34,
                },
                Write {
                    address: next,
                    value: 0x12,
                },
                Read {
                    address,
                    value: 0x34,
                },
                Write {
                    address: next,
                    value: 0x34,
                },
                Read {
                    address,
                    value: 0x34,
                },
                Read {
                    address: next,
                    value: 0x34,
                },
            ];
            assert_eq!(
                executable.check("alias", &[address, 0x1234], &trace),
                0x3434
            );
            for initial in [0, 1, 255] {
                for flag in [0, 1, 255] {
                    executable.set(address, initial);
                    let mut trace = Vec::new();
                    if flag != 0 {
                        trace.push(Read {
                            address,
                            value: initial,
                        });
                        if initial != 0 {
                            trace.push(Write { address, value: 9 });
                        }
                    }
                    assert_eq!(
                        executable.check("conditional", &[address, flag], &trace),
                        u16::from(flag != 0 && initial != 0)
                    );
                }
            }
        }
    }
}

#[test]
fn memory_call_arguments_are_evaluated_once_left_to_right() {
    // C permits this chosen order, but does not require a host compiler to use
    // it. Compare with the documented CFG contract and an independent trace,
    // never with a host's evaluation of coupled side-effectful arguments.
    let source = r#"
#include <stdint.h>
#include <eightbit.h>
uint16_t effects(uint16_t address,uint16_t value) {
    pokew(advance(address),next_value(value));return peekw(address);
}
uint16_t advance(uint16_t address) {poke(0x4000u,peek(0x4000u)+1);return address;}
uint16_t next_value(uint16_t value) {poke(0x4001u,peek(0x4000u));return value;}
"#;
    for optimize in [false, true] {
        let mut executable = Executable::new(source, optimize);
        for value in [0, 1, 255, 256, 32768, 65535] {
            executable.set(0x4000, 7);
            executable.set(0x4001, 0);
            let mut trace = vec![
                Read {
                    address: 0x4000,
                    value: 7,
                },
                Write {
                    address: 0x4000,
                    value: 8,
                },
                Read {
                    address: 0x4000,
                    value: 8,
                },
                Write {
                    address: 0x4001,
                    value: 8,
                },
            ];
            trace.extend(word_trace(0x4010, value));
            assert_eq!(executable.check("effects", &[0x4010, value], &trace), value);
        }
    }
}

#[test]
fn both_byte_orders_preserve_word_significance_and_wrapping_semantics() {
    let original = parser::parse(SOURCE).unwrap();
    for optimize in [false, true] {
        let program = compile(SOURCE, optimize).unwrap();
        for parsed in [&original, &program] {
            for order in [cfg::ByteOrder::Little, cfg::ByteOrder::Big] {
                let mut memory = Box::new([0u8; 65536]);
                for address in ADDRESSES {
                    for value in [0, 1, 255, 256, 0x1234, 0x8000, 65535] {
                        let output = cfg::execute_program_with_memory_order(
                            parsed,
                            "word_io",
                            &[address, value],
                            &mut memory,
                            order,
                        )
                        .unwrap();
                        assert_eq!(output.return_value, value);
                        let physical = if order == cfg::ByteOrder::Little {
                            value.to_le_bytes()
                        } else {
                            value.to_be_bytes()
                        };
                        assert_eq!(
                            [
                                memory[usize::from(address)],
                                memory[usize::from(address.wrapping_add(1))]
                            ],
                            physical
                        );
                        let high = if order == cfg::ByteOrder::Little {
                            address.wrapping_add(1)
                        } else {
                            address
                        };
                        let low = if order == cfg::ByteOrder::Little {
                            address
                        } else {
                            address.wrapping_add(1)
                        };
                        let before_low = memory[usize::from(low)];
                        let output = cfg::execute_program_with_memory_order(
                            parsed,
                            "high_only",
                            &[address, 0x5a],
                            &mut memory,
                            order,
                        )
                        .unwrap();
                        assert_eq!(memory[usize::from(low)], before_low);
                        assert_eq!(memory[usize::from(high)], 0x5a);
                        assert_eq!(output.return_value, 0x5a00 | u16::from(before_low));
                        let output = cfg::execute_program_with_memory_order(
                            parsed,
                            "low_only",
                            &[address, 0xc3],
                            &mut memory,
                            order,
                        )
                        .unwrap();
                        assert_eq!(memory[usize::from(high)], 0x5a);
                        assert_eq!(output.return_value, 0x5ac3);
                    }
                }
            }
        }
    }
}

#[test]
fn ordinary_host_c_agrees_on_values_without_assuming_physical_word_order() {
    let workspace = Workspace::new();
    let source = workspace.file("host.c");
    let binary = workspace.file("host");
    fs::write(&source,format!("#include <stdio.h>\n{SOURCE}\nstatic void out(uint16_t v){{putchar(v&255);putchar(v>>8);}}\nint main(void){{for(unsigned n=0;n<65536;++n){{out(word_io(0x4000u,(uint16_t)n));out(word_io(65535u,(uint16_t)n));}} for(unsigned n=0;n<256;++n){{out(parts(65535u,(uint16_t)n,(uint16_t)(255u-n)));out(alias(0x4000u,(uint16_t)n));}}return ferror(stdout);}}\n")).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    run(
        "cc",
        &[
            Path::new("-std=c99"),
            Path::new("-O2"),
            Path::new("-Wall"),
            Path::new("-Wextra"),
            Path::new("-Werror"),
            Path::new("-pedantic"),
            Path::new("-I"),
            &root.join("include"),
            &source,
            &root.join("runtime/memory.c"),
            Path::new("-o"),
            &binary,
        ],
    );
    let oracle = run(binary.to_str().unwrap(), &[]);
    let mut expected = Vec::new();
    for value in 0..=65535u16 {
        expected.extend(value.to_le_bytes());
        expected.extend(value.to_le_bytes());
    }
    for value in 0..=255u16 {
        expected.extend((((255 - value) << 8) | value).to_le_bytes());
        expected.extend((value * 257).to_le_bytes());
    }
    assert_eq!(oracle, expected);
}

#[test]
fn pointer_address_conversions_are_native_noops_and_survive_inlining() {
    let source = r#"
#include <stdint.h>
#include <eightbit.h>
uint16_t identity(uint16_t address) {return address;}
uint16_t roundtrip(uint16_t address) {return addrof(toptr(address));}
uint8_t low_address(uint16_t address) {return addrof(toptr(address));}
uint8_t low_identity(uint16_t address) {return address;}
uint16_t through(uint16_t address) {
    volatile uint8_t *pointer=pointer_of(address);
    return address_of(pointer_identity(pointer));
}
volatile uint8_t *pointer_of(uint16_t address) {return toptr(address);}
volatile uint8_t *pointer_identity(volatile uint8_t *pointer) {return pointer;}
uint16_t address_of(volatile uint8_t *pointer) {return addrof(pointer);}
uint16_t choose_pointer(uint16_t a,uint16_t b,uint8_t flag) {
    volatile uint8_t *pointer=pointer_of(a);
    if(flag) {pointer=pointer_identity(pointer_of(b));}
    return address_of(pointer);
}
uint16_t through_word(uint16_t address) {
    uint16_t bits=word_of(address);
    return value_of(word_identity(bits));
}
uint16_t word_of(uint16_t address) {return address;}
uint16_t word_identity(uint16_t bits) {return bits;}
uint16_t value_of(uint16_t bits) {return bits;}
"#;
    for optimize in [false, true] {
        let mut executable = Executable::new(source, optimize);
        for (name, baseline) in [
            ("roundtrip", "identity"),
            ("low_address", "low_identity"),
            ("through", "through_word"),
            ("pointer_of", "word_of"),
            ("pointer_identity", "word_identity"),
            ("address_of", "value_of"),
        ] {
            let baseline = &executable.stats[baseline];
            let expected = (baseline.code_bytes, baseline.cycles, baseline.scratch_bytes);
            let stats = &executable.stats[name];
            if name == "through" {
                // Mandatory pointer normalization may remove additional local
                // moves even at O0. Conversion must add no cost; an improvement
                // over the equivalent ordinary helper chain remains valid.
                assert!(stats.code_bytes <= baseline.code_bytes);
                assert!(stats.cycles.unwrap() <= baseline.cycles.unwrap());
                assert!(stats.scratch_bytes <= baseline.scratch_bytes);
                continue;
            }
            assert_eq!(
                (stats.code_bytes, stats.cycles, stats.scratch_bytes),
                expected,
                "{name} representation conversion must cost no instructions, optimize={optimize}"
            );
        }
        for address in 0..=65535u16 {
            assert_eq!(executable.check("roundtrip", &[address], &[]), address);
            assert_eq!(executable.check("through", &[address], &[]), address);
            assert_eq!(
                executable.check("low_address", &[address], &[]),
                address & 255
            );
        }
        for a in [
            0, 1, 2, 7, 15, 127, 128, 255, 256, 257, 32767, 32768, 32769, 65280, 65534, 65535,
        ] {
            for b in [
                0, 1, 2, 7, 15, 127, 128, 255, 256, 257, 32767, 32768, 32769, 65280, 65534, 65535,
            ] {
                for flag in [0, 1, 255] {
                    assert_eq!(
                        executable.check("choose_pointer", &[a, b, flag], &[]),
                        if flag != 0 { b } else { a }
                    );
                }
            }
        }
    }
}

#[test]
fn pointer_cast_demand_keeps_required_word_inputs_and_all_shared_uses() {
    // These first two cases previously became invalid IR at O1: low-byte
    // return demand narrowed toptr's required U16 source to U8. The other
    // cases make the high half observable, including after a shared low use.
    let source = r#"
#include <stdint.h>
#include <eightbit.h>
uint8_t from_byte(uint8_t address) {return addrof(toptr(address));}
uint8_t low_increment(uint16_t address) {return addrof(toptr(address+1u));}
uint16_t high_increment(uint16_t address) {
    volatile uint8_t *pointer=toptr(address+1u);
    return addrof(pointer)>>8;
}
uint16_t mixed_uses(uint16_t address) {
    volatile uint8_t *pointer=toptr(address+1u);
    uint8_t low=addrof(pointer);
    return addrof(pointer)^((uint16_t)low<<8);
}
"#;
    for optimize in [false, true] {
        let mut executable = Executable::new(source, optimize);
        for address in 0..=255u16 {
            assert_eq!(executable.check("from_byte", &[address], &[]), address);
        }
        for address in 0..=65535u16 {
            let incremented = address.wrapping_add(1);
            assert_eq!(
                executable.check("low_increment", &[address], &[]),
                incremented & 255
            );
            assert_eq!(
                executable.check("high_increment", &[address], &[]),
                incremented >> 8
            );
            assert_eq!(
                executable.check("mixed_uses", &[address], &[]),
                incremented ^ ((incremented & 255) << 8)
            );
        }
    }
    eprintln!("Pointer-demand regressions: 393728 native executions across O0 and O1");
}

#[test]
fn terminal_peeks_preserve_width_accesses_and_live_computed_addresses() {
    let source = r#"
#include <stdint.h>
#include <eightbit.h>
uint8_t narrow_word(uint16_t address) {return peekw(address);}
uint16_t widen_byte(uint16_t address) {return peek(address);}
uint8_t return_high(uint16_t address) {return peekh(address);}
uint8_t return_low(uint16_t address) {return peekl(address);}
uint16_t repeated_reads(uint16_t address) {
    peekw(address); peek(address); return peekw(address);
}
uint16_t saved_before_write(uint16_t address,uint16_t value) {
    uint16_t saved=peekw(address); pokew(address,value); return saved;
}
uint16_t read_write_return(uint16_t address,uint16_t value) {
    uint16_t saved=peekw(address);
    pokeh(address,value>>8); poke(address,value);
    return peekw(address)^saved;
}
uint16_t computed_pointer(uint16_t base,uint8_t delta,uint16_t salt) {
    uint16_t address=base+delta;
    uint16_t first=peekw(address);
    uint16_t live=(salt^address)+first;
    pokeh(address,first+salt);
    return peekw(address)^live;
}
"#;
    let values = [
        0u16, 1, 127, 255, 256, 32767, 32768, 65280, 65534, 65535, 0x1234, 0xa55a,
    ];
    let mut calls = 0usize;
    for optimize in [false, true] {
        let mut executable = Executable::new(source, optimize);
        // The discarded high result byte is still a required volatile read.
        // Exercise every word, including a physical address wrap and a page crossing.
        for address in [0x40ff, 0xffff] {
            for value in 0..=65535u16 {
                executable.word(address, value);
                let reads = &word_trace(address, value)[2..];
                assert_eq!(
                    executable.check("narrow_word", &[address], reads),
                    value & 255
                );
                calls += 1;
            }
        }
        for address in ADDRESSES {
            let next = address.wrapping_add(1);
            for byte in 0..=255u16 {
                let low = byte as u8;
                let high = low.wrapping_mul(73).wrapping_add(19);
                executable.word(address, byte | (u16::from(high) << 8));
                assert_eq!(
                    executable.check(
                        "widen_byte",
                        &[address],
                        &[Read {
                            address,
                            value: low
                        }]
                    ),
                    byte
                );
                assert_eq!(
                    executable.check(
                        "return_low",
                        &[address],
                        &[Read {
                            address,
                            value: low
                        }]
                    ),
                    byte
                );
                assert_eq!(
                    executable.check(
                        "return_high",
                        &[address],
                        &[Read {
                            address: next,
                            value: high
                        }]
                    ),
                    u16::from(high)
                );
                calls += 3;
            }
            for value in values {
                executable.word(address, value);
                let reads = word_trace(address, value)[2..].to_vec();
                let mut trace = reads.clone();
                trace.push(Read {
                    address,
                    value: value as u8,
                });
                trace.extend(&reads);
                assert_eq!(
                    executable.check("repeated_reads", &[address], &trace),
                    value
                );
                calls += 1;
                for replacement in values {
                    executable.word(address, value);
                    let mut trace = reads.clone();
                    trace.extend(&word_trace(address, replacement)[..2]);
                    assert_eq!(
                        executable.check("saved_before_write", &[address, replacement], &trace),
                        value
                    );
                    executable.word(address, value);
                    let mut trace = reads.clone();
                    trace.extend([
                        Write {
                            address: next,
                            value: (replacement >> 8) as u8,
                        },
                        Write {
                            address,
                            value: replacement as u8,
                        },
                    ]);
                    trace.extend(&word_trace(address, replacement)[2..]);
                    assert_eq!(
                        executable.check("read_write_return", &[address, replacement], &trace),
                        replacement ^ value
                    );
                    calls += 2;
                    for delta in [0u16, 1, 127, 255] {
                        executable.word(address, value);
                        let high = value.wrapping_add(replacement) as u8;
                        let after = (value & 255) | (u16::from(high) << 8);
                        let mut trace = reads.clone();
                        trace.push(Write {
                            address: next,
                            value: high,
                        });
                        trace.extend(&word_trace(address, after)[2..]);
                        let expected = after ^ (replacement ^ address).wrapping_add(value);
                        assert_eq!(
                            executable.check(
                                "computed_pointer",
                                &[address.wrapping_sub(delta), delta, replacement],
                                &trace
                            ),
                            expected
                        );
                        calls += 1;
                    }
                }
            }
        }
    }
    assert_eq!(calls, 281_872);
    eprintln!("Terminal-memory regressions: {calls} native executions across O0 and O1");
}

#[test]
fn memory_returns_across_branches_and_loops_preserve_effects_and_saved_values() {
    let source = r#"
#include <stdint.h>
#include <eightbit.h>
uint16_t branch_return(uint16_t address,uint8_t value,uint8_t flag) {
    if(flag) {pokeh(address,value); return peekw(address);}
    pokel(address,value); return peekh(address);
}
uint16_t branch_saved(uint16_t address,uint8_t value,uint8_t flag) {
    uint16_t saved=peekw(address);
    if(flag) {poke(address,value); return saved;}
    pokeh(address,value); return peekw(address);
}
uint16_t loop_return(uint16_t address,uint8_t limit,uint8_t stop) {
    uint8_t i=0;
    while(i<limit) {
        uint8_t current=peek(address);
        if(current==stop) return peekw(address);
        poke(address,current+1);
        i++;
    }
    return peekw(address);
}
uint16_t advancing_return(uint16_t address,uint8_t count) {
    while(count) {peek(address); address=address+1u; count--;}
    return peekw(address);
}
"#;
    let mut calls = 0usize;
    for optimize in [false, true] {
        let mut executable = Executable::new(source, optimize);
        for address in ADDRESSES {
            let next = address.wrapping_add(1);
            for initial in [0u16, 1, 255, 256, 32767, 32768, 65535, 0xa55a] {
                for replacement in [0u8, 1, 127, 128, 255] {
                    for flag in [0u16, 1, 255] {
                        executable.word(address, initial);
                        let (expected, trace) = if flag != 0 {
                            let after = (initial & 255) | (u16::from(replacement) << 8);
                            let mut trace = vec![Write {
                                address: next,
                                value: replacement,
                            }];
                            trace.extend(&word_trace(address, after)[2..]);
                            (after, trace)
                        } else {
                            (
                                initial >> 8,
                                vec![
                                    Write {
                                        address,
                                        value: replacement,
                                    },
                                    Read {
                                        address: next,
                                        value: (initial >> 8) as u8,
                                    },
                                ],
                            )
                        };
                        let args = [address, u16::from(replacement), flag];
                        assert_eq!(executable.check("branch_return", &args, &trace), expected);

                        executable.word(address, initial);
                        let mut trace = word_trace(address, initial)[2..].to_vec();
                        let expected = if flag != 0 {
                            trace.push(Write {
                                address,
                                value: replacement,
                            });
                            initial
                        } else {
                            let after = (initial & 255) | (u16::from(replacement) << 8);
                            trace.push(Write {
                                address: next,
                                value: replacement,
                            });
                            trace.extend(&word_trace(address, after)[2..]);
                            after
                        };
                        assert_eq!(executable.check("branch_saved", &args, &trace), expected);
                        calls += 2;
                    }
                }
            }
            for initial in [0u8, 1, 126, 127, 128, 254, 255] {
                for limit in [0u16, 1, 2, 7] {
                    for stop in [0u16, 1, 127, 128, 255] {
                        executable.word(address, 0xa500 | u16::from(initial));
                        let mut value = initial;
                        let mut trace = Vec::new();
                        for _ in 0..limit {
                            trace.push(Read { address, value });
                            if u16::from(value) == stop {
                                break;
                            }
                            value = value.wrapping_add(1);
                            trace.push(Write { address, value });
                        }
                        let expected = 0xa500 | u16::from(value);
                        trace.extend(&word_trace(address, expected)[2..]);
                        assert_eq!(
                            executable.check("loop_return", &[address, limit, stop], &trace),
                            expected
                        );
                        calls += 1;
                    }
                }
            }
        }
        // The address itself changes across the loop, including FFFF -> 0000.
        // Reusing its zero-page slot must read the current value at the exit.
        for (base, limits) in [
            (0x4000u16, &[0u16, 1, 2, 7][..]),
            (0x40fe, &[0u16, 1, 2][..]),
            (0xffff, &[0u16, 1][..]),
        ] {
            for &count in limits {
                for salt in [0u8, 1, 127, 128, 254, 255, 0x5a, 0xa5] {
                    let byte_at = |offset: u16| salt.wrapping_add((offset as u8).wrapping_mul(73));
                    for offset in 0..=count + 1 {
                        executable.set(base.wrapping_add(offset), byte_at(offset));
                    }
                    let mut trace: Vec<_> = (0..count)
                        .map(|offset| Read {
                            address: base.wrapping_add(offset),
                            value: byte_at(offset),
                        })
                        .collect();
                    let expected = u16::from(byte_at(count)) | (u16::from(byte_at(count + 1)) << 8);
                    trace.extend(&word_trace(base.wrapping_add(count), expected)[2..]);
                    assert_eq!(
                        executable.check("advancing_return", &[base, count], &trace),
                        expected
                    );
                    calls += 1;
                }
            }
        }
    }
    assert_eq!(calls, 4_704);
    eprintln!("Branching-memory regressions: {calls} native executions across O0 and O1");
}

#[test]
fn memory_builtin_misuse_is_rejected_without_silently_becoming_a_call() {
    for source in [
        "uint16_t f(void){return peek();}",
        "uint16_t f(void){return peekw(1,2);}",
        "uint16_t f(void){return pokew(1,2);}",
        "uint16_t f(void){poke(1);return 0;}",
        "uint16_t f(void){pokeh(1,2,3);return 0;}",
        "uint16_t f(void){return peekl();}",
        "uint16_t f(void){uint16_t peek=1;return peek(0);}",
        "uint8_t peek(uint16_t address){return 0;}",
        "uint16_t f(void){return addrw(toptr(0u));}",
        "uint16_t f(void){return addrof(1);}",
        "uint16_t f(void){return addrof(toptr(0u)+1);}",
        "uint16_t f(void){return *toptr(0u);}",
    ] {
        assert!(
            compile(
                &format!("#include <stdint.h>\n#include <eightbit.h>\n{source}"),
                true
            )
            .is_err(),
            "{source}"
        );
    }
}
