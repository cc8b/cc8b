//! Execute the actual selected-instruction pass in isolation. Including its
//! private source avoids exporting an optimizer-internal testing API and lets
//! each input be compared against both its original code and handwritten code.
#![allow(dead_code)]
pub use eightbit_c::machine;
#[path = "../src/targets/mos6502/backend/register_constants.rs"]
mod register_constants;
#[path = "../src/targets/mos6502/backend/register_dead.rs"]
mod register_dead;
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
const HAND: &str = include_str!("fixtures/register_dead_handwritten_6502.s");

// All dead computations are deliberate: this stage runs after instruction
// selection and register assignment, when such instructions can be exposed.
const CASES: &[(&str, &str)] = &[
    ("chain", "lda data\ntax\ninx\ndex\ntxa\nldy #19\ndey\nlda data+1"),
    ("carry_overflow", "lda data\nadc data+1\nldx #99\nldy #77\nlda #0"),
    ("carry_branch", "lda data\ncmp data+1\nldx #99\nlda #0\nbcc @clear\nlda #1\n@clear:"),
    ("overflow_branch", "lda data\nadc data+1\nldx #99\nlda #0\nbvc @clear\nlda #1\n@clear:"),
    ("negative_branch", "lda data\ntax\nbmi @minus\nlda data+1\njmp @join\n@minus:\nlda #128\n@join:\nldy #77\nlda #0"),
    ("loop", "lda data+1\nand #15\nora #1\ntay\n@loop:\nldx #3\ndey\nbne @loop\nlda data"),
    ("read", "lda data\ntax\nldx data+1\nlda #0"),
    ("decimal", "sed\nldx #11\nlda data\nphp\npla\nsta data+18\ncld\nlda data+1"),
    ("interrupt", "sei\ncli\nldx #11\nlda data"),
    ("arithmetic", "lda data\nclc\nadc #3\nand #15\nora #1\neor #9\nlda data+1\nclc\nclv"),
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
        .join(format!("register-dead-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let mut assembly = ".setcpu \"6502\"\n.segment \"CODE\"\ndata = $9000\n".to_owned();
    let mut totals = register_dead::Stats::default();
    for (name, body) in CASES {
        let source = format!("{PREFIX}{body}{SUFFIX}");
        let mut lines: Vec<_> = source.lines().map(str::to_owned).collect();
        for _ in 0..4 {
            let analysis = register_liveness::analyze(
                &lines,
                &BTreeMap::new(),
                &BTreeMap::new(),
                StateSet::A | StateSet::D,
            );
            let output = register_dead::optimize(&lines, &analysis, &|_| false);
            totals.instructions_removed += output.stats.instructions_removed;
            totals.bytes_saved += output.stats.bytes_saved;
            totals.cycles_saved += output.stats.cycles_saved;
            lines = output.lines;
            if output.stats.instructions_removed == 0 {
                break;
            }
        }
        assembly.push_str(&format!(
            ".export {name}_before, {name}_after, {name}_after_end\n{name}_before:\n{source}\n{name}_after:\n{}\n{name}_after_end:\n",
            lines.join("\n"),
        ));
    }
    assert!(totals.instructions_removed >= 20, "{totals:?}");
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
    eprintln!("dead CPU writes: {totals:?}; cycles original/transformed/hand {total_cycles:?}");
}
