//! Independent native checks for whole-program range facts and contracts.
//! The host and handwritten references do not use the compiler's evaluator.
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
        let mut assembly = c99::backend::emit(&program).unwrap();
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(extra);
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "c99-contracts-{}-{}",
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
            eprintln!("Retained contract artifacts: {}", self.directory.display());
        } else {
            fs::remove_dir_all(&self.directory).unwrap();
        }
    }
}
fn guard_count(program: &Program) -> usize {
    program
        .functions
        .iter()
        .flat_map(|f| &f.instructions)
        .filter(|inst| matches!(inst, Inst::Guard { .. } | Inst::Trap { .. }))
        .count()
}

#[test]
fn promoted_byte_division_and_remainder_match_independent_hand_code() {
    let mut costs = String::from("expression,variant,code_bytes,cycles,revision\n");
    for (operator, body, bytes, cycles, baseline_bytes, baseline_cycles) in [
        (
            "/",
            "lda measure__arg0\nlsr a\nlsr a\nlsr a\nsta measure__result\nrts\n",
            10,
            20,
            37,
            90,
        ),
        (
            "%",
            "lda measure__arg0\nand #7\nsta measure__result\nrts\n",
            9,
            16,
            25,
            36,
        ),
    ] {
        let source =
            format!("#include <stdint.h>\nuint8_t measure(uint8_t x) {{return x {operator} 8;}}\n");
        let hand = format!(".export hand\nhand:\n{body}.export hand_end\nhand_end:\n");
        let mut native = Native::program(compile(&source, true, false).unwrap(), &hand);
        let code_bytes = native.symbols["generated_end"] - native.symbols["measure"];
        assert_eq!(native.symbols["hand_end"] - native.symbols["hand"], bytes);
        assert_eq!(
            code_bytes, bytes,
            "promoted byte {operator}8 retains unnecessary high-byte work"
        );
        assert!(
            !native.assembly.contains("jsr __eb_div") && !native.assembly.contains("jsr __eb_sdiv")
        );
        for value in 0..=255 {
            let expected = if operator == "/" {
                value / 8
            } else {
                value % 8
            };
            assert_eq!(native.call("measure", &[value]), expected);
            assert_eq!(native.cpu.last_cycles(), cycles);
            assert_eq!(
                native.execute("hand", "measure", &[value]).unwrap(),
                expected
            );
            assert_eq!(native.cpu.last_cycles(), cycles);
        }
        costs.push_str(&format!(
            "uint8_t {operator}8,current,{code_bytes},{cycles},current\n"
        ));
        costs.push_str(&format!(
            "uint8_t {operator}8,handwritten,{bytes},{cycles},independent\n"
        ));
        // Measured with the saved f5d0e4d compiler before this range milestone.
        costs.push_str(&format!(
            "uint8_t {operator}8,baseline,{baseline_bytes},{baseline_cycles},f5d0e4d\n"
        ));
    }
    fs::write(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/c99-contract-costs.csv"),
        costs,
    )
    .unwrap();
}

#[test]
fn unsigned_promotions_and_signed_negative_inputs_keep_c_semantics() {
    let source = r#"
        #include <stdint.h>
        uint8_t quotient(uint8_t x) {return x / 8;}
        uint8_t remainder(uint8_t x) {return x % 8;}
        int16_t signed_q(int16_t x) {return x / 8;}
        int16_t signed_r(int16_t x) {return x % 8;}
        uint16_t average(uint8_t x,uint8_t y) {return (uint16_t)((x+y)>>1);}
    "#;
    for optimized in [false, true] {
        let mut native = Native::new(source, optimized, false);
        for bits in 0..=u16::MAX {
            let signed = bits as i16;
            assert_eq!(
                native.call("signed_q", &[u32::from(bits)]),
                (signed / 8) as u16 as u32
            );
            assert_eq!(
                native.call("signed_r", &[u32::from(bits)]),
                (signed % 8) as u16 as u32
            );
        }
        for value in 0..=255 {
            assert_eq!(native.call("quotient", &[value]), value / 8);
            assert_eq!(native.call("remainder", &[value]), value % 8);
            for other in 0..=255 {
                assert_eq!(
                    native.call("average", &[value, other]),
                    (value + other) >> 1
                );
            }
        }
    }
}

