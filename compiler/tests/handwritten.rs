//! Independent hand-coded algorithms are a third oracle beside original typed
//! C IR and generated machine code. Cost comparisons are baselines, not claims
//! that either implementation is globally optimal.

mod support;

use eightbit_c::{compile, ir, mos6502, search};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use support::Cpu;

const SOURCE: &str = r#"
#include <stdint.h>
uint8_t add8(uint8_t a, uint8_t b) { return a + b; }
uint8_t sub8(uint8_t a, uint8_t b) { return a - b; }
uint8_t average8(uint8_t a, uint8_t b) { return (a + b) >> 1; }
uint8_t mix8(uint8_t a, uint8_t b) { return (a ^ b) | ((a & b) >> 1); }
uint8_t invert8(uint8_t a) { return ~a; }
uint8_t scale3(uint8_t a) { return a * 3; }
uint8_t blend8(uint8_t a, uint8_t b) { return (a & 240) | (b & 15); }
uint16_t add16(uint16_t a, uint16_t b) { return a + b; }
uint16_t sub16(uint16_t a, uint16_t b) { return a - b; }
uint16_t multiply16(uint16_t a, uint16_t b) { return (uint16_t)((unsigned int)a * b); }
uint16_t left16(uint16_t a, uint8_t n) { return (uint16_t)((unsigned int)a << n); }
uint16_t right16(uint16_t a, uint8_t n) { return a >> n; }
int16_t signed_right16(int16_t a, uint8_t n) { return a >> n; }
uint16_t tile_offset(uint8_t row, uint8_t column) { return row * 28 + column; }
"#;

enum Cycles {
    Fixed(u64),
    Multiply,
    Left,
    Right,
    SignedRight,
}
struct Reference {
    name: &'static str,
    bytes: u32,
    scratch: u16,
    cycles: Cycles,
}
impl Reference {
    fn cycles_for(&self, arguments: &[u16]) -> u64 {
        match self.cycles {
            Cycles::Fixed(cycles) => cycles,
            Cycles::Multiply => 487 + 17 * u64::from(arguments[1].count_ones()),
            Cycles::Left if arguments[1] == 0 => 24,
            Cycles::Right | Cycles::SignedRight if arguments[1] == 0 => 26,
            Cycles::Left => 22 + 12 * u64::from(arguments[1]),
            Cycles::Right => 24 + 12 * u64::from(arguments[1]),
            Cycles::SignedRight => 24 + 14 * u64::from(arguments[1]),
        }
    }
}
const REFERENCES: [Reference; 14] = [
    Reference {
        name: "add8",
        bytes: 6,
        scratch: 0,
        cycles: Cycles::Fixed(14),
    },
    Reference {
        name: "sub8",
        bytes: 6,
        scratch: 0,
        cycles: Cycles::Fixed(14),
    },
    Reference {
        name: "average8",
        bytes: 7,
        scratch: 0,
        cycles: Cycles::Fixed(16),
    },
    Reference {
        name: "mix8",
        bytes: 14,
        scratch: 1,
        cycles: Cycles::Fixed(26),
    },
    Reference {
        name: "invert8",
        bytes: 5,
        scratch: 0,
        cycles: Cycles::Fixed(11),
    },
    Reference {
        name: "scale3",
        bytes: 7,
        scratch: 0,
        cycles: Cycles::Fixed(16),
    },
    Reference {
        name: "blend8",
        bytes: 13,
        scratch: 1,
        cycles: Cycles::Fixed(22),
    },
    Reference {
        name: "add16",
        bytes: 13,
        scratch: 0,
        cycles: Cycles::Fixed(26),
    },
    Reference {
        name: "sub16",
        bytes: 13,
        scratch: 0,
        cycles: Cycles::Fixed(26),
    },
    Reference {
        name: "multiply16",
        bytes: 49,
        scratch: 5,
        cycles: Cycles::Multiply,
    },
    Reference {
        name: "left16",
        bytes: 19,
        scratch: 1,
        cycles: Cycles::Left,
    },
    Reference {
        name: "right16",
        bytes: 20,
        scratch: 1,
        cycles: Cycles::Right,
    },
    Reference {
        name: "signed_right16",
        bytes: 22,
        scratch: 1,
        cycles: Cycles::SignedRight,
    },
    Reference {
        name: "tile_offset",
        bytes: 43,
        scratch: 1,
        cycles: Cycles::Fixed(82),
    },
];

