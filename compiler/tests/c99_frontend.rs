//! End-to-end C semantics: preprocess, parse, lower, optimize, assemble, and
//! execute native 6502 instructions. Expected results use independent Rust
//! arithmetic and observable C fields, never compiler IR evaluation or layout.
mod support;

use eightbit_c::c99;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::Cpu;

static NEXT: AtomicUsize = AtomicUsize::new(0);

#[test]
fn conditional_predicates_branch_directly_and_only_evaluate_the_selected_arm() {
    use c99::ir::Inst;

    let source = r#"
#include <stdint.h>
uint8_t classify(uint8_t select, uint8_t x) {
    if (select ? x < 73u : x >= 169u) return 9;
    return 2;
}
uint8_t effects(uint8_t select, uint8_t x) {
    volatile uint8_t n = 0;
    if (!(select++ ? (x && ++n) : (x || (n += 2)))) n += 4;
    return n + 8u * select;
}
"#;
    let program = c99::compile(source, &[], &["classify".into()], false).unwrap();
    let body = &program.functions[0].instructions;
    assert!(!body.iter().any(|inst| matches!(inst, Inst::Copy { .. })));
    for optimized in [false, true] {
        let mut native = Native::new(source, &["classify", "effects"], optimized);
        for select in [0, 1] {
            for x in 0..=255 {
                let yes = if select != 0 { x < 73 } else { x >= 169 };
                let result = native.call("classify", &[select, x]);
                assert_eq!(result, if yes { 9 } else { 2 });
                let n = match (select != 0, x != 0) {
                    (true, true) => 1,
                    (true, false) => 4,
                    (false, true) => 0,
                    (false, false) => 2,
                };
                assert_eq!(native.call("effects", &[select, x]), n + 8 * (select + 1));
            }
        }
    }
}

#[test]
fn literal_predicate_results_keep_their_type_and_evaluate_the_condition_once() {
    let source = r#"
#include <stdint.h>
uint8_t test(uint8_t x) { return x == 2u ? 1u : 0u; }
uint32_t wide(uint8_t x) { return (!x ? 1UL : 0UL) << 24; }
uint16_t effects(uint8_t x) {
    uint8_t n = 0;
    uint8_t y = (x && ++n) ? 1u : 0u;
    return (uint16_t)n * 256u + y;
}
uint8_t other(uint8_t x) { return x ? 1u : 0u; }
uint8_t different(uint8_t x) { return x == 2u ? 3u : 0u; }
"#;
    let program = c99::compile(source, &[], &["test".into()], false).unwrap();
    assert!(!program.functions[0]
        .instructions
        .iter()
        .any(|i| matches!(i, c99::ir::Inst::Branch { .. })));
    for optimized in [false, true] {
        let mut native = Native::new(
            source,
            &["test", "wide", "effects", "other", "different"],
            optimized,
        );
        for x in 0..=255 {
            assert_eq!(native.call("test", &[x]), u32::from(x == 2));
            assert_eq!(native.call("wide", &[x]), u32::from(x == 0) << 24);
            assert_eq!(native.call("effects", &[x]), 257 * u32::from(x != 0));
            assert_eq!(native.call("other", &[x]), u32::from(x != 0));
            assert_eq!(native.call("different", &[x]), 3 * u32::from(x == 2));
        }
    }
}

#[test]
fn embedded_members_use_one_full_width_offset_per_pointer_base() {
    use c99::ir::Inst;

    // The first arrow loads a volatile pointer. Only the fields following
    // the second arrow share a base. Their combined offset crosses a page.
    let source = |fields: &str, access: &str| {
        format!(
            r#"
#include <cc8b.h>
typedef struct {{ uint8_t skip[3], sample; }} cell_t;
typedef struct {{ {fields} }} record_t;
typedef struct {{ uint8_t flag; volatile record_t *target; }} link_t;
uint8_t entry(volatile link_t *p) {{ return p->target->{access}++; }}
"#
        )
    };
    let embedded = source("uint8_t pad[254]; cell_t cell;", "cell.sample");
    let flat = source("uint8_t pad[257], sample;", "sample");
    let lower = |s: &str| {
        c99::compile(s, &[], &["entry".into()], false)
            .unwrap()
            .functions
    };
    let functions = lower(&embedded);
    assert_eq!(functions, lower(&flat));
    let instructions = &functions[0].instructions;
    assert_eq!(
        instructions
            .iter()
            .filter(|i| matches!(i, Inst::Load { volatile: true, .. }))
            .count(),
        2
    );
    assert_eq!(
        instructions
            .iter()
            .filter(|i| matches!(i, Inst::Store { volatile: true, .. }))
            .count(),
        1
    );

    // The pointer straddles a page and adding 257 to its value carries
    // into the high byte. A truncated offset would touch $4300 instead.
    for optimized in [false, true] {
        let mut native = Native::new(&embedded, &["entry"], optimized);
        native.cpu.memory[0x41ff..=0x4200].copy_from_slice(&0x42ffu16.to_le_bytes());
        native.cpu.memory[0x4400] = 0x57;
        assert_eq!(native.call("entry", &[0x41fe]), 0x57);
        assert_eq!(native.cpu.memory[0x4400], 0x58);
        assert_eq!(native.cpu.memory[0x4300], 0);
    }
}