#[test]
fn type_branch_mask_and_clamp_bounds_discharge_proofs() {
    let source = r#"
        #include <stdint.h>
        uint8_t typed(uint8_t x) {
            __eightbit_prove(x >= 0 && x <= 255);
            return x / 8;
        }
        uint8_t masked(uint16_t x) {
            x = x & 255u;
            __eightbit_prove(x <= 255u);
            return x / 8;
        }
        uint8_t bounded(uint16_t x) {
            if (x < 64u) {
                __eightbit_prove(x <= 63u);
                return x / 8;
            }
            return 99;
        }
        uint8_t clamped(uint16_t x) {
            if (x > 255u) x = 255u;
            __eightbit_prove(x <= 255u);
            return x / 8;
        }
        int16_t signed_clamp(int16_t x) {
            if (x < 0) x=0;
            if (x > 255) x=255;
            __eightbit_prove(x >= 0 && x <= 255);
            return x / 8;
        }
    "#;
    let program = compile(source, true, true).unwrap();
    assert_eq!(
        guard_count(&program),
        0,
        "proved predicates need no native guards"
    );
    let mut native = Native::program(program, "");
    for bits in 0..=u16::MAX {
        let value = u32::from(bits);
        assert_eq!(native.call("masked", &[value]), (value & 255) / 8);
        assert_eq!(
            native.call("bounded", &[value]),
            if value < 64 { value / 8 } else { 99 }
        );
        assert_eq!(native.call("clamped", &[value]), value.min(255) / 8);
        assert_eq!(
            native.call("signed_clamp", &[value]),
            (bits as i16).clamp(0, 255) as u32 / 8
        );
        if value < 256 {
            assert_eq!(native.call("typed", &[value]), value / 8);
        }
    }
}

#[test]
fn masked_coordinates_prove_the_packed_bound_including_the_last_slot() {
    let source = r#"
#include <stdint.h>
uint16_t slot(uint8_t x, uint8_t y) {
    if (x >= 160u) return 0u;
    uint16_t row = (uint16_t)(x & 0xf8u) << 2;
    uint16_t index = row | (y & 31u);
    /*@ prove(index < 640u); @*/
    return index;
}
"#;
    let too_small = source.replace("640u", "639u");
    for optimize in [false, true] {
        for debug in [false, true] {
            let program = compile(source, optimize, debug).unwrap();
            assert_eq!(guard_count(&program), 0);
            let mut native = Native::program(program, "");
            for x in 0..=255 {
                for y in [0, 1, 30, 31, 32, 255] {
                    let expected = if x < 160 {
                        (x & 0xf8) * 4 + (y & 31)
                    } else {
                        0
                    };
                    assert_eq!(native.call("slot", &[x, y]), expected);
                }
            }
            let error = compile(&too_small, optimize, debug).unwrap_err();
            assert!(error.contains("prove"), "{error}");
        }
    }
}

#[test]
fn mutable_joins_loops_and_reassignments_do_not_keep_stale_facts() {
    let source = r#"
        #include <stdint.h>
        int16_t joined(int16_t x,uint8_t choose) {
            __eightbit_assume(x >= 0);
            if (choose) x=-9;
            return x/8;
        }
        uint8_t reassigned(uint16_t x) {
            __eightbit_assume(x < 16u);
            x += 256u;
            return (uint8_t)(x>>8);
        }
        int16_t looped(uint8_t count) {
            int16_t x=0;
            while (count) {x-=9;--count;}
            return x/8;
        }
        uint16_t unsigned_loop(uint8_t count) {
            uint16_t x=0;
            while (count) {x+=257u;--count;}
            return x>>8;
        }
    "#;
    for debug in [false, true] {
        let mut native = Native::new(source, true, debug);
        for value in [0, 1, 7, 8, 255, 256, 32767] {
            assert_eq!(native.call("joined", &[value, 0]), value / 8);
            assert_eq!(
                native.call("joined", &[value, 1]),
                u32::from((-1i16) as u16)
            );
        }
        for value in 0..16 {
            assert_eq!(native.call("reassigned", &[value]), 1);
        }
        for count in 0..=255 {
            assert_eq!(
                native.call("looped", &[count]),
                ((-9 * (count as i16)) / 8) as u16 as u32
            );
            assert_eq!(native.call("unsigned_loop", &[count]), (count * 257) >> 8);
        }
    }
}

