//! Assemble the actual pointer-equality pass beside its original input and
//! independent handwritten routines. The fixture's small frame description
//! supplies the private backend layout types without exporting a test API.
#![allow(dead_code)]
use eightbit_c::c99::ir::{Function, Inst, Local, Object, Program, ValueType};
pub use eightbit_c::machine;
#[path = "../src/targets/mos6502/backend/pointer_flow.rs"]
mod pointer_flow;
#[path = "../src/targets/mos6502/backend/register_alloc.rs"]
mod register_alloc;
#[path = "../src/targets/mos6502/backend/register_liveness.rs"]
mod register_liveness;
mod support;
use machine::StateSet;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

struct Frame {
    base: usize,
    isolated: bool,
    size: usize,
    locals: Vec<usize>,
    values: Vec<Option<usize>>,
    result: usize,
}
fn local_symbol(function: &Function, id: usize) -> String {
    format!("{}__local{id}", function.name)
}
fn global_symbol(program: &Program, name: &str) -> String {
    format!(
        "__eb_{}_{name}",
        if program.functions.iter().any(|f| f.name == name) {
            "fn"
        } else {
            "obj"
        }
    )
}
fn scratch_byte(operand: &str) -> Option<(&str, usize)> {
    let mut parts = operand.split('+');
    let name = parts.next()?;
    let size = match name {
        "__eb_a" | "__eb_b" | "__eb_r" => 4,
        "__eb_src" | "__eb_dst" | "__eb_len" | "__eb_sign" => 2,
        "__eb_tmp" => 1,
        _ => return None,
    };
    let byte = parts.try_fold(0usize, |sum, part| sum.checked_add(part.parse().ok()?))?;
    (byte < size).then_some((name, byte))
}
fn fixture() -> (Program, Frame, BTreeSet<usize>) {
    let function = Function {
        name: "fixture".into(),
        params: vec![0, 1],
        return_type: Some(ValueType::BYTE),
        locals: vec![
            Local {
                name: "pointer".into(),
                size: 2,
                alignment: 1,
                volatile: false,
            },
            Local {
                name: "gate".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            },
        ],
        values: vec![ValueType::WORD],
        instructions: vec![],
    };
    let program = Program {
        functions: vec![function],
        objects: vec![Object {
            placement: Default::default(),
            name: "data".into(),
            data: vec![0; 1024],
            relocations: vec![],
            read_only: false,
            alignment: 1,
        }],
        ..Program::default()
    };
    (
        program,
        Frame {
            base: 0,
            isolated: false,
            size: 16,
            locals: vec![0, 2],
            values: vec![Some(0)],
            result: 8,
        },
        BTreeSet::from([0, 1, 2]),
    )
}
fn optimize(
    source: &str,
    eligible: &BTreeSet<usize>,
    program: &Program,
    frame: &Frame,
) -> pointer_flow::Output {
    let lines: Vec<_> = source.lines().map(str::to_owned).collect();
    let analysis = register_liveness::analyze(
        &lines,
        &BTreeMap::new(),
        &BTreeMap::new(),
        StateSet::A | StateSet::D,
    );
    pointer_flow::optimize(
        &lines,
        eligible,
        &analysis,
        program,
        &program.functions[0],
        frame,
    )
}
const PREFIX:&str="lda __eb_obj_data\nsta fixture__arg0\nlda #$91\nsta fixture__arg0+1\nlda __eb_obj_data+1\nsta fixture__arg1\nlda __eb_obj_data+2\npha\nplp\n";
const SETUP: &str = "lda fixture__arg0\nsta __eb_src\nlda fixture__arg0+1\nsta __eb_src+1\n";
const SUFFIX: &str = "\nphp\nsta __eb_obj_data+16\npla\nsta __eb_obj_data+17\ncld\nrts";
fn cases() -> Vec<(&'static str, String)> {
    vec![
    ("diamond",format!("{SETUP}ldy #0\nlda (__eb_src),y\nsta __eb_obj_data+8\nlda fixture__arg1\nbeq @left\neor #31\njmp @join\n@left:\neor #63\n@join:\n{SETUP}lda (__eb_src),y\nsta __eb_obj_data+9")),
    ("loop",format!("{SETUP}lda fixture__arg1\nand #15\nora #1\ntax\nldy #0\n@loop:\n{SETUP}lda (__eb_src),y\nsta __eb_obj_data+8\niny\ndex\nbne @loop")),
    ("flags",format!("{SETUP}lda fixture__arg1\nbeq @join\neor #31\n@join:\nlda fixture__arg0+1\nsta __eb_src+1\nphp\npla\nsta __eb_obj_data+8\nldy #0\nlda (__eb_src),y")),
    ("alias",format!("{SETUP}lda fixture__arg1\nbeq @join\ninc fixture__value0\n@join:\n{SETUP}ldy #0\nlda (__eb_src),y")),
    ("unknown",format!("{SETUP}lda #<(__eb_src)\nsta __eb_dst\nlda #>(__eb_src)\nsta __eb_dst+1\nldy #0\nlda fixture__arg1\nsta (__eb_dst),y\n@join:\n{SETUP}lda (__eb_src),y")),
    ("call",format!("{SETUP}jsr pointer_clobber\n@join:\n{SETUP}ldy #0\nlda (__eb_src),y")),
    ("global",format!("{SETUP}lda #<(__eb_obj_data+32)\nsta __eb_dst\nlda #>(__eb_obj_data+32)\nsta __eb_dst+1\nldy #0\nlda fixture__arg1\nsta (__eb_dst),y ; cc8b:global-store\n@join:\n{SETUP}lda (__eb_src),y")),
]
}
fn command(program: &str, args: &[&Path]) {
    let result = Command::new(program).args(args).output().unwrap();
    assert!(
        result.status.success(),
        "{program}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn native_pointer_equalities_match_original_and_independent_hand_code() {
    let (program, frame, eligible) = fixture();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("pointer-flow-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let mut assembly=format!(".setcpu \"6502\"\n.segment \"CODE\"\n__eb_obj_data=$9000\n__eb_frames=$0200\nfixture__arg0=__eb_frames\nfixture__arg1=__eb_frames+2\nfixture__value0=__eb_frames\n__eb_src=$40\n__eb_dst=$42\n.macro fixture_prefix\n{PREFIX}.endmacro\n.macro fixture_setup\n{SETUP}.endmacro\n.macro fixture_suffix\n{SUFFIX}\n.endmacro\n");
    let mut saved = 0;
    for (name, body) in cases() {
        let source = format!("{PREFIX}{body}{SUFFIX}");
        let output = optimize(&source, &eligible, &program, &frame);
        if matches!(name, "unknown" | "call") {
            assert_eq!(output.stats.stores_removed, 0, "{name}");
        } else {
            assert!(output.stats.stores_removed > 0, "{name}");
        }
        saved += output.stats.bytes_saved;
        assembly.push_str(&format!(".export {name}_before,{name}_after,{name}_after_end\n{name}_before:\n{source}\n{name}_after:\n{}\n{name}_after_end:\n",output.lines.join("\n")));
    }
    assert!(saved >= 30, "{saved} bytes");
    assembly.push_str("pointer_clobber:\nlda #$ff\nsta __eb_src\nsta __eb_src+1\nrts\n");
    assembly.push_str(include_str!("fixtures/pointer_flow_handwritten_6502.s"));
    let source = dir.join("cases.s");
    let object = dir.join("cases.o");
    let config = dir.join("link.cfg");
    let binary = dir.join("cases.bin");
    let labels = dir.join("cases.lbl");
    fs::write(&source, assembly).unwrap();
    fs::write(
        &config,
        "MEMORY { ROM: start=$4000,size=$4000,file=%O; } SEGMENTS { CODE: load=ROM,type=ro; }",
    )
    .unwrap();
    command("ca65", &[&source, Path::new("-o"), &object]);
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
            let f: Vec<_> = line.split_whitespace().collect();
            (f.len() == 3 && f[0] == "al").then(|| {
                (
                    f[2].trim_start_matches('.').into(),
                    u16::from_str_radix(f[1], 16).unwrap(),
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
        cpu.allow_user_memory(0x200, 16).unwrap();
        cpu.allow_user_memory(0x9000, 1024).unwrap();
        cpu.trace_user_memory(true);
    }
    for (name, _) in cases() {
        let entries = [
            labels[&format!("{name}_before")],
            labels[&format!("{name}_after")],
            labels[&format!("hand_{name}")],
        ];
        assert_eq!(
            labels[&format!("{name}_after_end")] - entries[1],
            labels[&format!("hand_{name}_end")] - entries[2],
            "{name} hand size"
        );
        for flags in [0x20u8, 0x21, 0x60, 0x61] {
            for low in 0..=255u8 {
                for gate in 0..=255u8 {
                    let mut returns = [0; 3];
                    for (i, cpu) in cpus.iter_mut().enumerate() {
                        cpu.memory[0x200..0x210].fill(0xa5);
                        cpu.memory[0x40..0x44].fill(0xa5);
                        cpu.memory[0x9000..0x9400].fill(0xa5);
                        for at in 0..512 {
                            cpu.memory[0x9100 + at] =
                                (at as u8).wrapping_mul(37).wrapping_add(gate);
                        }
                        cpu.memory[0x9000] = low;
                        cpu.memory[0x9001] = gate;
                        cpu.memory[0x9002] = flags;
                        returns[i] = cpu.call(entries[i], &[]).unwrap().0;
                    }
                    for i in 1..3 {
                        assert_eq!(returns[0], returns[i], "{name} low={low} gate={gate}");
                        assert_eq!(
                            &cpus[0].memory[0x9000..0x9400],
                            &cpus[i].memory[0x9000..0x9400],
                            "{name} user bytes"
                        );
                        assert_eq!(
                            &cpus[0].memory[0x200..0x210],
                            &cpus[i].memory[0x200..0x210],
                            "{name} frame bytes"
                        );
                        assert_eq!(
                            &cpus[0].memory[0x40..0x44],
                            &cpus[i].memory[0x40..0x44],
                            "{name} pointer bytes"
                        );
                        let trace = |cpu: &support::Cpu| {
                            cpu.memory_accesses()
                                .iter()
                                .copied()
                                .filter(|access| {
                                    let address = match access {
                                        support::MemoryAccess::Read { address, .. }
                                        | support::MemoryAccess::Write { address, .. } => *address,
                                    };
                                    address >= 0x9000
                                })
                                .collect::<Vec<_>>()
                        };
                        assert_eq!(trace(&cpus[0]), trace(&cpus[i]), "{name} user access order");
                    }
                }
            }
        }
        eprintln!(
            "{name}: 262144 native cases, {} transformed/hand bytes",
            labels[&format!("{name}_after_end")] - entries[1]
        );
    }
}

#[test]
fn volatile_escaped_mutated_and_link_unstable_sources_fail_closed() {
    let (mut program, frame, eligible) = fixture();
    for op in ["inc", "dec", "stx", "sty", "asl", "lsr", "rol", "ror"] {
        let source = format!(
            "{SETUP}{op} fixture__value0\n{op} fixture__value0+1\njoin:\n{SETUP}lda #0\nrts"
        );
        assert_eq!(
            optimize(&source, &eligible, &program, &frame)
                .stats
                .stores_removed,
            0,
            "{op}"
        );
    }
    let source = format!("{SETUP}join:\n{SETUP}lda #0\nrts");
    assert_eq!(
        optimize(&source, &BTreeSet::new(), &program, &frame)
            .stats
            .stores_removed,
        0
    );
    for effect in [
        Inst::Load {
            dst: 0,
            address: 0,
            volatile: true,
        },
        Inst::Store {
            address: 0,
            src: 0,
            volatile: true,
        },
    ] {
        program.functions[0].instructions = vec![effect];
        assert_eq!(
            optimize(&source, &eligible, &program, &frame)
                .lines
                .join("\n"),
            source
        );
    }
    program.functions[0].instructions.clear();
    for immediate in ["#<*", "#>*", "#<@local", "#>.local"] {
        let source = format!(
            "lda {immediate}\nsta __eb_src\njoin:\nlda {immediate}\nsta __eb_src\nlda #0\nrts"
        );
        assert_eq!(
            optimize(&source, &eligible, &program, &frame)
                .stats
                .stores_removed,
            0,
            "{immediate}"
        );
    }
    for mutation in [
        "lda #2\nsta __eb_src",
        "lda #2\nsta $40",
        "sta $8000",
        "sta (__eb_dst),y",
        "inc __eb_src+0+0",
        "jsr external",
    ] {
        let source=format!("lda fixture__arg0\nsta __eb_src\n{mutation}\njoin:\nlda fixture__arg0\nsta __eb_src\nlda #0\nrts");
        assert_eq!(
            optimize(&source, &eligible, &program, &frame)
                .stats
                .stores_removed,
            0,
            "{mutation}"
        );
    }
    for edge in ["jmp missing", "jmp (__eb_dst)", ".byte $ff"] {
        let source = format!("{SETUP}{edge}\njoin:\n{SETUP}rts");
        assert_eq!(
            optimize(&source, &eligible, &program, &frame)
                .lines
                .join("\n"),
            source
        );
    }
}

#[test]
fn missing_predecessor_facts_and_mutating_backedges_keep_pointer_setup() {
    let (program, frame, eligible) = fixture();
    let absent = format!("lda fixture__arg1\nbeq join\n{SETUP}join:\n{SETUP}lda #0\nrts");
    assert_eq!(
        optimize(&absent, &eligible, &program, &frame)
            .stats
            .stores_removed,
        0,
        "one predecessor has never established either pointer byte"
    );
    let changed = format!(
        "{SETUP}again:\n{SETUP}inc fixture__value0\ninc fixture__value0+1\ndex\nbne again\nlda #0\nrts"
    );
    assert_eq!(
        optimize(&changed, &eligible, &program, &frame)
            .stats
            .stores_removed,
        0,
        "backedge writes change both physical frame bytes"
    );
    let entry = format!("entry:\n{SETUP}dex\nbne entry\nlda #0\nrts");
    assert_eq!(
        optimize(&entry, &eligible, &program, &frame)
            .stats
            .stores_removed,
        0,
        "a known backedge cannot override unknown external entry values"
    );
}
