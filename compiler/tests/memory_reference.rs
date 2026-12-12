//! Independently handwritten memory routines form an oracle for results,
//! logical volatile accesses, and measured cost. These are comparison baselines,
//! not claims of globally optimal assembly or electrical bus-cycle equivalence.
mod support;

use eightbit_c::{compile, mos6502};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use support::{Cpu, MemoryAccess};

const SOURCE: &str = r#"
#include <stdint.h>
#include <eightbit.h>
uint16_t fixed_word(void) { return peekw(0x4000u); }
uint16_t wrap_word(void) { return peekw(0xffffu); }
uint16_t dynamic_word(uint16_t address) { return peekw(address); }
uint16_t fixed_high(uint8_t replacement) {
    pokeh(0x4000u, replacement); return peekw(0x4000u);
}
uint16_t wrap_high(uint8_t replacement) {
    pokeh(0xffffu, replacement); return peekw(0xffffu);
}
uint16_t dynamic_high(uint16_t address, uint8_t replacement) {
    pokeh(address, replacement); return peekw(address);
}
"#;

struct Reference {
    name: &'static str,
    bytes: u32,
    cycles: u64,
    dynamic: bool,
    replacement: bool,
}
const REFERENCES: [Reference; 6] = [
    Reference {
        name: "fixed_word",
        bytes: 7,
        cycles: 14,
        dynamic: false,
        replacement: false,
    },
    Reference {
        name: "wrap_word",
        bytes: 7,
        cycles: 14,
        dynamic: false,
        replacement: false,
    },
    Reference {
        name: "dynamic_word",
        bytes: 11,
        cycles: 29,
        dynamic: true,
        replacement: false,
    },
    Reference {
        name: "fixed_high",
        bytes: 12,
        cycles: 21,
        dynamic: false,
        replacement: true,
    },
    Reference {
        name: "wrap_high",
        bytes: 12,
        cycles: 21,
        dynamic: false,
        replacement: true,
    },
    Reference {
        name: "dynamic_high",
        bytes: 16,
        cycles: 40,
        dynamic: true,
        replacement: true,
    },
];
const WORDS: [u16; 12] = [
    0, 1, 0x7f, 0xff, 0x100, 0x7fff, 0x8000, 0xff00, 0xfffe, 0xffff, 0x1234, 0xa55a,
];
const DYNAMIC_ADDRESSES: [u16; 4] = [0x4000, 0x40ff, 0x4100, 0xffff];
// Measured generated-code baselines: bytes, worst observed cycles, and reserved
// scratch. Keep the original O0 limits while locking in O1's match with these
// independent routines; this is not a claim of globally optimal assembly.
// The indirect-load page-cross cycle is included.
const CEILINGS: [[(u32, u64, u16); 6]; 2] = [
    [
        (18, 29, 2),
        (18, 29, 2),
        (43, 72, 8),
        (31, 48, 3),
        (31, 48, 3),
        (73, 119, 9),
    ],
    [
        (7, 14, 0),
        (7, 14, 0),
        (11, 30, 0),
        (12, 21, 0),
        (12, 21, 0),
        (16, 41, 0),
    ],
];

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "eightbit-memory-reference-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Memory-reference artifacts: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn run(tool: &str, args: &[&Path]) {
    let output = Command::new(tool).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