#[test]
fn aliasing_stores_and_calls_invalidate_memory_ranges() {
    let source = r#"
        #include <stdint.h>
        int16_t changing;
        void change_global(void) {changing=-9;}
        void change_local(int16_t *p) {*p=-17;}
        int16_t alias_store(int16_t x) {
            __eightbit_assume(x >= 0);
            int16_t *p=&x;
            *p=-9;
            return x/8;
        }
        int16_t call_global(int16_t x) {
            changing=x;
            __eightbit_assume(changing >= 0);
            change_global();
            return changing/8;
        }
        int16_t call_local(int16_t x) {
            __eightbit_assume(x >= 0);
            change_local(&x);
            return x/8;
        }
        uint16_t alias_high(uint16_t x) {
            __eightbit_assume(x < 16u);
            uint16_t *p=&x;
            *p=256u;
            return x>>8;
        }
    "#;
    for debug in [false, true] {
        let mut native = Native::new(source, true, debug);
        for value in [0, 1, 7, 8, 255, 256, 32767] {
            assert_eq!(native.call("alias_store", &[value]), (-1i16) as u16 as u32);
            assert_eq!(native.call("call_global", &[value]), (-1i16) as u16 as u32);
            assert_eq!(native.call("call_local", &[value]), (-2i16) as u16 as u32);
        }
        for value in 0..16 {
            assert_eq!(native.call("alias_high", &[value]), 1);
        }
    }
}

#[test]
fn release_bounds_follow_live_values_without_retaining_dead_checks() {
    let source = r#"
        #include <stdint.h>
        uint8_t out[256];
        void place(uint16_t x, uint16_t y) {
            /*@ assume(x < 256u); @*/
            out[x] = 1;
            x = y;
            /*@ assert(x < 256u); @*/
            out[x] = 2;
        }
        uint8_t unused(uint16_t x) {
            /*@ assume(x < 256u); @*/
            return 3;
        }
    "#;
    let program = compile(source, true, false).unwrap();
    assert_eq!(guard_count(&program), 1);
    let code = |name| {
        &program
            .functions
            .iter()
            .find(|f| f.name == name)
            .unwrap()
            .instructions
    };
    assert!(code("place")
        .iter()
        .any(|inst| matches!(inst, Inst::Refine { lo: 0, hi: 255, .. })));
    assert!(code("unused")
        .iter()
        .all(|inst| matches!(inst, Inst::Const { .. } | Inst::Return(_))));
    let mut native = Native::program(program, "");
    for x in 0..=255 {
        native.call("place", &[x, 255 - x]);
        let start = usize::from(native.symbols["out"]);
        assert_eq!(native.cpu.memory[start + x as usize], 1);
        assert_eq!(native.cpu.memory[start + (255 - x) as usize], 2);
    }
    assert_eq!(native.trap("place", &[0, 256]), 2);
    assert_eq!(guard_count(&compile(source, true, true).unwrap()), 3);
}