// Recorded after independently measured candidate-search improvements, not an
// optimality target: all fourteen kernels match these particular handwritten routines.
// Fixed-cycle kernels have exact ceilings. Loop kernels get 32 extra cycles
// for layout-dependent branch page crossings as surrounding code changes.
// Reducing these budgets after a measured improvement is a deliberate review.
const OPTIMIZED_CEILINGS: [(u32, u64, u16); 14] = [
    (6, 14, 0),
    (6, 14, 0),
    (7, 16, 0),
    (14, 26, 1),
    (5, 11, 0),
    (7, 16, 0),
    (13, 22, 1),
    (13, 26, 0),
    (13, 26, 0),
    (49, 791, 5),
    (19, 234, 1),
    (20, 236, 1),
    (22, 266, 1),
    (43, 82, 1),
];

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("handwritten-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Retained hand-reference artifacts: {}", self.0.display());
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
        assert!(
            !source.lines().any(|line| line.trim() == "cld"),
            "{name}: arithmetic routines must rely on the caller's binary mode"
        );
        let assembly = workspace.path(&format!("{name}.s"));
        let object = workspace.path(&format!("{name}.o"));
        let binary = workspace.path(&format!("{name}.bin"));
        let labels = workspace.path(&format!("{name}.lbl"));
        let config = workspace.path("link.cfg");
        fs::write(&assembly, source).unwrap();
        fs::write(&config, "MEMORY { RAM: start=$8000, size=$7FFE, file=%O; }\nSEGMENTS { CODE: load=RAM, type=ro, align=$100; }\n").unwrap();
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
        let bytes = fs::read(binary).unwrap();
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
        Self {
            cpu: Cpu::new(&bytes, 0x8000),
            labels,
            bytes: bytes.len(),
        }
    }
    fn call(&mut self, symbol: &str, encoded: &[u8], scratch: u16) -> (u16, u64, u16) {
        let entry = self.labels[symbol];
        let result = self
            .cpu
            .call_guarded(entry, encoded, scratch)
            .unwrap_or_else(|error| panic!("{symbol}{encoded:?}: {error}"));
        (
            result.0,
            self.cpu.last_cycles(),
            self.cpu.last_scratch_bytes(),
        )
    }
}