const QUALIFIED_MEMBERS: &str = r#"
#include <cc8b.h>
typedef struct { uint8_t low, high; uint8_t bits:3, spare:5; } member_inner_t;
typedef struct { member_inner_t inner; uint8_t grid[2][2]; uint8_t *pointer; } member_outer_t;
member_outer_t member_state;
volatile member_outer_t volatile_member_state;
uint16_t member_probe(uint8_t index) {
    volatile member_outer_t *p=&member_state;
    uint8_t a=p->inner.low;
    uint8_t b=p->inner.low;
    p->inner.high=a;
    p->grid[1][index]=b;
    a=p->grid[1][index];
    p->inner.bits=5u;
    b=p->inner.bits;
    return (uint16_t)((uint16_t)a | ((uint16_t)b<<8));
}
uint8_t member_dot(void) {
    uint8_t a=volatile_member_state.inner.low;
    uint8_t b=volatile_member_state.inner.low;
    volatile_member_state.grid[0][1]=(uint8_t)(a+b);
    return volatile_member_state.grid[0][1];
}
uint8_t member_pointer(volatile member_outer_t *p) { return *p->pointer; }
uint8_t pointer_object(member_outer_t * volatile p) { return p->inner.low; }
uint8_t member_conditional(uint8_t choose) {
    volatile member_outer_t *p=&member_state;
    return *(choose ? &p->inner.low : &p->inner.high);
}
uint8_t member_array_conditional(uint8_t choose) {
    volatile member_outer_t *p=&member_state;
    return (choose ? p->grid[0] : p->grid[1])[0];
}
typedef uint8_t member_row_t[2];
typedef struct { volatile member_row_t row; } member_row_holder_t;
member_row_holder_t member_rows;
uint8_t member_row(void) { return (uint8_t)(member_rows.row[0]+member_rows.row[0]); }
"#;

#[test]
fn member_lvalues_preserve_enclosing_qualifiers_through_aggregates_and_arrays() {
    use c99::ir::Inst;
    let roots = [
        "member_probe",
        "member_dot",
        "member_pointer",
        "pointer_object",
        "member_row",
        "member_conditional",
        "member_array_conditional",
    ]
    .map(str::to_owned);
    for optimized in [false, true] {
        let program = c99::compile(QUALIFIED_MEMBERS, &[], &roots, optimized).unwrap();
        for (name, loads, stores) in [
            ("member_probe", 5, 3),
            ("member_dot", 3, 1),
            ("member_pointer", 1, 0),
            ("pointer_object", 1, 0),
            ("member_row", 2, 0),
            ("member_conditional", 1, 0),
            ("member_array_conditional", 1, 0),
        ] {
            let function = program.functions.iter().find(|f| f.name == name).unwrap();
            assert_eq!(
                function
                    .instructions
                    .iter()
                    .filter(|i| matches!(i, Inst::Load { volatile: true, .. }))
                    .count(),
                loads,
                "{name}, optimized={optimized}"
            );
            assert_eq!(
                function
                    .instructions
                    .iter()
                    .filter(|i| matches!(i, Inst::Store { volatile: true, .. }))
                    .count(),
                stores,
                "{name}, optimized={optimized}"
            );
        }
        let array_cast = "#include <cc8b.h>\ntypedef struct {uint8_t low,high;} pair_t;pair_t input[6];uint8_t entry(uint8_t index){if(index>=6u)return 0xffu;return ((volatile pair_t *)input)[index].low;}";
        let program = c99::compile(array_cast, &[], &["entry".into()], optimized).unwrap();
        assert_eq!(
            program.functions[0]
                .instructions
                .iter()
                .filter(|i| matches!(i, Inst::Load { volatile: true, .. }))
                .count(),
            1
        );
    }
}