#[test]
fn debug_assumptions_check_original_values_before_observable_writes() {
    let source = r#"
        #include <stdint.h>
        uint16_t observed;
        uint16_t checked(uint16_t x) {
            __eightbit_assume(x < 16u);
            __eightbit_prove(x < 16u);
            observed=x;
            return x+1u;
        }
        uint16_t changed_later(uint16_t x) {
            __eightbit_assume(x < 16u);
            x=0;
            observed=7;
            return x;
        }
    "#;
    let program = compile(source, true, true).unwrap();
    assert_eq!(
        guard_count(&program),
        2,
        "later refinements must not discharge their own assumption guards"
    );
    let mut native = Native::program(program, "");
    for function in ["checked", "changed_later"] {
        native.write_word("observed", 0xa55a);
        native.cpu.trace_user_memory(true);
        let site = native.trap(function, &[0x1234]);
        assert_eq!(site, if function == "checked" { 1 } else { 3 });
        assert_eq!(native.read_word("observed"), 0xa55a);
        let address = native.symbols["observed"];
        assert!(
            !native
                .cpu
                .memory_accesses()
                .iter()
                .any(|event| matches!(event,
            MemoryAccess::Write{address:written,..} if *written==address||*written==address+1)),
            "guard failure must precede externally visible writes"
        );
        native.cpu.trace_user_memory(false);
    }
    for value in 0..16 {
        assert_eq!(native.call("checked", &[value]), value + 1);
        assert_eq!(native.read_word("observed"), value as u16);
        assert_eq!(native.call("changed_later", &[value]), 0);
        assert_eq!(native.read_word("observed"), 7);
    }
    assert_eq!(guard_count(&compile(source, true, false).unwrap()), 0);
}

#[test]
fn raw_and_optimized_guards_preserve_full_width_truth_and_short_circuit_order() {
    let source = r#"
        #include <stdint.h>
        uint16_t observed;
        uint32_t wide(uint32_t x) {
            __eightbit_assert(x);
            observed=7;
            return x;
        }
        uint16_t divided(uint16_t x) {
            __eightbit_assert(x != 0 && 1234u / x > 2u);
            observed=9;
            return x;
        }
        uint8_t proven(uint8_t x) {
            __eightbit_prove(x <= 255);
            return x;
        }
        uint16_t checked(uint16_t x) {
            __eightbit_assume(x < 16u);
            __eightbit_prove(x < 16u);
            observed=11;
            return x;
        }
    "#;
    for optimized in [false, true] {
        for debug in [false, true] {
            let mut native = Native::new(source, optimized, debug);
            for value in [1, 0x100, 0x1_0000, 0x100_0000, 0x8000_0000, u32::MAX] {
                assert_eq!(native.call("wide", &[value]), value);
                assert_eq!(native.read_word("observed"), 7);
            }
            native.write_word("observed", 0xa55a);
            assert_eq!(native.trap("wide", &[0]), 1);
            assert_eq!(native.read_word("observed"), 0xa55a);
            assert_eq!(native.trap("divided", &[0]), 2);
            // The first failed clause traps before entering the divide
            // helper, whose word loop would require hundreds of cycles.
            assert!(native.cpu.last_cycles() < 100, "RHS ran after false LHS");
            assert_eq!(native.read_word("observed"), 0xa55a);
            assert_eq!(native.trap("divided", &[1000]), 2);
            assert_eq!(native.read_word("observed"), 0xa55a);
            for value in [1, 2, 17, 411] {
                assert_eq!(native.call("divided", &[value]), value);
                assert_eq!(native.read_word("observed"), 9);
            }
            for value in 0..=255 {
                assert_eq!(native.call("proven", &[value]), value);
                assert_eq!(native.call("checked", &[value & 15]), value & 15);
            }
            if debug {
                native.write_word("observed", 0xa55a);
                assert_eq!(native.trap("checked", &[0x100]), 4);
                assert_eq!(native.read_word("observed"), 0xa55a);
            }
        }
    }
}

#[test]
fn overlapping_and_unknown_alias_stores_kill_only_valid_memory_facts() {
    let source = r#"
        #include <stdint.h>
        struct Pair { uint16_t a,b; } pair;
        uint16_t partial(uint16_t x) {
            __eightbit_assume(x < 16u);
            ((uint8_t *)&x)[1]=1;
            return x>>8;
        }
        uint16_t uncertain(uint16_t x,uint8_t choose) {
            pair.a=x;
            pair.b=0;
            __eightbit_assume(pair.a < 16u);
            uint16_t *p=choose ? &pair.a : &pair.b;
            *p=256;
            return pair.a>>8;
        }
        uint16_t snapshot(uint16_t x) {
            uint16_t before=x;
            __eightbit_assume(before < 16u);
            x=256;
            return before+(x>>8);
        }
    "#;
    for optimized in [false, true] {
        for debug in [false, true] {
            let mut native = Native::new(source, optimized, debug);
            for value in 0..16 {
                assert_eq!(native.call("partial", &[value]), 1);
                assert_eq!(native.call("uncertain", &[value, 0]), 0);
                assert_eq!(native.call("uncertain", &[value, 1]), 1);
                assert_eq!(native.call("snapshot", &[value]), value + 1);
            }
        }
    }
}

