//! Ordinary-global retention: actual-pass assembly comparisons plus independent
//! host C checks of the complete emitted program and volatile access paths.
#![allow(dead_code)]
pub use eightbit_c::c99::ir::{Function, Inst, Program};
pub use eightbit_c::machine;
#[path = "../src/targets/mos6502/backend/register_alloc.rs"]
mod register_alloc;
#[path = "../src/targets/mos6502/backend/register_globals.rs"]
mod register_globals;
#[path = "../src/targets/mos6502/backend/register_liveness.rs"]
mod register_liveness;
mod support;

use eightbit_c::c99::{
    self,
    backend::EmitOptions,
    ir::{Object, ValueType},
};
use machine::StateSet;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};

// The included production Facts adapter reads only these layout fields.
#[derive(Default)]
struct Frame {
    locals: Vec<usize>,
    isolated: bool,
    values: Vec<Option<usize>>,
    result: usize,
    size: usize,
    base: usize,
}
fn global_symbol(program: &Program, name: &str) -> String {
    if program.functions.iter().any(|f| f.name == name) {
        format!("__eb_fn_{name}")
    } else {
        format!("__eb_obj_{name}")
    }
}
fn local_symbol(f: &Function, id: usize) -> String {
    format!("{}__local{id}", f.name)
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
    let byte = parts.try_fold(0usize, |n, p| n.checked_add(p.parse().ok()?))?;
    (byte < size).then_some((name, byte))
}
const PREFIX: &str = "lda $9102\npha\nplp\n";
const SUFFIX: &str = "\nphp\nsta $9110\npla\nsta $9111\ncld\nrts";
const HAND: &str = include_str!("fixtures/register_globals_handwritten_6502.s");
const SOURCE: &str = include_str!("fixtures/register_globals.c");
static NEXT: AtomicUsize = AtomicUsize::new(0);
fn directory(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "register-globals-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&p).unwrap();
    p
}
fn execute(command: &mut Command) -> Vec<u8> {
    let o = command.output().unwrap();
    assert!(
        o.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    o.stdout
}
fn labels(path: &Path) -> BTreeMap<String, u16> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let f: Vec<_> = line.split_whitespace().collect();
            (f.len() == 3 && f[0] == "al").then(|| {
                (
                    f[2].trim_start_matches('.').to_owned(),
                    u16::from_str_radix(f[1], 16).unwrap(),
                )
            })
        })
        .collect()
}

// The final integer is the expected number of static ordinary loads removed.
const CASES:&[(&str,&str,usize)]=&[
 ("repeat","lda __eb_obj_data ; cc8b:ordinary-global-load\nsta __eb_frames+8\ntax\nlda __eb_obj_data+0 ; cc8b:ordinary-global-load",1),
 ("store","lda $9100\nsta __eb_obj_data ; cc8b:ordinary-global-store\nlda __eb_obj_data ; cc8b:ordinary-global-load",1),
 ("flags_live","lda __eb_obj_data ; cc8b:ordinary-global-load\nldx #0\nlda __eb_obj_data ; cc8b:ordinary-global-load",0),
 ("flags_dead","lda __eb_obj_data ; cc8b:ordinary-global-load\nldx #0\nlda __eb_obj_data ; cc8b:ordinary-global-load\ncmp #7",1),
 ("volatile_read","lda $9100\nsta __eb_obj_data ; cc8b:ordinary-global-store\nlda __eb_obj_data",0),
 ("volatile_store","lda __eb_obj_data ; cc8b:ordinary-global-load\nsta __eb_obj_data\nlda __eb_obj_data ; cc8b:ordinary-global-load",0),
 ("alias","ldx $9101\nlda __eb_obj_data ; cc8b:ordinary-global-load\nstx $9000\nlda __eb_obj_data ; cc8b:ordinary-global-load",0),
 ("readonly","lda $9100\nsta __eb_obj_rom ; cc8b:ordinary-global-store\nlda __eb_obj_rom ; cc8b:ordinary-global-load",0),
 ("bounds","lda __eb_obj_data+16 ; cc8b:ordinary-global-load\nlda __eb_obj_data+16 ; cc8b:ordinary-global-load",0),
 ("join","lda __eb_obj_data ; cc8b:ordinary-global-load\nbmi @join\nnop\n@join:\nlda __eb_obj_data ; cc8b:ordinary-global-load",0),
 ("loop","ldx #3\n@loop:\nlda __eb_obj_data ; cc8b:ordinary-global-load\nsta __eb_frames+8\nlda __eb_obj_data ; cc8b:ordinary-global-load\nsta $9104\ndex\nbne @loop",1),
 ("decimal","sed\nlda $9100\nldx #0\nsta __eb_obj_data ; cc8b:ordinary-global-store\nlda __eb_obj_data ; cc8b:ordinary-global-load",0),
 ("call","lda __eb_obj_data ; cc8b:ordinary-global-load\njsr change_global\nlda __eb_obj_data ; cc8b:ordinary-global-load",0),
];