#[test]
fn const_members_reject_mutations_but_const_initialization_and_pointees_remain_valid() {
    let prefix = "#include <cc8b.h>\ntypedef struct {uint8_t byte;uint8_t bits:3;uint8_t values[2][2];uint8_t *pointer;} item_t;typedef struct {item_t item;} wrap_t;";
    for body in [
        "const item_t s={0};s.byte=1u;",
        "const item_t s={0};s.byte+=1u;",
        "const item_t s={0};++s.byte;",
        "const item_t s={0};s.byte--;",
        "const item_t s={0};s.bits=1u;",
        "const item_t s={0};s.values[1][1]=1u;",
        "const item_t s={0};*(&s.byte)=1u;",
        "const item_t s={0};*(1u?&s.byte:&s.byte)=1u;",
        "const item_t s={0};s.pointer=0;",
        "const wrap_t s={.item={.byte=0u}};s.item.byte=1u;",
        "item_t s={0};const item_t *p=&s;p->byte=1u;",
        "item_t s={0};const item_t *p=&s;p->values[0][1]=1u;",
        "typedef struct {const uint8_t byte;} has_const_t;has_const_t a={0},b={1};a=b;",
        "typedef uint8_t row_t[2];typedef struct{const row_t row;} has_const_t;has_const_t a={.row={0u,0u}};a.row[0]=1u;",
    ] {
        let source = format!("{prefix}\nvoid entry(void){{{body}}}");
        let error = c99::compile(&source, &[], &["entry".into()], false).unwrap_err();
        assert!(error.contains("const-qualified"), "{body}: {error}");
    }
    for body in [
        "const uint8_t n=3u;return n;",
        "const item_t s={.byte=3u,.values={{1u,2u},{3u,4u}}};return s.values[1][1];",
        "uint8_t n=3u;const item_t s={.pointer=&n};*s.pointer=4u;return n;",
        "typedef struct {const uint8_t *p;} pointed_t;uint8_t n=1u;pointed_t a={&n},b={&n};a=b;return *a.p;",
    ] {
        let source = format!("{prefix}\nuint8_t entry(void){{{body}}}");
        c99::compile(&source, &[], &["entry".into()], true).unwrap_or_else(|error|panic!("{body}: {error}"));
    }
}

#[test]
fn native_volatile_members_keep_every_read_write_and_bitfield_unit_in_order() {
    use support::MemoryAccess::{Read, Write};
    for optimized in [false, true] {
        let mut native = Native::new(
            QUALIFIED_MEMBERS,
            &["member_probe", "member_dot"],
            optimized,
        );
        let base = native.symbols["member_state"];
        let dot = native.symbols["volatile_member_state"];
        for value in 0..=255u8 {
            for index in 0..2u8 {
                native.cpu.memory[usize::from(base)..usize::from(base) + 9].fill(0xa8);
                native.cpu.memory[usize::from(base)] = value;
                native.cpu.trace_user_memory(true);
                assert_eq!(
                    native.call("member_probe", &[u32::from(index)]),
                    u32::from(value) | 0x500
                );
                let actual: Vec<_> = native
                    .cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|access| {
                        let address = match access {
                            Read { address, .. } | Write { address, .. } => *address,
                        };
                        (base..base + 9).contains(&address)
                    })
                    .collect();
                assert_eq!(
                    actual,
                    vec![
                        Read {
                            address: base,
                            value
                        },
                        Read {
                            address: base,
                            value
                        },
                        Write {
                            address: base + 1,
                            value
                        },
                        Write {
                            address: base + 5 + u16::from(index),
                            value
                        },
                        Read {
                            address: base + 5 + u16::from(index),
                            value
                        },
                        Read {
                            address: base + 2,
                            value: 0xa8
                        },
                        Write {
                            address: base + 2,
                            value: 0xad
                        },
                        Read {
                            address: base + 2,
                            value: 0xad
                        }
                    ],
                    "optimized={optimized}, value={value}, index={index}"
                );
            }
            native.cpu.memory[usize::from(dot)] = value;
            native.cpu.trace_user_memory(true);
            assert_eq!(
                native.call("member_dot", &[]),
                u32::from(value.wrapping_add(value))
            );
            let actual: Vec<_> = native
                .cpu
                .memory_accesses()
                .iter()
                .copied()
                .filter(|access| {
                    let address = match access {
                        Read { address, .. } | Write { address, .. } => *address,
                    };
                    (dot..dot + 9).contains(&address)
                })
                .collect();
            let sum = value.wrapping_add(value);
            assert_eq!(
                actual,
                vec![
                    Read {
                        address: dot,
                        value
                    },
                    Read {
                        address: dot,
                        value
                    },
                    Write {
                        address: dot + 4,
                        value: sum
                    },
                    Read {
                        address: dot + 4,
                        value: sum
                    }
                ]
            );
        }
    }
}

struct Abi {
    arguments: Vec<usize>,
    result: usize,
}

struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    abi: HashMap<String, Abi>,
    directory: PathBuf,
}