#[test]
fn checked_leaf_specializes_only_calls_with_a_proven_condition() {
    let source = r#"
        #include <stdint.h>
        uint8_t cells[8];
        static void put(uint16_t index, uint8_t value) {
            /*@ assert(index < 8u); @*/
            cells[index] = value;
        }
        uint8_t last(uint8_t value) {
            put(7u, value);
            return cells[7];
        }
        uint8_t past(void) {
            put(8u, 9u);
            return 0;
        }
        uint8_t mixed(uint16_t i) {
            put(0u, 11u);
            put(i, 22u);
            put(1u, 33u);
            return cells[0];
        }
        static uint8_t advance(uint16_t i, uint8_t step) {
            /*@ assert(i < 8u); @*/
            i += step;
            /*@ assert(i < 8u); @*/
            return cells[i];
        }
        uint8_t next(uint8_t step) {
            return advance(6u, step);
        }
    "#;
    for debug in [false, true] {
        let program = compile(source, true, debug).unwrap();
        let calls = |name: &str| {
            program
                .functions
                .iter()
                .find(|f| f.name == name)
                .unwrap()
                .instructions
                .iter()
                .filter(|i| matches!(i, Inst::Call { function, .. } if function == "put"))
                .count()
        };
        assert_eq!(calls("last"), 0);
        assert_eq!(calls("mixed"), 1);
        assert_eq!(calls("past"), 1);
        let mut native = Native::program(program, "");
        for value in 0..=255 {
            assert_eq!(native.call("last", &[value]), value);
        }
        assert_eq!(native.call("mixed", &[0]), 22);
        assert_eq!(native.read_word("cells"), 0x2116);
        assert_eq!(native.call("mixed", &[7]), 11);
        assert_eq!(native.trap("past", &[]), 1);
        for index in [8, 255, 256, 65535] {
            native.write_word("cells", 0xabcd);
            assert_eq!(native.trap("mixed", &[index]), 1);
            assert_eq!(native.read_word("cells"), 0xab0b);
        }
        // A known entry value cannot discharge the check after a mutation.
        native.call("last", &[42]);
        assert_eq!(native.call("next", &[1]), 42);
        assert_eq!(native.trap("next", &[2]), 3);
    }
}

#[test]
fn separate_guards_keep_sites_and_assertions_remain_checked() {
    let source = r#"
        #include <stdint.h>
        uint16_t observed;
        uint16_t two(uint16_t x,uint16_t y) {
            __eightbit_assume(x < 16u && x != 3u);
            __eightbit_assume(y < 8u);
            observed=x+y;
            return observed;
        }
        uint16_t asserted(uint16_t x) {
            __eightbit_assert(x < 16u);
            observed=x;
            return x;
        }
        uint16_t always_fails(void) {
            __eightbit_assert(0);
            observed=42;
            return 0;
        }
    "#;
    let mut debug = Native::new(source, true, true);
    debug.write_word("observed", 0xbeef);
    assert_eq!(debug.trap("two", &[20, 0]), 1);
    assert_eq!(debug.trap("two", &[3, 0]), 1);
    assert_eq!(debug.trap("two", &[2, 9]), 2);
    assert_eq!(debug.read_word("observed"), 0xbeef);
    assert_eq!(debug.call("two", &[2, 7]), 9);
    for debug_contracts in [false, true] {
        let mut native = Native::new(source, true, debug_contracts);
        native.write_word("observed", 0xbeef);
        assert_eq!(native.trap("asserted", &[32]), 3);
        assert_eq!(native.trap("always_fails", &[]), 4);
        assert_eq!(native.read_word("observed"), 0xbeef);
        assert_eq!(native.call("asserted", &[15]), 15);
    }
}

