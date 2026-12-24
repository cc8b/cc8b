//! Execute CFG register-constant rewrites in isolation. Including its
//! private source avoids exporting an optimizer-internal testing API and lets
//! each input be compared against both its original code and handwritten code.
#![allow(dead_code)]
pub use eightbit_c::machine;
#[path = "../src/targets/mos6502/backend/register_constants.rs"]
mod register_constants;
#[path = "../src/targets/mos6502/backend/register_forward.rs"]
mod register_forward;
#[path = "../src/targets/mos6502/backend/register_liveness.rs"]
mod register_liveness;
mod support;

use machine::StateSet;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

const PREFIX: &str = "lda data+2\npha\nplp\n";
const SUFFIX: &str = "\nphp\nsta data+16\npla\nsta data+17\ncld\nrts";
const HAND: &str = include_str!("fixtures/register_constants_handwritten_6502.s");

// Joins and loops retain register constants; N/Z observations and user-memory
// access order are independently checked against the original and hand code.
const CASES: &[(&str, &str)] = &[
    ("diamond", "lda data\nbeq @left\nldx #7\njmp @join\n@left:\nldx #7\n@join:\nldx #7\nlda data+1\nstx data+4"),
    ("loop", "lda data\nand #15\nora #1\ntax\nldy #3\n@loop:\nldy #3\nlda data+1\nsta data+4\ndex\nbne @loop\nsty data+5"),
    ("steps", "ldx #255\nldy #0\n@join:\nldx #0\nphp\npla\nsta data+4\nldy #255\nphp\npla\nsta data+5\ntxa"),
    ("transfers", "lda data\nbeq @left\nldy #7\njmp @join\n@left:\nldy #7\n@join:\nlda #7\nphp\nsta data+4\npla\nsta data+5\nlda #3\nldx #3\nphp\npla\nsta data+6\ntxa"),
    ("flags", "ldx #0\nlda data\nldx #0\nldy #0\nphp\npla\nsta data+4\ntxa"),
    ("changing", "lda data\nand #15\nora #1\ntax\nldy #7\n@loop:\nldy #7\nlda data+1\nsta data+4\niny\ndex\nbne @loop\ntya"),
    ("edges", "lda data\nbeq @zero\ncmp #165\nbne @join\nlda #165\nsta data+4\njmp @join\n@zero:\nlda #0\nsta data+5\n@join:\nldx data+1\ncpx #254\nbne @done\nldx #254\nstx data+6\n@done:\neor data+1"),
    ("carry", "lda data\ncmp data+1\nbcc @below\nsec\nsbc data+1\njmp @done\n@below:\nsta data+4\nclc\nadc data+1\n@done:"),
];

fn command(program: &str, args: &[&Path]) {
    let result = Command::new(program).args(args).output().unwrap();
    assert!(
        result.status.success(),
        "{program}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn exhaustive_native_flags_control_flow_and_memory_match_original_and_hand_code() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("register-constants-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let mut assembly = ".setcpu \"6502\"\n.segment \"CODE\"\ndata = $9000\n".to_owned();
    let mut totals = register_constants::Stats::default();
    for (name, body) in CASES {
        let source = format!("{PREFIX}{body}{SUFFIX}");
        let mut lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let analysis = register_liveness::analyze(
            &lines,
            &BTreeMap::new(),
            &BTreeMap::new(),
            StateSet::A | StateSet::D,
        );
        let output = register_constants::optimize(&lines, &analysis);
        totals.loads_removed += output.stats.loads_removed;
        totals.carry_setups_removed += output.stats.carry_setups_removed;
        totals.transfers += output.stats.transfers;
        totals.steps += output.stats.steps;
        totals.bytes_saved += output.stats.bytes_saved;
        totals.cycles_saved += output.stats.cycles_saved;
        lines = output.lines;
        assembly.push_str(&format!(
            ".export {name}_before, {name}_after, {name}_after_end\n{name}_before:\n{source}\n{name}_after:\n{}\n{name}_after_end:\n",
            lines.join("\n"),
        ));
    }
    assert!(
        totals.loads_removed >= 3 && totals.transfers >= 2 && totals.steps >= 2,
        "{totals:?}"
    );
    assert_eq!(totals.carry_setups_removed, 2);
    assembly.push_str(HAND);
    let source = dir.join("cases.s");
    let object = dir.join("cases.o");
    let listing = dir.join("cases.lst");
    let config = dir.join("link.cfg");
    let binary = dir.join("cases.bin");
    let labels = dir.join("cases.lbl");
    fs::write(&source, assembly).unwrap();
    fs::write(
        &config,
        "MEMORY { ROM: start=$4000, size=$4000, file=%O; } SEGMENTS { CODE: load=ROM, type=ro; }",
    )
    .unwrap();
    command(
        "ca65",
        &[&source, Path::new("-o"), &object, Path::new("-l"), &listing],
    );
    command(
        "ld65",
        &[
            Path::new("-C"),
            &config,
            &object,
            Path::new("-o"),
            &binary,
            Path::new("-Ln"),
            &labels,
        ],
    );
    let labels: BTreeMap<String, u16> = fs::read_to_string(labels)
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
    let image = fs::read(binary).unwrap();
    let mut cpus = [
        support::Cpu::new(&image, 0x4000),
        support::Cpu::new(&image, 0x4000),
        support::Cpu::new(&image, 0x4000),
    ];
    for cpu in &mut cpus {
        cpu.allow_user_memory(0x9000, 32).unwrap();
        cpu.trace_user_memory(true);
    }
    let mut total_cycles = [0u64; 3];
    for (name, _) in CASES {
        let entries = [
            labels[&format!("{name}_before")],
            labels[&format!("{name}_after")],
            labels[&format!("hand_{name}")],
        ];
        let transformed_bytes = labels[&format!("{name}_after_end")] - entries[1];
        let hand_bytes = labels[&format!("hand_{name}_end")] - entries[2];
        assert_eq!(
            transformed_bytes, hand_bytes,
            "{name}: selected pass versus hand size"
        );
        for flags in [0x20u8, 0x21, 0x60, 0x61] {
            for a in 0..=255u8 {
                for b in 0..=255u8 {
                    let mut result = [0; 3];
                    for i in 0..3 {
                        cpus[i].memory[0x9000..0x9020].fill(0xa5);
                        cpus[i].memory[0x9000] = a;
                        cpus[i].memory[0x9001] = b;
                        cpus[i].memory[0x9002] = flags;
                        result[i] = cpus[i].call(entries[i], &[]).unwrap().0 as u8;
                        total_cycles[i] += cpus[i].last_cycles();
                    }
                    assert_eq!(result[0], result[1], "{name} ({a}, {b}) flags={flags}");
                    assert_eq!(result[0], result[2], "hand {name} ({a}, {b}) flags={flags}");
                    for i in 1..3 {
                        assert_eq!(
                            &cpus[0].memory[0x9000..0x9020],
                            &cpus[i].memory[0x9000..0x9020],
                            "{name} ({a}, {b}) flags={flags}"
                        );
                        assert_eq!(
                            cpus[0].memory_accesses(),
                            cpus[i].memory_accesses(),
                            "{name} observable read/write order ({a}, {b}) flags={flags}"
                        );
                    }
                }
            }
        }
        eprintln!(
            "{name}: 262144 native cases, {transformed_bytes} bytes matches handwritten code"
        );
    }
    assert!(total_cycles[1] < total_cycles[0], "{total_cycles:?}");
    eprintln!("register constants: {totals:?}; cycles original/transformed/hand {total_cycles:?}");
}