impl Native {
    fn new(source: &str, roots: &[&str], optimized: bool) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "c99-frontend-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("source.c"), source).unwrap();
        let roots = roots
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        let program = c99::compile(source, &[], &roots, optimized).unwrap_or_else(|error| {
            panic!("C compile: {error}; artifacts {}", directory.display())
        });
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
                            .map(|local| usize::from(function.locals[*local].size))
                            .collect(),
                        result: function.return_type.map_or(0, |ty| usize::from(ty.size)),
                    },
                )
            })
            .collect();
        let assembly = directory.join("program.s");
        let object = directory.join("program.o");
        let binary = directory.join("code.bin");
        let ram = directory.join("data.bin");
        let labels = directory.join("symbols.lbl");
        let config = directory.join("link.cfg");
        fs::write(&assembly, c99::backend::emit(&program).unwrap()).unwrap();
        fs::write(&config, format!(
            "MEMORY {{ ZP: start=$0040,size=$00B0,type=rw,file=\"\"; RAM: start=$2000,size=$4000,type=rw,file=\"{}\"; ROM: start=$8000,size=$7FFE,type=ro,file=%O; }}\nSEGMENTS {{ ZEROPAGE: load=ZP,type=zp; DATA: load=RAM,type=rw; BSS: load=RAM,type=bss; CODE: load=ROM,type=ro; RODATA: load=ROM,type=ro; }}\n", ram.display())).unwrap();
        tool("ca65", &[&assembly, Path::new("-o"), &object]);
        tool(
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
        let symbols = fs::read_to_string(&labels)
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
        let mut cpu = Cpu::new(&fs::read(&binary).unwrap(), 0x8000);
        cpu.allow_user_memory(0x2000, 0x4000).unwrap();
        // Test startup initializes DATA and clears BSS exactly once. Persistent
        // globals/static locals then survive every call in this fixture.
        cpu.memory[0x2000..0x6000].fill(0);
        let data = fs::read(&ram).unwrap();
        cpu.memory[0x2000..0x2000 + data.len()].copy_from_slice(&data);
        Self {
            cpu,
            symbols,
            abi,
            directory,
        }
    }

    fn call(&mut self, name: &str, arguments: &[u32]) -> u32 {
        let abi = &self.abi[name];
        assert_eq!(
            arguments.len(),
            abi.arguments.len(),
            "{name} argument count"
        );
        assert!(abi.result <= 4);
        for (index, (&argument, &width)) in arguments.iter().zip(&abi.arguments).enumerate() {
            assert!(width <= 4);
            let start = usize::from(self.symbols[&format!("{name}__arg{index}")]);
            self.cpu.memory[start..start + width].copy_from_slice(&argument.to_le_bytes()[..width]);
        }
        self.cpu
            .call(self.symbols[name], &[])
            .unwrap_or_else(|error| {
                panic!(
                    "{name}({arguments:?}): {error}; artifacts {}",
                    self.directory.display()
                )
            });
        if abi.result == 0 {
            return 0;
        }
        let start = usize::from(self.symbols[&format!("{name}__result")]);
        let mut bytes = [0; 4];
        bytes[..abi.result].copy_from_slice(&self.cpu.memory[start..start + abi.result]);
        u32::from_le_bytes(bytes)
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "Retained frontend/native artifacts: {}",
                self.directory.display()
            );
        } else {
            fs::remove_dir_all(&self.directory).unwrap();
        }
    }
}