#[test]
fn proofs_cannot_justify_themselves_and_unreachable_proofs_do_not_fail() {
    for predicate in ["0", "x < 16u"] {
        let source = format!("#include <stdint.h>\nuint16_t f(uint16_t x) {{__eightbit_prove({predicate});return x;}}");
        for debug in [false, true] {
            let error = compile(&source, true, debug).expect_err("unproved claim must diagnose");
            assert!(error.to_lowercase().contains("prov"), "{error}");
        }
    }
    let source = r#"
        #include <stdint.h>
        uint8_t f(uint8_t x) {
            if (x < 0) {__eightbit_prove(0);}
            if (0) {__eightbit_prove(0);}
            __eightbit_prove(sizeof(uint16_t)==2);
            return x;
        }
        uint8_t unused(void) {__eightbit_prove(0);return 0;}
    "#;
    let roots = vec!["f".into()];
    let program = c99::compile_with_options(source, &[], Some(&roots), true, true).unwrap();
    assert_eq!(guard_count(&program), 0);
    let mut native = Native::program(program, "");
    for value in 0..=255 {
        assert_eq!(native.call("f", &[value]), value);
    }
}

#[test]
fn predicates_reject_effects_and_volatile_observations() {
    for predicate in [
        "x++ < 16u",
        "++x < 16u",
        "(x=1u)",
        "helper(x) < 16u",
        "port < 16u",
        "*pointer < 16u",
        "table[x] < 16u",
    ] {
        let source = format!(
            r#"
            #include <stdint.h>
            volatile uint16_t port;
            uint16_t table[16];
            uint16_t helper(uint16_t x) {{return x;}}
            uint16_t f(uint16_t x,uint16_t *pointer) {{
                __eightbit_assume({predicate});
                return x;
            }}
        "#
        );
        let error =
            compile(&source, true, false).expect_err("effectful/indirect predicate accepted");
        assert!(!error.is_empty());
    }
}

#[test]
fn portable_header_and_comment_contracts_run_unchanged_on_hosts() {
    const SOURCE: &str = r#"
        #include <stdint.h>
        #include <eightbit_contracts.h>
        uint8_t portable(uint8_t x) {
            uint16_t selected=x;
            EIGHTBIT_PROVE(selected <= 255u);
            return selected/8;
        }
        uint8_t checked(uint16_t x) {
            EIGHTBIT_ASSUME(x < 16u);
            EIGHTBIT_PROVE(x < 16u);
            EIGHTBIT_ASSERT(x < 16u);
            return (uint8_t)(x+1u);
        }
        uint8_t annotated(uint16_t x) {
            /*@ assume(x < 16u); prove(x <= 15u); @*/
            return (uint8_t)(x+1u);
        }
    "#;
    let mut native = Native::new(SOURCE, true, true);
    let mut expected = Vec::new();
    for x in 0..=255 {
        expected.push(native.call("portable", &[x]) as u8);
        expected.push(native.call("checked", &[x & 15]) as u8);
        expected.push(native.call("annotated", &[x & 15]) as u8);
    }
    assert_eq!(native.trap("checked", &[99]), 2);
    assert_eq!(native.trap("annotated", &[99]), 5);
    let host_source = format!(
        r#"{SOURCE}
        #include <stdio.h>
        int main(void) {{
            for (uint16_t x=0;x<256;++x) {{
                putchar(portable((uint8_t)x));
                putchar(checked(x&15u));
                putchar(annotated(x&15u));
            }}
            return 0;
        }}
    "#
    );
    let source = native.directory.join("portable.c");
    fs::write(&source, host_source).unwrap();
    let include = Path::new(env!("CARGO_MANIFEST_DIR")).join("include");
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
        let binary = native.directory.join(format!("portable-{compiler}"));
        let build = Command::new(compiler)
            .args([
                "-std=c99",
                "-O2",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-pedantic",
            ])
            .arg("-I")
            .arg(&include)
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
        assert!(
            run.status.success(),
            "{compiler} rejected valid contract inputs"
        );
        assert_eq!(
            run.stdout, expected,
            "{compiler} and native portable contract source disagree"
        );
    }
}