#[test]
fn native_actual_pass_preserves_flags_aliases_writes_and_all_unqualified_reads() {
    let function = Function {
        name: "test".into(),
        params: vec![],
        return_type: Some(ValueType::BYTE),
        locals: vec![],
        values: vec![],
        instructions: vec![],
    };
    let program = Program {
        functions: vec![function.clone()],
        roots: vec![],
        objects: vec![
            Object {
                placement: Default::default(),
                name: "data".into(),
                data: vec![0; 16],
                read_only: false,
                alignment: 1,
                relocations: vec![],
            },
            Object {
                placement: Default::default(),
                name: "rom".into(),
                data: vec![0; 8],
                read_only: true,
                alignment: 1,
                relocations: vec![],
            },
        ],
    };
    let frame = Frame {
        size: 32,
        ..Frame::default()
    };
    let mut assembly=".setcpu \"6502\"\n.segment \"CODE\"\n__eb_obj_data=$9000\n__eb_obj_rom=$9040\n__eb_frames=$9200\n".to_owned();
    for (name, body, expected) in CASES {
        let source = format!("{PREFIX}{body}{SUFFIX}");
        let lines: Vec<_> = source.lines().map(str::to_owned).collect();
        let analysis = register_liveness::analyze(
            &lines,
            &BTreeMap::new(),
            &BTreeMap::new(),
            StateSet::A | StateSet::D,
        );
        let output = register_globals::optimize(&lines, &analysis, &program, &function, &frame);
        assert_eq!(output.stats.loads_removed, *expected, "{name}");
        assert_eq!(output.stats.bytes_saved, expected * 3);
        assert_eq!(output.stats.cycles_saved, expected * 4);
        assembly.push_str(&format!(".export {name}_before,{name}_after,{name}_after_end\n{name}_before:\n{source}\n{name}_after:\n{}\n{name}_after_end:\n",output.lines.join("\n")));
    }
    assembly.push_str("change_global:\nlda $9101\nsta __eb_obj_data\nrts\n");
    assembly.push_str(HAND);
    let dir = directory("machine");
    let source = dir.join("cases.s");
    let object = dir.join("cases.o");
    let config = dir.join("link.cfg");
    let binary = dir.join("cases.bin");
    fs::write(&source, assembly).unwrap();
    fs::write(
        &config,
        "MEMORY { ROM: start=$4000, size=$4000, file=%O; } SEGMENTS { CODE: load=ROM, type=ro; }",
    )
    .unwrap();
    execute(
        Command::new("ca65")
            .arg(&source)
            .arg("-o")
            .arg(&object)
            .arg("-l")
            .arg(dir.join("cases.lst")),
    );
    execute(
        Command::new("ld65")
            .arg("-C")
            .arg(&config)
            .arg(&object)
            .arg("-o")
            .arg(&binary)
            .arg("-Ln")
            .arg(dir.join("cases.lbl")),
    );
    let symbols = labels(&dir.join("cases.lbl"));
    let image = fs::read(binary).unwrap();
    let mut cpus = [
        Cpu::new(&image, 0x4000),
        Cpu::new(&image, 0x4000),
        Cpu::new(&image, 0x4000),
    ];
    for cpu in &mut cpus {
        cpu.allow_user_memory(0x9000, 0x220).unwrap();
        cpu.trace_user_memory(true);
    }
    let mut cycles = [0u64; 3];
    for (name, _, removed) in CASES {
        let entries = [
            symbols[&format!("{name}_before")],
            symbols[&format!("{name}_after")],
            symbols[&format!("hand_{name}")],
        ];
        let bytes = symbols[&format!("{name}_after_end")] - entries[1];
        assert_eq!(
            bytes,
            symbols[&format!("hand_{name}_end")] - entries[2],
            "{name}: handwritten size"
        );
        for flags in [0x20u8, 0x21, 0x60, 0x61] {
            for a in 0..=255u8 {
                for b in 0..=255u8 {
                    let mut result = [0u16; 3];
                    for i in 0..3 {
                        cpus[i].memory[0x9000..0x9220].fill(0xa5);
                        cpus[i].memory[0x9000] = a;
                        cpus[i].memory[0x9001] = b;
                        cpus[i].memory[0x9100] = a;
                        cpus[i].memory[0x9101] = b;
                        cpus[i].memory[0x9102] = flags;
                        result[i] = cpus[i].call(entries[i], &[]).unwrap().0;
                        cycles[i] += cpus[i].last_cycles();
                    }
                    assert_eq!(result[0], result[1], "{name}: {a},{b},flags={flags}");
                    assert_eq!(result[0], result[2], "hand {name}: {a},{b},flags={flags}");
                    for i in 1..3 {
                        assert_eq!(
                            &cpus[0].memory[0x9000..0x9220],
                            &cpus[i].memory[0x9000..0x9220],
                            "{name}: complete memory"
                        );
                    }
                    // Only explicitly ordinary reads removed by positive kernels may
                    // differ. Every write and every unknown/volatile observation stays.
                    let observable = |access: &&MemoryAccess| {
                        !(*removed != 0
                            && matches!(
                                access,
                                MemoryAccess::Read {
                                    address: 0x9000,
                                    ..
                                }
                            ))
                    };
                    assert!(
                        cpus[0]
                            .memory_accesses()
                            .iter()
                            .filter(observable)
                            .eq(cpus[1].memory_accesses().iter().filter(observable)),
                        "{name}: observable order"
                    );
                    assert_eq!(
                        cpus[1].memory_accesses(),
                        cpus[2].memory_accesses(),
                        "{name}: optimized versus hand complete trace"
                    );
                    let reads = |cpu: &Cpu| {
                        cpu.memory_accesses()
                            .iter()
                            .filter(|access| {
                                matches!(
                                    access,
                                    MemoryAccess::Read {
                                        address: 0x9000,
                                        ..
                                    }
                                )
                            })
                            .count()
                    };
                    assert_eq!(
                        reads(&cpus[0]) - reads(&cpus[1]),
                        if *name == "loop" {
                            removed * 3
                        } else {
                            *removed
                        },
                        "{name}: only approved reads removed"
                    );
                }
            }
        }
        eprintln!("{name}:262144 native cases, {bytes} bytes matches hand");
    }
    assert!(cycles[1] < cycles[0]);
    eprintln!("global retention original/optimized/hand cycles {cycles:?}");
}