fn tool(name: &str, arguments: &[&Path]) {
    let result = Command::new(name).args(arguments).output().unwrap();
    assert!(
        result.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn bitfields_normalize_boolean_truncate_assignments_and_preserve_rhs_neighbor_writes() {
    let source = r#"
#include <stdint.h>
#include <stdbool.h>
typedef struct { uint8_t left:3; bool active:1; uint8_t right:4; } Flags;
static Flags flags;
static uint8_t change_neighbor(uint8_t value) {
    flags.right = (uint8_t)(flags.right + 1);
    return value;
}

uint16_t inspect(uint8_t value) {
    flags.left = 5;
    flags.active = false;
    flags.right = 9;
    uint8_t normalized = (flags.active = value);
    uint8_t truncated = (flags.left = change_neighbor(value));
    return flags.left | ((uint16_t)flags.active << 3) |
           ((uint16_t)flags.right << 4) | ((uint16_t)normalized << 8) |
           ((uint16_t)truncated << 9);
}
uint16_t increment_field(uint8_t value) {
    flags.left = value;
    flags.right = 15;
    flags.active = true;
    uint8_t old = flags.left++;
    return old | ((uint16_t)flags.left << 4) | ((uint16_t)flags.right << 8) |
           ((uint16_t)flags.active << 12);
}
"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, &["inspect", "increment_field"], optimized);
        for value in 0..=255u32 {
            let normalized = u32::from(value != 0);
            let truncated = value & 7;
            let expected =
                truncated | (normalized << 3) | (10 << 4) | (normalized << 8) | (truncated << 9);
            assert_eq!(
                native.call("inspect", &[value]),
                expected,
                "value={value}, optimized={optimized}"
            );
            let expected = truncated | (((truncated + 1) & 7) << 4) | (15 << 8) | (1 << 12);
            assert_eq!(
                native.call("increment_field", &[value]),
                expected,
                "value={value}, optimized={optimized}"
            );
        }
    }
}

#[test]
fn multidimensional_globals_and_static_locals_keep_their_storage_and_initializers() {
    let source = r#"
#include <stdint.h>
uint16_t grid[2][3] = {{1,257,65535},{0x1234,0x8000,99}};
uint16_t access(uint8_t row, uint8_t column, uint16_t delta) {
    uint16_t old = grid[row][column]++;
    grid[row][column] += delta;
    return old ^ grid[row][column];
}
uint16_t table(uint8_t index) {
    static const uint16_t values[2][3] = {{7,256,0xffff},{0x8001,17,42}};
    return values[index / 3][index % 3];
}
uint16_t advance(uint16_t increment) {
    static uint16_t count = 65530;
    count += increment;
    return count;
}
uint16_t other(uint16_t increment) {
    static uint16_t count = 500;
    count += increment;
    return count;
}
"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, &["access", "table", "advance", "other"], optimized);
        let mut grid = [[1u16, 257, 65535], [0x1234, 0x8000, 99]];
        let table = [7u32, 256, 0xffff, 0x8001, 17, 42];
        let (mut count, mut other) = (65530u16, 500u16);
        for delta in [0u16, 1, 5, 255, 256, 32768, 65535] {
            count = count.wrapping_add(delta);
            other = other.wrapping_add(delta);
            assert_eq!(
                native.call("advance", &[u32::from(delta)]),
                u32::from(count)
            );
            assert_eq!(native.call("other", &[u32::from(delta)]), u32::from(other));
            for row in 0..2 {
                for column in 0..3 {
                    let old = grid[row][column];
                    grid[row][column] = old.wrapping_add(1).wrapping_add(delta);
                    assert_eq!(
                        native.call("access", &[row as u32, column as u32, u32::from(delta)]),
                        u32::from(old ^ grid[row][column])
                    );
                    assert_eq!(
                        native.call("table", &[(row * 3 + column) as u32]),
                        table[row * 3 + column]
                    );
                }
            }
        }
    }
}

#[test]
fn designated_fields_of_one_record_count_as_one_array_element() {
    let source = r#"
#include <stdint.h>
typedef struct { uint8_t x, y; } Pair;
static const Pair records[] = { [0].x = 17, [0].y = 23 };
uint16_t count(void) { return sizeof records / sizeof records[0]; }
uint8_t sum(void) { return records[0].x + records[0].y; }
"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, &["count", "sum"], optimized);
        assert_eq!(native.call("count", &[]), 1);
        assert_eq!(native.call("sum", &[]), 40);
    }
}

#[test]
fn inferred_bounds_follow_the_largest_index_and_resume_after_each_designator() {
    let source = r#"
#include <stdint.h>
static const uint8_t values[] = { [4] = 13, 17, [1] = 5, 7 };
uint16_t length(void) { return sizeof values; }
uint8_t read_at(uint8_t index) { return values[index]; }
uint8_t local(uint8_t x) {
    uint8_t buffer[] = { [2] = x, x + 1 };
    return sizeof buffer + buffer[0] + buffer[2] + buffer[3];
}
uint16_t literal(void) { return sizeof ((uint16_t[]){ [7] = 5 }); }
"#;
    for optimized in [false, true] {
        let mut native = Native::new(
            source,
            &["length", "read_at", "local", "literal"],
            optimized,
        );
        assert_eq!(native.call("length", &[]), 6);
        for (index, value) in [0, 5, 7, 0, 13, 17].into_iter().enumerate() {
            assert_eq!(native.call("read_at", &[index as u32]), value);
        }
        for x in 0..=255 {
            assert_eq!(native.call("local", &[x]), (5 + 2 * x) & 255);
        }
        assert_eq!(native.call("literal", &[]), 16);
    }
}

#[test]
fn positional_initializers_resume_inside_the_designated_record() {
    let source = r#"
#include <stdint.h>
typedef struct { uint8_t cell[2], tag; } Row;
static const Row rows[] = {
    [2].cell[0] = 3, 5, 7, {{11, 13}, 17},
    [1].cell[1] = 19, 23
};
uint16_t length(void) { return sizeof rows; }
uint8_t read_at(uint8_t i) {
    return i % 3 == 2 ? rows[i / 3].tag : rows[i / 3].cell[i % 3];
}
uint16_t local(uint8_t x) {
    uint8_t grid[][2] = { [3][0] = x, x + 1 };
    return 256u * sizeof grid + grid[3][1];
}
"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, &["length", "read_at", "local"], optimized);
        let bytes = [0, 0, 0, 0, 19, 23, 3, 5, 7, 11, 13, 17];
        assert_eq!(native.call("length", &[]), bytes.len() as u32);
        for (index, value) in bytes.into_iter().enumerate() {
            assert_eq!(native.call("read_at", &[index as u32]), value);
        }
        for x in [0, 127, 254, 255] {
            assert_eq!(native.call("local", &[x]), 8 * 256 + ((x + 1) & 255));
        }
    }
}