#[test]
fn checked_local_profile_matches_handwritten_and_host_for_every_byte() {
    const SOURCE: &str = r#"
#include <stdint.h>
#include <eightbit_contracts.h>
uint16_t profile_offset(uint8_t input) {
    uint8_t profile = input & 127u;
    if (profile >= 21u) return 65535u;
    EIGHTBIT_PROVE(profile < 21u);
    return (uint16_t)profile * 6u;
}
"#;
    // Independent native reference: CMP and both ASLs leave carry clear on
    // the accepted 0..20 path, so ADC forms six times the profile directly.
    const HAND: &str = r#"
.export hand, hand_end
.proc hand
    lda profile_offset__arg0
    and #127
    cmp #21
    bcs reject
    asl a
    sta profile_offset__result
    asl a
    adc profile_offset__result
    sta profile_offset__result
    lda #0
    sta profile_offset__result+1
    rts
reject:
    lda #255
    sta profile_offset__result
    sta profile_offset__result+1
    rts
.endproc
hand_end:
"#;
    let mut expected = Vec::new();
    let mut costs = String::from("variant,code_bytes,min_cycles,max_cycles\n");
    for (name, optimized, debug) in [
        ("o0", false, false),
        ("o1", true, false),
        ("debug", true, true),
    ] {
        let program = compile(SOURCE, optimized, debug).unwrap();
        assert_eq!(
            guard_count(&program),
            0,
            "a proved check needs no runtime guard"
        );
        let mut native = Native::program(program, HAND);
        let bytes = native.symbols["generated_end"] - native.symbols["profile_offset"];
        let mut min = u64::MAX;
        let mut max = 0;
        let mut hand_min = u64::MAX;
        let mut hand_max = 0;
        assert_eq!(native.symbols["hand_end"] - native.symbols["hand"], 35);
        for input in 0..=255u32 {
            let profile = input & 127;
            let result = if profile < 21 { profile * 6 } else { 65535 };
            assert_eq!(
                native.call("profile_offset", &[input]),
                result,
                "{name}({input})"
            );
            min = min.min(native.cpu.last_cycles());
            max = max.max(native.cpu.last_cycles());
            assert_eq!(
                native.execute("hand", "profile_offset", &[input]).unwrap(),
                result
            );
            hand_min = hand_min.min(native.cpu.last_cycles());
            hand_max = hand_max.max(native.cpu.last_cycles());
            let entry = native.symbols["hand"];
            let penalty = u64::from((entry + 9) & 0xff00 != (entry + 26) & 0xff00);
            assert_eq!(
                native.cpu.last_cycles(),
                if profile < 21 { 38 } else { 27 + penalty }
            );
            if !optimized {
                expected.extend_from_slice(&(result as u16).to_le_bytes());
            }
        }
        costs += &format!("{name},{bytes},{min},{max}\n");
        costs += &format!("handwritten-{name},35,{hand_min},{hand_max}\n");
        if name == "o1" {
            let file = native.directory.join("checked-profile.c");
            fs::write(
                &file,
                format!(
                    r#"{SOURCE}
#include <stdio.h>
int main(void) {{
    for (uint16_t x=0; x<256; ++x) {{
        uint16_t result=profile_offset((uint8_t)x);
        putchar((uint8_t)result); putchar((uint8_t)(result >> 8));
    }}
    return 0;
}}
"#
                ),
            )
            .unwrap();
            for compiler in ["clang", "gcc-16", "gcc-15", "gcc-14", "gcc-13"] {
                if compiler != "clang" && Command::new(compiler).arg("--version").output().is_err()
                {
                    continue;
                }
                let binary = native.directory.join(compiler);
                let output = Command::new(compiler)
                    .args([
                        "-std=c99",
                        "-O2",
                        "-Wall",
                        "-Wextra",
                        "-Werror",
                        "-pedantic",
                        "-I",
                    ])
                    .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
                    .arg(&file)
                    .arg("-o")
                    .arg(&binary)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{compiler}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let output = Command::new(binary).output().unwrap();
                assert!(output.status.success());
                assert_eq!(output.stdout, expected, "{compiler} profile results");
            }
        }
    }
    fs::write(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/checked-local-range-costs.csv"),
        costs,
    )
    .unwrap();
}