const ROOTS: &[&str] = &[
    "globals_store",
    "globals_cast_read",
    "globals_cast_write",
    "globals_mixed",
    "globals_alias",
    "globals_volatile_alias",
    "globals_diamond",
    "globals_loop",
    "globals_readonly",
];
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
struct Native {
    cpu: Cpu,
    symbols: BTreeMap<String, u16>,
    widths: BTreeMap<String, Vec<usize>>,
    assembly: String,
    code: usize,
}
impl Native {
    fn new(program: &Program, enabled: bool) -> Self {
        let assembly = c99::backend::emit_with_options(
            program,
            EmitOptions {
                outline: false,
                register_allocation: enabled,
                ..Default::default()
            },
        )
        .unwrap();
        let dir = directory(if enabled { "on" } else { "off" });
        let binary = dir.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let end = field(&manifest, "bss_origin") + field(&manifest, "bss_bytes");
        let mut cpu = Cpu::new(&fs::read(&binary).unwrap(), origin as u16);
        cpu.allow_user_memory(0x200, end - 0x200).unwrap();
        cpu.memory[0x200..end].fill(0);
        let data = fs::read(binary.with_extension("data.bin")).unwrap();
        cpu.memory[0x200..0x200 + data.len()].copy_from_slice(&data);
        let symbols = labels(&binary.with_extension("lbl"));
        let widths = program
            .functions
            .iter()
            .map(|f| {
                (
                    f.name.clone(),
                    f.params
                        .iter()
                        .map(|&local| usize::from(f.locals[local].size))
                        .collect(),
                )
            })
            .collect();
        Self {
            cpu,
            symbols,
            widths,
            assembly,
            code: field(&manifest, "code_bytes"),
        }
    }
    fn call(&mut self, name: &str, args: &[u16]) -> u8 {
        assert_eq!(args.len(), self.widths[name].len());
        for (index, (&arg, &size)) in args.iter().zip(&self.widths[name]).enumerate() {
            let at = usize::from(self.symbols[&format!("{name}__arg{index}")]);
            self.cpu.memory[at..at + size].copy_from_slice(&arg.to_le_bytes()[..size]);
        }
        self.cpu.call(self.symbols[name], &[]).unwrap();
        self.cpu.memory[usize::from(self.symbols[&format!("{name}__result")])]
    }
}
fn host_outputs(source: &str) -> Vec<Vec<u8>> {
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|compiler| {
            Command::new(compiler)
                .arg("--version")
                .output()
                .is_ok_and(|out| {
                    out.status.success()
                        && !String::from_utf8_lossy(&out.stdout)
                            .to_lowercase()
                            .contains("clang")
                })
        })
        .expect("GNU GCC required alongside Clang");
    let dir = directory("host");
    let path = dir.join("globals.c");
    fs::write(&path, source).unwrap();
    ["clang", gcc]
        .into_iter()
        .map(|compiler| {
            let binary = dir.join(compiler);
            execute(
                Command::new(compiler)
                    .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
                    .arg(&path)
                    .arg("-o")
                    .arg(&binary),
            );
            execute(&mut Command::new(binary))
        })
        .collect()
}