#[test]
fn continuation_crosses_aggregate_boundaries_and_skips_unnamed_bitfields() {
    let source = r#"
#include <stdint.h>
typedef struct { uint8_t x : 3, : 2, y : 3; } Flags;
typedef struct { uint8_t x, y; } Pair;
static const Flags bits[] = { [2].x = 1, 7 };
static const uint8_t grid[][2] = { [3][1] = 11, 22, 33 };
static const Pair records[] = { [3].y = 11, 22, 33 };
static const char names[][3] = { [1] = "AB", "CD" };
uint16_t bounds(void) {
    return 1000u * sizeof bits + 100u * sizeof grid + 10u * sizeof records + sizeof names;
}
uint16_t values(void) {
    return bits[2].x + 10u * bits[2].y + grid[4][1] + records[4].y + names[2][1];
}
uint16_t automatic(uint8_t x) {
    Pair p = { x, x + 1 };
    Pair a[] = { [1].y = 11, x, x + 2, p };
    return sizeof a * 256u + a[2].x + a[2].y + a[3].x + a[3].y;
}
"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, &["bounds", "values", "automatic"], optimized);
        assert_eq!(native.call("bounds", &[]), 4109);
        assert_eq!(native.call("values", &[]), 205);
        for x in [0, 1, 127, 254, 255] {
            assert_eq!(
                native.call("automatic", &[x]),
                8 * 256 + 2 * x + ((x + 1) & 255) + ((x + 2) & 255)
            );
        }
    }
}

#[test]
fn whole_records_and_strings_consume_one_element_each() {
    let source = r#"
#include <stdint.h>
typedef struct { uint8_t x, y; } Pair;
static const Pair first = { 1, 2 };
static const Pair more[] = { {3, 4}, {5, 6} };
static const uint16_t width = sizeof ((Pair[]){ first, more[0], more[1] });
static const char label[] = { "OK" };
uint16_t length(void) { return width * 256u + sizeof label; }
uint16_t local(uint8_t i) {
    char rows[][4] = { [1] = "A", {"BC"} };
    return sizeof rows * 256u + rows[i / 4][i % 4];
}
"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, &["length", "local"], optimized);
        assert_eq!(native.call("length", &[]), 6 * 256 + 3);
        for (i, &c) in b"\0\0\0\0A\0\0\0BC\0\0".iter().enumerate() {
            assert_eq!(native.call("local", &[i as u32]), 12 * 256 + u32::from(c));
        }
    }
}

#[test]
fn array_initializers_reject_overflow_and_respect_explicit_bounds() {
    for (declaration, message) in [
        ("uint8_t a[] = { [65535u] = 1 }", "array too large"),
        ("uint16_t a[] = { [32767u] = 1 }", "object exceeds"),
        ("uint8_t a[2] = { [1] = 1, 2 }", "excess array initializer"),
        ("uint8_t a[] = { .x = 1 }", "field designator"),
        ("uint8_t a = { [1] = 2 }", "designator in scalar"),
        (
            "struct S { struct S child[2]; } a[] = { 1 }",
            "incomplete struct member",
        ),
        (
            "uint8_t a[][2] = { [1][2] = 3 }",
            "excess array initializer",
        ),
        (
            "struct S { uint8_t x; } a[] = { [0][0] = 1 }",
            "index designator",
        ),
        (
            "struct S { uint8_t n, bytes[]; } a = { .bytes = { 1 } }",
            "excess array initializer",
        ),
    ] {
        let source = format!(
            "#include <stdint.h>\n{declaration};\nuint16_t entry(void) {{ return sizeof a; }}"
        );
        let err = c99::compile(&source, &[], &["entry".into()], false).unwrap_err();
        assert!(err.contains(message), "{declaration}: {err}");
    }
}

#[test]
fn string_pointer_conditionals_indexing_and_pointer_postincrement_follow_c_scaling() {
    let source = r#"
#include <stdint.h>
static const char *names[2] = {"RED", "TAN"};
uint16_t text(uint8_t choose, uint8_t index) {
    const char *p = choose ? names[1] : "RED";
    return (uint8_t)p[index] | ((uint16_t)sizeof("A" "BC") << 8);
}
uint16_t pointers(uint8_t offset) {
    uint16_t data[5] = {11,22,33,44,55};
    uint16_t *p = data + offset;
    uint16_t old = *p++;
    uint16_t value = (*p)++;
    return (old ^ value) + ((uint16_t)(p - data) << 8) + data[offset + 1];
}
"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, &["text", "pointers"], optimized);
        for choose in [0u32, 1, 2, 255] {
            for index in 0..=3 {
                let text = if choose == 0 { b"RED\0" } else { b"TAN\0" };
                assert_eq!(
                    native.call("text", &[choose, index]),
                    u32::from(text[index as usize]) | (4 << 8)
                );
            }
        }
        let data = [11u32, 22, 33, 44, 55];
        for offset in 0..4 {
            let expected = (data[offset] ^ data[offset + 1])
                + (((offset + 1) as u32) << 8)
                + data[offset + 1]
                + 1;
            assert_eq!(
                native.call("pointers", &[offset as u32]),
                expected,
                "offset={offset}, optimized={optimized}"
            );
        }
    }
}