#[derive(Clone)]
struct Observed {
    min: u64,
    max: u64,
    samples: usize,
    scratch_written: u16,
}
impl Default for Observed {
    fn default() -> Self {
        Self {
            min: u64::MAX,
            max: 0,
            samples: 0,
            scratch_written: 0,
        }
    }
}
impl Observed {
    fn add(&mut self, cycles: u64, scratch_written: u16) {
        self.min = self.min.min(cycles);
        self.max = self.max.max(cycles);
        self.samples += 1;
        self.scratch_written = self.scratch_written.max(scratch_written);
    }
}
struct Variant {
    name: String,
    image: Image,
    stats: Vec<mos6502::FunctionStats>,
    observed: Vec<Observed>,
}
struct Comparison {
    original: ir::Program,
    reference: Image,
    reference_observed: Vec<Observed>,
    variants: Vec<Variant>,
    _workspace: Workspace,
}
impl Comparison {
    fn new() -> Self {
        let workspace = Workspace::new();
        fs::write(workspace.path("source.c"), SOURCE).unwrap();
        let reference = Image::assemble(
            &workspace,
            "reference",
            include_str!("fixtures/handwritten_6502.s"),
        );
        for spec in &REFERENCES {
            let begin = reference.labels[&format!("_ref_{}", spec.name)];
            let end = reference.labels[&format!("_ref_{}_end", spec.name)];
            assert_eq!(
                u32::from(end - begin),
                spec.bytes,
                "handwritten {} byte count",
                spec.name
            );
        }
        let mut variants = Vec::new();
        for optimize in [false, true] {
            let program = compile(SOURCE, optimize).unwrap();
            let output = mos6502::emit_program_with_options(&program, optimize).unwrap();
            let image = Image::assemble(
                &workspace,
                if optimize { "optimized" } else { "plain" },
                &output.assembly,
            );
            assert_eq!(
                image.bytes as u32,
                output.functions.iter().map(|s| s.code_bytes).sum::<u32>()
            );
            variants.push(Variant {
                name: if optimize {
                    "optimized"
                } else {
                    "unoptimized_ir"
                }
                .into(),
                image,
                stats: output.functions,
                observed: vec![Observed::default(); REFERENCES.len()],
            });
        }
        let optimized_ir = compile(SOURCE, true).unwrap();
        let candidate_counts = variants[1]
            .stats
            .iter()
            .map(|stats| stats.selection_candidates)
            .collect::<Vec<_>>();
        let max_candidates = *candidate_counts.iter().max().unwrap();
        assert!(
            (1..=16).contains(&max_candidates),
            "unexpectedly large selection test matrix"
        );
        for candidate in 0..max_candidates {
            let name = if candidate == 0 {
                "generic".to_owned()
            } else {
                format!("forced_candidate_{candidate}")
            };
            let mut assembly = String::new();
            let mut stats = Vec::new();
            for (index, function) in optimized_ir.functions.iter().enumerate() {
                // Functions with fewer alternatives repeat their last one.
                // Thus every available alternative gets the complete domain,
                // without requiring identical candidate counts across kernels.
                let selected = candidate.min(candidate_counts[index] - 1);
                let program = ir::Program {
                    functions: vec![function.clone()],
                    arrays: Vec::new(),
                };
                let output = mos6502::emit_program_with_selection(
                    &program,
                    true,
                    mos6502::SelectionPolicy::Candidate(selected),
                )
                .unwrap();
                assert_eq!(output.functions[0].selected_candidate, selected);
                if candidate == 0 {
                    let generic = mos6502::emit_program_with_selection(
                        &program,
                        true,
                        mos6502::SelectionPolicy::Generic,
                    )
                    .unwrap();
                    assert_eq!(output.assembly, generic.assembly);
                }
                assembly += &output.assembly;
                stats.extend(output.functions);
            }
            let image = Image::assemble(&workspace, &name, &assembly);
            assert_eq!(
                image.bytes as u32,
                stats.iter().map(|s| s.code_bytes).sum::<u32>()
            );
            variants.push(Variant {
                name,
                image,
                stats,
                observed: vec![Observed::default(); REFERENCES.len()],
            });
        }
        for (name, objective) in [
            ("searched_size", search::Objective::Size),
            ("searched_speed", search::Objective::Speed),
        ] {
            let options = search::Options {
                budget: 64,
                seed: 0x6502_c0de,
                objective,
            };
            let result = search::optimize_program(&optimized_ir, &options).unwrap();
            let emitted = mos6502::emit_program_with_selection(
                &result.program,
                true,
                options.selection_policy(),
            )
            .unwrap();
            for (report, stats) in result.reports.iter().zip(&emitted.functions) {
                assert!(report.evaluations <= 64);
                assert_eq!(report.winner.code_bytes, stats.code_bytes);
                assert_eq!(report.winner.cycles, stats.cycles);
                assert_eq!(report.winner.scratch_bytes, stats.scratch_bytes);
            }
            let image = Image::assemble(&workspace, name, &emitted.assembly);
            assert_eq!(
                image.bytes as u32,
                emitted.functions.iter().map(|s| s.code_bytes).sum::<u32>()
            );
            variants.push(Variant {
                name: name.into(),
                image,
                stats: emitted.functions,
                observed: vec![Observed::default(); REFERENCES.len()],
            });
        }
        Self {
            original: compile(SOURCE, false).unwrap(),
            reference,
            reference_observed: vec![Observed::default(); REFERENCES.len()],
            variants,
            _workspace: workspace,
        }
    }
    fn check(&mut self, index: usize, arguments: &[u16]) {
        let spec = &REFERENCES[index];
        let function = &self.original.functions[index];
        assert_eq!(function.name, spec.name);
        let expected = ir::evaluate(function, arguments).unwrap();
        let mut encoded = Vec::new();
        for (value, parameter) in arguments.iter().zip(&function.params) {
            encoded.push(*value as u8);
            if parameter.ty.bits() == 16 {
                encoded.push((value >> 8) as u8);
            }
        }
        let (value, cycles, scratch_written) =
            self.reference
                .call(&format!("_ref_{}", spec.name), &encoded, spec.scratch);
        assert_eq!(
            value & function.return_type.mask(),
            expected,
            "handwritten {}{arguments:?}",
            spec.name
        );
        assert_eq!(
            cycles,
            spec.cycles_for(arguments),
            "independent cycle formula {}{arguments:?}",
            spec.name
        );
        self.reference_observed[index].add(cycles, scratch_written);
        for variant in &mut self.variants {
            let stats = &variant.stats[index];
            let (value, cycles, scratch_written) =
                variant
                    .image
                    .call(&format!("_{}", spec.name), &encoded, stats.scratch_bytes);
            assert_eq!(
                value & function.return_type.mask(),
                expected,
                "{} generated {}{arguments:?}",
                variant.name,
                spec.name
            );
            if let Some(reported) = stats.cycles {
                assert_eq!(
                    cycles,
                    u64::from(reported),
                    "backend cycle metadata {}",
                    spec.name
                );
            }
            variant.observed[index].add(cycles, scratch_written);
        }
    }
    fn report(&self) {
        let mut csv = String::from("function,mode,inputs,bytes,cycles_min,cycles_max,scratch_declared,scratch_write_extent,selected_candidate,selection_name,available_candidates\n");
        for (index, spec) in REFERENCES.iter().enumerate() {
            let reference = &self.reference_observed[index];
            csv += &format!(
                "{},handwritten,{},{},{},{},{},{},,,\n",
                spec.name,
                reference.samples,
                spec.bytes,
                reference.min,
                reference.max,
                spec.scratch,
                reference.scratch_written
            );
            assert_eq!(
                reference.scratch_written, spec.scratch,
                "handwritten {} scratch extent",
                spec.name
            );
            for variant in &self.variants {
                let stats = &variant.stats[index];
                let observed = &variant.observed[index];
                csv += &format!(
                    "{},{},{},{},{},{},{},{},{},\"{}\",{}\n",
                    spec.name,
                    variant.name,
                    observed.samples,
                    stats.code_bytes,
                    observed.min,
                    observed.max,
                    stats.scratch_bytes,
                    observed.scratch_written,
                    stats.selected_candidate,
                    stats.selection_name.replace('"', "\"\""),
                    stats.selection_candidates
                );
                if variant.name == "optimized" {
                    let (bytes, cycles, scratch) = OPTIMIZED_CEILINGS[index];
                    assert!(
                        stats.code_bytes <= bytes,
                        "{} code size regression: {} > {bytes}",
                        spec.name,
                        stats.code_bytes
                    );
                    assert!(
                        observed.max <= cycles,
                        "{} measured cycle regression: {} > {cycles}",
                        spec.name,
                        observed.max
                    );
                    assert!(
                        stats.scratch_bytes <= scratch,
                        "{} scratch regression: {} > {scratch}",
                        spec.name,
                        stats.scratch_bytes
                    );
                }
            }
        }
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/handwritten-costs.csv");
        fs::write(&path, &csv).unwrap();
        eprintln!(
            "Handwritten comparison (binary-mode entry; measured cycles include RTS):\n{csv}Report: {}",
            path.display()
        );
    }
}