struct Image {
    cpu: Cpu,
    labels: HashMap<String, u16>,
    bytes: usize,
}
impl Image {
    fn assemble(workspace: &Workspace, name: &str, source: &str) -> Self {
        let assembly = workspace.path(&format!("{name}.s"));
        let object = workspace.path(&format!("{name}.o"));
        let binary = workspace.path(&format!("{name}.bin"));
        let labels = workspace.path(&format!("{name}.lbl"));
        let config = workspace.path("link.cfg");
        fs::write(&assembly, source).unwrap();
        fs::write(&config, "MEMORY { RAM: start=$8000, size=$7FFE, file=%O; }\nSEGMENTS { CODE: load=RAM, type=ro; }\n").unwrap();
        run("ca65", &[&assembly, Path::new("-o"), &object]);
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
        let program = fs::read(binary).unwrap();
        let labels = fs::read_to_string(labels)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let parts: Vec<_> = line.split_whitespace().collect();
                (parts.len() == 3 && parts[0] == "al").then(|| {
                    (
                        parts[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(parts[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let mut cpu = Cpu::new(&program, 0x8000);
        cpu.allow_user_memory(0x4000, 0x200).unwrap();
        cpu.allow_user_memory(0xffff, 1).unwrap();
        cpu.allow_user_memory(0x0000, 1).unwrap();
        cpu.trace_user_memory(true);
        Self {
            cpu,
            labels,
            bytes: program.len(),
        }
    }
    fn call(
        &mut self,
        symbol: &str,
        arguments: &[u8],
        scratch: u16,
        base: u16,
        word: u16,
    ) -> Observation {
        for (offset, byte) in self.cpu.memory[0x4000..0x4200].iter_mut().enumerate() {
            *byte = (offset as u8).wrapping_mul(73).wrapping_add(19);
        }
        self.cpu.memory[0xffff] = 0x96;
        self.cpu.memory[0] = 0x69;
        self.cpu.memory[usize::from(base)] = word as u8;
        self.cpu.memory[usize::from(base.wrapping_add(1))] = (word >> 8) as u8;
        let result = self
            .cpu
            .call_guarded(self.labels[symbol], arguments, scratch)
            .unwrap_or_else(|error| panic!("{symbol} {arguments:?}: {error}"));
        let mut memory = self.cpu.memory[0x4000..0x4200].to_vec();
        memory.extend([self.cpu.memory[0xffff], self.cpu.memory[0]]);
        Observation {
            result: result.0,
            cycles: self.cpu.last_cycles(),
            scratch: self.cpu.last_scratch_bytes(),
            accesses: self.cpu.memory_accesses().to_vec(),
            memory,
        }
    }
}
struct Observation {
    result: u16,
    cycles: u64,
    scratch: u16,
    accesses: Vec<MemoryAccess>,
    memory: Vec<u8>,
}
#[derive(Clone)]
struct Costs {
    min_cycles: u64,
    max_cycles: u64,
    scratch: u16,
    calls: usize,
}
impl Default for Costs {
    fn default() -> Self {
        Self {
            min_cycles: u64::MAX,
            max_cycles: 0,
            scratch: 0,
            calls: 0,
        }
    }
}
impl Costs {
    fn record(&mut self, observed: &Observation) {
        self.min_cycles = self.min_cycles.min(observed.cycles);
        self.max_cycles = self.max_cycles.max(observed.cycles);
        self.scratch = self.scratch.max(observed.scratch);
        self.calls += 1;
    }
}
struct Variant {
    name: &'static str,
    image: Image,
    stats: Vec<mos6502::FunctionStats>,
    costs: Vec<Costs>,
}

#[test]
fn generated_memory_expressions_match_independent_assembly_and_cost_baselines() {
    let workspace = Workspace::new();
    let mut hand = Image::assemble(
        &workspace,
        "hand",
        include_str!("fixtures/memory_handwritten_6502.s"),
    );
    for reference in &REFERENCES {
        assert_eq!(
            u32::from(
                hand.labels[&format!("_ref_{}_end", reference.name)]
                    - hand.labels[&format!("_ref_{}", reference.name)]
            ),
            reference.bytes
        );
    }
    assert_eq!(
        hand.bytes,
        REFERENCES
            .iter()
            .map(|reference| reference.bytes as usize)
            .sum::<usize>()
    );
    let mut variants: Vec<_> = [false, true]
        .into_iter()
        .map(|optimize| {
            let name = if optimize { "optimized" } else { "unoptimized" };
            let program = compile(SOURCE, optimize).unwrap();
            let output = mos6502::emit_program_with_options(&program, optimize).unwrap();
            let image = Image::assemble(&workspace, name, &output.assembly);
            assert_eq!(
                image.bytes,
                output
                    .functions
                    .iter()
                    .map(|stats| stats.code_bytes as usize)
                    .sum::<usize>()
            );
            for (index, stats) in output.functions.iter().enumerate() {
                let start = usize::from(image.labels[&format!("_{}", stats.name)]);
                let end = output
                    .functions
                    .get(index + 1)
                    .map_or(0x8000 + image.bytes, |next| {
                        usize::from(image.labels[&format!("_{}", next.name)])
                    });
                assert_eq!(
                    stats.code_bytes as usize,
                    end - start,
                    "{name} {} final linked function size",
                    stats.name
                );
            }
            Variant {
                name,
                image,
                stats: output.functions,
                costs: vec![Costs::default(); REFERENCES.len()],
            }
        })
        .collect();
    let mut hand_costs = vec![Costs::default(); REFERENCES.len()];
    for (index, reference) in REFERENCES.iter().enumerate() {
        let fixed = if reference.name.starts_with("wrap") {
            0xffff
        } else {
            0x4000
        };
        let addresses = if reference.dynamic {
            &DYNAMIC_ADDRESSES[..]
        } else {
            std::slice::from_ref(&fixed)
        };
        for &base in addresses {
            for word in WORDS {
                let replacements = if reference.replacement {
                    0..=255
                } else {
                    0..=0
                };
                for replacement in replacements {
                    let mut arguments = if reference.dynamic {
                        base.to_le_bytes().to_vec()
                    } else {
                        vec![]
                    };
                    if reference.replacement {
                        arguments.push(replacement);
                    }
                    let expected = if reference.replacement {
                        (word & 255) | (u16::from(replacement) << 8)
                    } else {
                        word
                    };
                    let mut accesses = Vec::new();
                    if reference.replacement {
                        accesses.push(MemoryAccess::Write {
                            address: base.wrapping_add(1),
                            value: replacement,
                        });
                    }
                    accesses.push(MemoryAccess::Read {
                        address: base,
                        value: word as u8,
                    });
                    accesses.push(MemoryAccess::Read {
                        address: base.wrapping_add(1),
                        value: (expected >> 8) as u8,
                    });
                    let oracle = hand.call(
                        &format!("_ref_{}", reference.name),
                        &arguments,
                        0,
                        base,
                        word,
                    );
                    assert_eq!(oracle.result, expected);
                    assert_eq!(oracle.accesses, accesses);
                    assert_eq!(oracle.scratch, 0);
                    assert_eq!(
                        oracle.cycles,
                        reference.cycles + u64::from(reference.dynamic && base & 255 == 255)
                    );
                    hand_costs[index].record(&oracle);
                    for variant in &mut variants {
                        let stats = &variant.stats[index];
                        assert_eq!(stats.name, reference.name);
                        let generated = variant.image.call(
                            &format!("_{}", reference.name),
                            &arguments,
                            stats.scratch_bytes,
                            base,
                            word,
                        );
                        assert_eq!(
                            generated.result, expected,
                            "{} {} base={base:04x} word={word:04x} replacement={replacement}",
                            variant.name, reference.name
                        );
                        assert_eq!(
                            generated.accesses, oracle.accesses,
                            "{} {} access order",
                            variant.name, reference.name
                        );
                        assert_eq!(
                            generated.memory, oracle.memory,
                            "{} {} memory effects",
                            variant.name, reference.name
                        );
                        variant.costs[index].record(&generated);
                    }
                }
            }
        }
    }
    let mut csv = "kernel,variant,code_bytes,min_cycles,max_cycles,scratch_reserved,scratch_written,extra_stack_bytes,calls\n".to_owned();
    for (index, reference) in REFERENCES.iter().enumerate() {
        let costs = &hand_costs[index];
        csv.push_str(&format!(
            "{},hand,{},{},{},0,{},{},{}\n",
            reference.name,
            reference.bytes,
            costs.min_cycles,
            costs.max_cycles,
            costs.scratch,
            u8::from(reference.dynamic),
            costs.calls
        ));
        for (mode, variant) in variants.iter().enumerate() {
            let stats = &variant.stats[index];
            let costs = &variant.costs[index];
            let (bytes, cycles, scratch) = CEILINGS[mode][index];
            assert!(
                stats.code_bytes <= bytes,
                "{} {} code-size regression",
                variant.name,
                reference.name
            );
            assert!(
                costs.max_cycles <= cycles,
                "{} {} cycle regression",
                variant.name,
                reference.name
            );
            assert!(
                stats.scratch_bytes <= scratch,
                "{} {} scratch regression",
                variant.name,
                reference.name
            );
            if mode == 1 {
                assert_eq!(
                    (
                        stats.code_bytes,
                        costs.min_cycles,
                        costs.max_cycles,
                        stats.scratch_bytes,
                        costs.scratch,
                    ),
                    (
                        reference.bytes,
                        hand_costs[index].min_cycles,
                        hand_costs[index].max_cycles,
                        0,
                        0,
                    ),
                    "{} should retain its independently measured hand-reference match",
                    reference.name
                );
            }
            // These straight-line dynamic word returns retain the first byte
            // with one balanced PHA/PLA pair. Like the hand reference's entry,
            // this column is derived from the routine, not a CPU timing counter.
            let extra_stack = u8::from(mode == 1 && reference.dynamic);
            csv.push_str(&format!(
                "{},{},{},{},{},{},{},{},{}\n",
                reference.name,
                variant.name,
                stats.code_bytes,
                costs.min_cycles,
                costs.max_cycles,
                stats.scratch_bytes,
                costs.scratch,
                extra_stack,
                costs.calls
            ));
        }
    }
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("memory-handwritten-costs.csv"), &csv).unwrap();
    let calls = hand_costs.iter().map(|costs| costs.calls).sum::<usize>() * (variants.len() + 1);
    assert_eq!(calls, 55_512);
    eprintln!("{csv}Memory handwritten comparison: {calls} actual 6502 executions");
}