#[test]
fn compound_initializers_aggregate_arguments_and_results_preserve_value_copies() {
    let source = r#"
#include <stdint.h>
#include <stdbool.h>
typedef struct { uint16_t x; uint8_t y; bool visible:1; } Pair;
static Pair make(uint16_t value) {
    return (Pair){.x=value, .y=(uint8_t)(value >> 8), .visible=value};
}
static Pair transform(Pair value, uint8_t delta) {
    value.x += delta;
    value.y ^= delta;
    return value;
}
uint32_t aggregate(uint16_t value, uint8_t delta) {
    Pair original = make(value);
    Pair changed = transform(original, delta);
    return (uint32_t)changed.x | ((uint32_t)changed.y << 16) |
           ((uint32_t)changed.visible << 24) | ((uint32_t)(original.x == value) << 25);
}
uint32_t nested(uint16_t value, uint8_t delta) {
    Pair zero = {.y=delta};
    Pair selected = delta ? transform(make(value),delta) : zero;
    return (uint32_t)selected.x | ((uint32_t)selected.y << 16) |
           ((uint32_t)selected.visible << 24) | ((uint32_t)(zero.x == 0 && !zero.visible) << 25);
}
"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, &["aggregate", "nested"], optimized);
        for value in [0u16, 1, 255, 256, 0x7fff, 0x8000, 65535] {
            for delta in [0u8, 1, 7, 128, 255] {
                let expected = u32::from(value.wrapping_add(u16::from(delta)))
                    | (u32::from((value >> 8) as u8 ^ delta) << 16)
                    | (u32::from(value != 0) << 24)
                    | (1 << 25);
                assert_eq!(
                    native.call("aggregate", &[u32::from(value), u32::from(delta)]),
                    expected,
                    "value={value}, delta={delta}, optimized={optimized}"
                );
                assert_eq!(
                    native.call("nested", &[u32::from(value), u32::from(delta)]),
                    if delta == 0 { 1 << 25 } else { expected }
                );
            }
        }
    }
}

#[test]
fn switch_fallthrough_break_and_continue_choose_the_right_enclosing_control_flow() {
    let source = r#"
#include <stdint.h>
uint16_t flow(uint8_t count) {
    uint16_t sum = 0;
    for (uint8_t i=0; i<count; ++i) {
        switch (i & 3) {
            case 0: sum += 1;
            case 1: sum += 3; break;
            case 2: continue;
            default: sum += 7;
        }
        if (i == 9) break;
        sum += 10;
    }
    uint8_t j=0;
    do {
        ++j;
        if (j == 2) continue;
        sum += j;
    } while (j < 4);
    return sum;
}
"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, &["flow"], optimized);
        for count in 0..=24 {
            let mut expected = 8;
            for i in 0..count {
                match i % 4 {
                    0 => expected += 4,
                    1 => expected += 3,
                    2 => continue,
                    _ => expected += 7,
                }
                if i == 9 {
                    break;
                }
                expected += 10;
            }
            assert_eq!(
                native.call("flow", &[count]),
                expected,
                "count={count}, optimized={optimized}"
            );
        }
    }
}

#[test]
fn signed_word_division_remainder_promotions_and_casts_execute_with_c_types() {
    let source = r#"
#include <stdint.h>
int16_t quotient(int16_t a, int16_t b) { return a / b; }
int16_t remainder(int16_t a, int16_t b) { return a % b; }
uint32_t extend(int8_t a) { return (uint32_t)(int32_t)a; }
uint16_t promoted(int8_t a, uint8_t b) { return (uint16_t)(a + b); }
uint8_t mixed(uint16_t a, int16_t b) { return a > b; }
uint8_t wider(int32_t a, uint16_t b) { return a > b; }
"#;
    for optimized in [false, true] {
        let mut native = Native::new(
            source,
            &[
                "quotient",
                "remainder",
                "extend",
                "promoted",
                "mixed",
                "wider",
            ],
            optimized,
        );
        let cases = [i16::MIN, -32767, -257, -256, -1, 0, 1, 255, 256, 32767];
        for a in cases {
            for b in cases {
                if b != 0 && !(a == i16::MIN && b == -1) {
                    assert_eq!(
                        native.call("quotient", &[a as u16 as u32, b as u16 as u32]),
                        (a / b) as u16 as u32
                    );
                    assert_eq!(
                        native.call("remainder", &[a as u16 as u32, b as u16 as u32]),
                        (a % b) as u16 as u32
                    );
                }
                assert_eq!(
                    native.call("mixed", &[a as u16 as u32, b as u16 as u32]),
                    u32::from((a as u16) > (b as u16))
                );
                assert_eq!(
                    native.call("wider", &[a as i32 as u32, b as u16 as u32]),
                    u32::from(i32::from(a) > i32::from(b as u16))
                );
            }
        }
        for a in i8::MIN..=i8::MAX {
            assert_eq!(native.call("extend", &[a as u8 as u32]), a as i32 as u32);
            for b in [0u8, 1, 127, 128, 255] {
                assert_eq!(
                    native.call("promoted", &[a as u8 as u32, u32::from(b)]),
                    (i16::from(a) + i16::from(b)) as u16 as u32
                );
            }
        }
    }
}