#[test]
fn host_and_native_c_agree_on_ordinary_volatile_alias_loop_and_const_object_paths() {
    let program = c99::compile(
        SOURCE,
        &[],
        &ROOTS.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
        true,
    )
    .unwrap();
    let mut before = Native::new(&program, false);
    let mut after = Native::new(&program, true);
    assert!(after.assembly.contains("register-globals globals_store:"));
    assert!(!after.assembly.contains("cc8b:ordinary-global-"));
    for name in [
        "globals_cast_read",
        "globals_cast_write",
        "globals_mixed",
        "globals_volatile_alias",
    ] {
        assert!(
            !after
                .assembly
                .contains(&format!("register-globals {name}:")),
            "{name}: whole-function negative qualification"
        );
    }
    let mut expected = Vec::with_capacity(65_536 * ROOTS.len() * 6);
    for a in 0u16..256 {
        for b in 0u16..256 {
            for &name in ROOTS {
                let value = a as u8;
                let choose = (b & 1) as usize;
                let mut cells = [0xa5, b as u8, 0x5a, 0x99];
                let mut io = 0xb7;
                let result = match name {
                    "globals_store" | "globals_cast_read" | "globals_cast_write" => {
                        cells[0] = value;
                        value
                    }
                    "globals_mixed" => {
                        cells[0] = value;
                        io = value;
                        value
                    }
                    "globals_alias" | "globals_volatile_alias" => {
                        cells[0] = value;
                        cells[choose] = value ^ 0x81;
                        cells[0]
                    }
                    "globals_diamond" => {
                        cells[0] = if choose != 0 { value } else { value ^ 0x80 };
                        cells[0]
                    }
                    "globals_loop" => {
                        cells[0] = value.wrapping_add((b & 15) as u8);
                        cells[0]
                    }
                    "globals_readonly" => [3, 0x80, 0xff, 0][(b & 3) as usize],
                    _ => unreachable!(),
                };
                expected.push(result);
                expected.extend(cells);
                expected.push(io);
                let mut traces = Vec::new();
                for native in [&mut before, &mut after] {
                    let data = native.symbols["global_cells"];
                    let device = native.symbols["global_io"];
                    native.cpu.memory[usize::from(data)..usize::from(data) + 4]
                        .copy_from_slice(&[0xa5, b as u8, 0x5a, 0x99]);
                    native.cpu.memory[usize::from(device)] = 0xb7;
                    native.cpu.trace_user_memory(true);
                    let args = match name {
                        "globals_alias" | "globals_volatile_alias" => vec![a, data + choose as u16],
                        "globals_diamond" => vec![a, b],
                        "globals_loop" => vec![a, b & 15],
                        "globals_readonly" => vec![b],
                        _ => vec![a],
                    };
                    assert_eq!(native.call(name, &args), result, "{name}: {a},{b}");
                    assert_eq!(
                        &native.cpu.memory[usize::from(data)..usize::from(data) + 4],
                        &cells,
                        "{name}: global cells"
                    );
                    assert_eq!(native.cpu.memory[usize::from(device)], io);
                    // Preserve every write. Negative volatile paths additionally
                    // compare every read, including an unknown pointer aliasing cells.
                    let exact = matches!(
                        name,
                        "globals_cast_read"
                            | "globals_cast_write"
                            | "globals_mixed"
                            | "globals_volatile_alias"
                    );
                    traces.push(
                        native
                            .cpu
                            .memory_accesses()
                            .iter()
                            .filter_map(|access| {
                                let (address, value, write) = match *access {
                                    MemoryAccess::Read { address, value } => {
                                        (address, value, false)
                                    }
                                    MemoryAccess::Write { address, value } => {
                                        (address, value, true)
                                    }
                                };
                                if !write && !exact {
                                    return None;
                                }
                                if (data..data + 4).contains(&address) {
                                    Some((address - data, value, write))
                                } else if address == device {
                                    Some((4, value, write))
                                } else {
                                    None
                                }
                            })
                            .collect::<Vec<_>>(),
                    );
                    native.cpu.trace_user_memory(false);
                }
                assert_eq!(
                    traces[0], traces[1],
                    "{name}: observable access order {a},{b}"
                );
            }
        }
    }
    let source = format!(
        r#"{SOURCE}
#include <stdio.h>
static void emit(uint8_t result) {{
    uint8_t index;
    putchar(result);
    for(index=0u;index<4u;++index) putchar(global_cells[index]);
    putchar(global_io);
}}
static void reset(uint8_t b) {{
    global_cells[0]=0xa5u;global_cells[1]=b;global_cells[2]=0x5au;global_cells[3]=0x99u;global_io=0xb7u;
}}
int main(void) {{
    uint16_t a,b;
    for(a=0u;a<256u;++a) for(b=0u;b<256u;++b) {{
        reset((uint8_t)b);emit(globals_store((uint8_t)a));
        reset((uint8_t)b);emit(globals_cast_read((uint8_t)a));
        reset((uint8_t)b);emit(globals_cast_write((uint8_t)a));
        reset((uint8_t)b);emit(globals_mixed((uint8_t)a));
        reset((uint8_t)b);emit(globals_alias((uint8_t)a,&global_cells[b&1u]));
        reset((uint8_t)b);emit(globals_volatile_alias((uint8_t)a,&global_cells[b&1u]));
        reset((uint8_t)b);emit(globals_diamond((uint8_t)a,(uint8_t)b));
        reset((uint8_t)b);emit(globals_loop((uint8_t)a,(uint8_t)(b&15u)));
        reset((uint8_t)b);emit(globals_readonly((uint8_t)b));
    }}
    return 0;
}}
"#
    );
    for actual in host_outputs(&source) {
        assert_eq!(actual, expected);
    }
    eprintln!("C corpus CODE {} -> {}; 589824 source cases agree with GCC/Clang and both generated profiles",before.code,after.code);
}