#[test]
fn handwritten_algorithms_match_original_ir_compiled_and_searched_code() {
    let mut comparison = Comparison::new();
    for a in 0..=255 {
        comparison.check(4, &[a]);
        comparison.check(5, &[a]);
        for b in 0..=255 {
            for index in [0, 1, 2, 3, 6, 13] {
                comparison.check(index, &[a, b]);
            }
        }
    }
    const EDGES: [u16; 16] = [
        0, 1, 2, 7, 15, 127, 128, 255, 256, 257, 32767, 32768, 32769, 65280, 65534, 65535,
    ];
    for a in EDGES {
        for b in EDGES {
            for index in [7, 8, 9] {
                comparison.check(index, &[a, b]);
            }
        }
        for count in 0..16 {
            for index in [10, 11, 12] {
                comparison.check(index, &[a, count]);
            }
        }
    }
    let mut seed = 0x6502_c0deu32;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as u16
    };
    for _ in 0..1024 {
        let a = next();
        let b = next();
        for index in [7, 8, 9] {
            comparison.check(index, &[a, b]);
        }
        for index in [10, 11, 12] {
            comparison.check(index, &[a, b & 15]);
        }
    }
    comparison.report();
    let inputs = comparison
        .reference_observed
        .iter()
        .map(|o| o.samples)
        .sum::<usize>();
    assert_eq!(inputs, 401408);
    eprintln!(
        "Hand-reference coverage: {inputs} inputs, {} compiler variants, {} native executions",
        comparison.variants.len(),
        inputs * (comparison.variants.len() + 1)
    );
}