#[test]
fn standard_u32_clocks_totals_and_rng_keep_observable_full_width_semantics() {
    let source = r#"
#include <stdint.h>
static uint32_t clock;
static uint32_t total;
void seed(uint32_t ticks, uint32_t amount) { clock=ticks; total=amount; }
uint32_t tick(uint16_t elapsed, uint16_t amount) {
    clock += elapsed;
    total += amount;
    return clock ^ (total * UINT32_C(10));
}
uint32_t random(uint32_t value) {
    value ^= value << 13;
    value ^= value >> 17;
    value ^= value << 5;
    return value;
}
"#;
    let cases = [
        0u32,
        1,
        255,
        256,
        65535,
        65536,
        0x7fffffff,
        0x80000000,
        u32::MAX,
    ];
    for optimized in [false, true] {
        let mut native = Native::new(source, &["seed", "tick", "random"], optimized);
        for initial in cases {
            let (mut clock, mut total) = (initial, u32::MAX - initial);
            native.call("seed", &[clock, total]);
            for (elapsed, amount) in [(0u16, 0u16), (1, 1), (255, 256), (65535, 65535), (256, 255)]
            {
                clock = clock.wrapping_add(u32::from(elapsed));
                total = total.wrapping_add(u32::from(amount));
                assert_eq!(
                    native.call("tick", &[u32::from(elapsed), u32::from(amount)]),
                    clock ^ total.wrapping_mul(10)
                );
            }
            let mut expected = u64::from(initial);
            expected = (expected ^ (expected << 13)) & 0xffff_ffff;
            expected ^= expected >> 17;
            expected ^= expected << 5;
            assert_eq!(native.call("random", &[initial]), expected as u32);
        }
    }
}

#[test]
fn signed_bitfield_reads_and_assignment_values_extend_the_declared_field_width() {
    let source = r#"
#include <stdint.h>
typedef struct { int8_t small:3; uint8_t neighbor:5; } Bits;
int16_t read_field(int8_t value) {
    Bits bits = {.small=0, .neighbor=17};
    bits.small = value;
    return bits.small;
}
int16_t assignment_value(int8_t value) {
    Bits bits = {.small=0, .neighbor=17};
    int16_t assigned = (bits.small = value);
    return assigned;
}
"#;
    for optimized in [false, true] {
        let mut native = Native::new(source, &["read_field", "assignment_value"], optimized);
        // Every value is representable in the signed three-bit field, so this
        // checks sign extension without relying on out-of-range assignment.
        for value in -4i8..=3 {
            let expected = value as i16 as u16 as u32;
            assert_eq!(native.call("read_field", &[value as u8 as u32]), expected);
            assert_eq!(
                native.call("assignment_value", &[value as u8 as u32]),
                expected
            );
        }
    }
}

#[test]
fn constant_initializers_apply_the_same_promotions_and_conditional_types_as_runtime() {
    let source = r#"
#include <stdint.h>
static const uint16_t negated = -(int8_t)-128;
static const uint8_t selected = ((1 ? -1 : 0U) < 0);
uint16_t folded_negation(void) { return negated; }
uint8_t folded_conditional(void) { return selected; }
uint16_t runtime_negation(int8_t value) { return -value; }
uint8_t runtime_conditional(uint8_t choose) { return (choose ? -1 : 0U) < 0; }
"#;
    for optimized in [false, true] {
        let mut native = Native::new(
            source,
            &[
                "folded_negation",
                "folded_conditional",
                "runtime_negation",
                "runtime_conditional",
            ],
            optimized,
        );
        assert_eq!(native.call("folded_negation", &[]), 128);
        assert_eq!(native.call("runtime_negation", &[128]), 128);
        assert_eq!(native.call("folded_conditional", &[]), 0);
        assert_eq!(native.call("runtime_conditional", &[1]), 0);
    }
}
