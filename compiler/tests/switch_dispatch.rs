//! Dense switch dispatch preserves captures, case-entry live values, and the
//! complete selector domain; compare host C and independent NMOS assembly.
mod support;
use eightbit_c::c99::{self, ir::*};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
fn directory(tag: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "target/switch-dispatch-{}-{}-{tag}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&directory).unwrap();
    directory
}
fn execute(command: &mut Command) -> Vec<u8> {
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{command:?}: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}
fn gcc() -> &'static str {
    ["gcc-16", "gcc-15", "gcc-14", "gcc"]
        .into_iter()
        .find(|cc| {
            Command::new(cc).arg("--version").output().is_ok_and(|r| {
                r.status.success() && !String::from_utf8_lossy(&r.stdout).contains("clang")
            })
        })
        .expect("GNU GCC required")
}
fn field(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|v| v.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    program: Program,
    code: usize,
    rodata: usize,
    bss: usize,
    rom: usize,
    assembly: String,
    directory: PathBuf,
}
impl Native {
    fn source(source: &str, optimized: bool, hand: &str) -> Self {
        let program = c99::compile(source, &[], &[], optimized).unwrap();
        Self::program(program, hand)
    }
    fn program(program: Program, hand: &str) -> Self {
        Self::program_with_options(program, hand, c99::backend::EmitOptions::default())
    }
    fn program_with_options(
        program: Program,
        hand: &str,
        options: c99::backend::EmitOptions,
    ) -> Self {
        let directory = directory("native");
        let mut assembly = c99::backend::emit_with_options(&program, options).unwrap();
        assembly.push_str("\n.segment \"CODE\"\n.export generated_end\ngenerated_end:\n");
        assembly.push_str(hand);
        let binary = directory.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let symbols: HashMap<_, _> = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let p: Vec<_> = line.split_whitespace().collect();
                (p.len() == 3 && p[0] == "al").then(|| {
                    (
                        p[2].trim_start_matches('.').to_owned(),
                        u16::from_str_radix(p[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        let mut cpu = Cpu::new(&fs::read(&binary).unwrap(), origin as u16);
        cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        cpu.memory[0x200..origin].fill(0);
        let initial = fs::read(directory.join("program.data.bin")).unwrap();
        cpu.memory[0x200..0x200 + initial.len()].copy_from_slice(&initial);
        let code = usize::from(symbols["generated_end"]) - origin;
        Self {
            cpu,
            symbols,
            program,
            code,
            rodata: field(&manifest, "rodata_bytes"),
            bss: field(&manifest, "bss_bytes"),
            rom: fs::metadata(&binary).unwrap().len() as usize,
            assembly,
            directory,
        }
    }
    fn call(&mut self, entry: &str, function: &str, args: &[u32]) -> u32 {
        let function_ir = self
            .program
            .functions
            .iter()
            .find(|f| f.name == function)
            .unwrap();
        assert_eq!(function_ir.params.len(), args.len());
        for (i, (&local, &value)) in function_ir.params.iter().zip(args).enumerate() {
            let address = usize::from(self.symbols[&format!("{function}__arg{i}")]);
            let size = usize::from(function_ir.locals[local].size);
            self.cpu.memory[address..address + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.symbols[entry], &[])
            .unwrap_or_else(|e| panic!("{entry}: {e}; {}", self.directory.display()));
        let size = function_ir.return_type.map_or(0, |t| usize::from(t.size));
        let address = usize::from(self.symbols[&format!("{function}__result")]);
        let mut result = [0u8; 4];
        result[..size].copy_from_slice(&self.cpu.memory[address..address + size]);
        u32::from_le_bytes(result)
    }
}
const SOURCE: &str = r#"
#include <stdint.h>
volatile uint8_t port;
uint8_t calls;
static uint8_t next(void){++calls;return port;}
uint16_t dense(uint8_t selector,uint16_t seed){
 uint16_t saved=(uint16_t)(seed^0x5a5au),result=0u;
 uint8_t i;
 switch(selector){
 case 0:result=(uint16_t)(saved+3u);break;
 case 1:result=(uint16_t)(saved-17u);break;
 case 2:result=(uint16_t)(saved^0xabcdu);
 case 3:result=(uint16_t)(result+saved);break;
 case 4:for(i=0;i<3u;++i)result=(uint16_t)(result+saved);break;
 case 5:result=(uint16_t)(saved>>3);break;
 case 6:case 7:result=(uint16_t)(saved|selector);break;
 case 8:result=(uint16_t)(saved&0x55aau);break;
 case 9:result=(uint16_t)(saved^0x3300u);break;
 case 10:result=(uint16_t)(saved-9u);break;
 case 11:result=(uint16_t)(saved+selector);break;
 default:result=seed;break;
 }
 return result;
}
uint16_t effect(uint16_t seed){
 uint16_t saved=(uint16_t)(seed^0x9a67u);
 switch(next()){
 case 0:return (uint16_t)(saved+1u);
 case 1:return (uint16_t)(saved+2u);
 case 2:return (uint16_t)(saved+3u);
 case 3:return (uint16_t)(saved+4u);
 case 4:return (uint16_t)(saved+5u);
 case 5:return (uint16_t)(saved+6u);
 case 6:return (uint16_t)(saved+7u);
 case 7:return (uint16_t)(saved+8u);
 default:return saved;
 }
}
uint16_t repeated(uint8_t selector,uint16_t seed){
 uint8_t i;uint16_t result=seed;
 for(i=0;i<4u;++i){
  switch((uint8_t)(selector+i)){
  case 0:result=(uint16_t)(result+3u);break;
  case 1:result=(uint16_t)(result^17u);break;
  case 2:result=(uint16_t)(result+31u);break;
  case 3:result=(uint16_t)(result^63u);break;
  case 4:result=(uint16_t)(result+127u);break;
  case 5:result=(uint16_t)(result^255u);break;
  case 6:result=(uint16_t)(result+511u);break;
  case 7:result=(uint16_t)(result^1023u);break;
  default:result=(uint16_t)(result+1u);break;
  }
 }
 return result;
}
"#;
fn expected_dense(selector: u8, seed: u16) -> u16 {
    let saved = seed ^ 0x5a5a;
    match selector {
        0 => saved.wrapping_add(3),
        1 => saved.wrapping_sub(17),
        2 => (saved ^ 0xabcd).wrapping_add(saved),
        3 => saved,
        4 => saved.wrapping_mul(3),
        5 => saved >> 3,
        6 | 7 => saved | u16::from(selector),
        8 => saved & 0x55aa,
        9 => saved ^ 0x3300,
        10 => saved.wrapping_sub(9),
        11 => saved.wrapping_add(u16::from(selector)),
        _ => seed,
    }
}
fn expected_repeated(selector: u8, seed: u16) -> u16 {
    let mut r = seed;
    for i in 0..4u8 {
        r = match selector.wrapping_add(i) {
            0 => r.wrapping_add(3),
            1 => r ^ 17,
            2 => r.wrapping_add(31),
            3 => r ^ 63,
            4 => r.wrapping_add(127),
            5 => r ^ 255,
            6 => r.wrapping_add(511),
            7 => r ^ 1023,
            _ => r.wrapping_add(1),
        };
    }
    r
}
#[test]
fn all_byte_selectors_keep_live_values_fallthrough_loops_and_one_volatile_capture() {
    for optimized in [false, true] {
        let (_, mut n) = switch_pair(SOURCE, optimized);
        // The twelve-way switch stays profitable even when register
        // allocation eliminates the selector reloads in the linear chain.
        let (_, dense) = n.assembly.split_once("__eb_fn_dense:\n").unwrap();
        let (dense, _) = dense.split_once("__eb_fn_effect:\n").unwrap();
        assert_eq!(dense.matches("jmp (__eb_dst)").count(), 1);
        assert!((1..=3).contains(&n.assembly.matches("jmp (__eb_dst)").count()));
        let port = usize::from(n.symbols["port"]);
        let calls = usize::from(n.symbols["calls"]);
        for selector in 0..=255u8 {
            for seed in [0u16, 1, 255, 256, 0x7fff, 0x8000, 0xabcd, 0xffff] {
                assert_eq!(
                    n.call("dense", "dense", &[u32::from(selector), u32::from(seed)]),
                    u32::from(expected_dense(selector, seed)),
                    "dense {selector} {seed} {optimized}"
                );
                assert_eq!(
                    n.call(
                        "repeated",
                        "repeated",
                        &[u32::from(selector), u32::from(seed)]
                    ),
                    u32::from(expected_repeated(selector, seed)),
                    "repeated {selector} {seed} {optimized}"
                );
                n.cpu.memory[port] = selector;
                n.cpu.memory[calls] = 255;
                n.cpu.trace_user_memory(true);
                let result = n.call("effect", "effect", &[u32::from(seed)]);
                assert_eq!(
                    result,
                    u32::from((seed ^ 0x9a67).wrapping_add(if selector < 8 {
                        u16::from(selector) + 1
                    } else {
                        0
                    }))
                );
                assert_eq!(n.cpu.memory[calls], 0);
                let reads:Vec<_>=n.cpu.memory_accesses().iter().copied().filter(|e|matches!(e,MemoryAccess::Read{address,..}if usize::from(*address)==port)).collect();
                assert_eq!(
                    reads,
                    vec![MemoryAccess::Read {
                        address: port as u16,
                        value: selector
                    }]
                );
                n.cpu.trace_user_memory(false);
            }
        }
    }
}
#[test]
fn independent_host_compilers_cover_the_same_full_domain() {
    let dir = directory("host");
    let path = dir.join("source.c");
    let driver = r#"
#include <stdio.h>
static void word(uint16_t value){putchar(value&255u);putchar(value>>8);}
int main(void){unsigned key,i;const uint16_t seeds[8]={0,1,255,256,0x7fff,0x8000,0xabcd,0xffff};
for(key=0;key<256u;++key){for(i=0;i<8u;++i){word(dense((uint8_t)key,seeds[i]));word(repeated((uint8_t)key,seeds[i]));port=(uint8_t)key;calls=255u;word(effect(seeds[i]));putchar(calls);}}
return ferror(stdout)!=0;}
"#;
    fs::write(&path, format!("{SOURCE}\n{driver}")).unwrap();
    let mut wanted = vec![];
    for key in 0..=255u8 {
        for seed in [0u16, 1, 255, 256, 0x7fff, 0x8000, 0xabcd, 0xffff] {
            wanted.extend(expected_dense(key, seed).to_le_bytes());
            wanted.extend(expected_repeated(key, seed).to_le_bytes());
            wanted.extend(
                (seed ^ 0x9a67)
                    .wrapping_add(if key < 8 { u16::from(key) + 1 } else { 0 })
                    .to_le_bytes(),
            );
            wanted.push(0);
        }
    }
    for cc in ["clang", gcc()] {
        for opt in ["-O0", "-O2"] {
            let exe = dir.join(format!("{cc}{opt}"));
            execute(
                Command::new(cc)
                    .args([
                        "-std=c99",
                        opt,
                        "-Wall",
                        "-Wextra",
                        "-Werror",
                        "-Wno-implicit-fallthrough",
                    ])
                    .arg(&path)
                    .arg("-o")
                    .arg(&exe),
            );
            assert_eq!(execute(&mut Command::new(exe)), wanted);
        }
    }
}
#[test]
fn signed_and_word_selectors_keep_full_width_fallbacks() {
    for signed in [false, true] {
        let ty = if signed { "int8_t" } else { "uint16_t" };
        let cases = (0..8)
            .map(|i| format!("case {i}:return {};", i * 7 + 3))
            .collect::<String>();
        let source=format!("#include <stdint.h>\nuint8_t choose({ty} key){{switch(key){{{cases}default:return 199;}}}}");
        for optimized in [false, true] {
            let mut n = Native::source(&source, optimized, "");
            assert!(!n.assembly.contains("jmp (__eb_dst)"));
            let count = if signed { 256 } else { 65536 };
            for key in 0..count {
                let expected = if key < 8 { key * 7 + 3 } else { 199 };
                assert_eq!(n.call("choose", "choose", &[key]), expected);
            }
        }
    }
}
fn byte_switch_source(count: u32) -> String {
    let cases = (0..count)
        .map(|i| format!("case {i}:return {};", i * 7 + 3))
        .collect::<String>();
    format!("#include <stdint.h>\nuint8_t choose(uint8_t key){{switch(key){{{cases}default:return 199;}}}}")
}

#[test]
fn a_folded_zero_case_can_appear_anywhere_in_the_dispatch() {
    for shift in [0, 1, 7] {
        let body = (0..16)
            .map(|i| (i + shift) % 16)
            .map(|value| format!("case {value}:return {};", value * 7 + 3))
            .collect::<String>();
        let source = format!("#include <stdint.h>\nuint8_t choose(uint8_t x){{switch(x){{{body}default:return 199;}}}}");
        let (linear, mut selected) = switch_pair(&source, true);
        assert!(selected.rom < linear.rom);
        assert_eq!(selected.assembly.matches("jmp (__eb_dst)").count(), 1);
        for key in 0..256 {
            let expected = if key < 16 { key * 7 + 3 } else { 199 };
            assert_eq!(selected.call("choose", "choose", &[key]), expected);
        }
    }
}

#[test]
fn shortened_eight_case_chain_beats_the_complete_table_by_one_byte() {
    // Short branches make eight cases fit in 90 bytes. The split dispatch
    // would take 75 bytes of instructions plus two eight-byte address tables.
    let (linear, mut selected) = switch_pair(&byte_switch_source(8), true);
    assert_eq!(linear.rom, 90);
    assert_eq!((selected.code, selected.rodata), (90, 0));
    assert!(!selected.assembly.contains("jmp (__eb_dst)"));
    for key in 0..256 {
        let expected = if key < 8 { key * 7 + 3 } else { 199 };
        assert_eq!(selected.call("choose", "choose", &[key]), expected);
    }
}

#[test]
fn split_table_matches_handwritten_same_abi_for_every_input() {
    // At nine cases the split dispatch first wins, 81 + 18 versus 100 bytes.
    let source = byte_switch_source(9);
    let mut hand=String::from("\n.export hand,hand_end\nhand:\n lda choose__arg0\n cmp #9\n bcs hand_default\nhand_valid:\n tax\n lda hand_low,x\n sta __eb_dst\n lda hand_high,x\n sta __eb_dst+1\n jmp (__eb_dst)\n");
    for i in 0..9 {
        hand.push_str(&format!(
            "hand_case{i}:\n lda #{}\n sta choose__result\n rts\n",
            i * 7 + 3
        ));
    }
    hand.push_str("hand_default:\n lda #199\n sta choose__result\n rts\nhand_end:\n.segment \"RODATA\"\nhand_low:\n");
    for i in 0..9 {
        hand.push_str(&format!(" .byte <hand_case{i}\n"));
    }
    hand.push_str("hand_high:\n");
    for i in 0..9 {
        hand.push_str(&format!(" .byte >hand_case{i}\n"));
    }
    let mut n = Native::source(&source, true, &hand);
    let generated = n.assembly.split_once("generated_end:").unwrap().0;
    assert!(generated.contains("jmp (__eb_dst)"));
    assert_eq!(n.code, 81);
    assert_eq!(n.rodata, 2 * 18); // generated and handwritten address tables
    assert_eq!(n.symbols["hand_end"] - n.symbols["hand"], 81);
    for key in 0..256 {
        let expected = if key < 9 { key * 7 + 3 } else { 199 };
        assert_eq!(n.call("choose", "choose", &[key]), expected);
        let cycles = n.cpu.last_cycles();
        assert_eq!(n.call("hand", "choose", &[key]), expected);
        assert_eq!(cycles, n.cpu.last_cycles());
        assert_eq!(cycles, if key < 9 { 41 } else { 21 });
    }
    println!(
        "Nine cases match handwritten dispatch in 81 B CODE + 18 B RODATA, 41 cycles in range and 21 for default. {}",
        n.directory.display()
    );
}

#[test]
fn high_offset_holes_and_complete_byte_tables_keep_defaults() {
    for constants in [
        vec![240u16, 241, 242, 243, 244, 245],
        vec![0, 2, 3, 4, 5, 6, 7, 9, 11, 13],
        (0..256).collect(),
    ] {
        let body = constants
            .iter()
            .map(|value| format!("case {value}:return {};", value ^ 0xa7))
            .collect::<String>();
        let source=format!("#include <stdint.h>\nuint16_t choose(uint8_t key){{switch(key){{{body}default:return 999;}}}}");
        for optimized in [false, true] {
            let (_, mut n) = switch_pair(&source, optimized);
            if constants.len() == 256 {
                assert_eq!(n.assembly.matches("jmp (__eb_dst)").count(), 1);
            }
            for value in 0..256u32 {
                assert_eq!(
                    n.call("choose", "choose", &[value]),
                    if constants.contains(&(value as u16)) {
                        value ^ 0xa7
                    } else {
                        999
                    }
                );
            }
        }
    }
}

fn captured_program(mutation: u8, cases: u32) -> Program {
    let mut f = Function {
        name: "captured".into(),
        params: vec![],
        return_type: Some(ValueType::BYTE),
        locals: vec![],
        values: vec![
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::WORD,
        ],
        instructions: vec![
            Inst::Address {
                dst: 0,
                address: Address::Global("input".into()),
            },
            Inst::Load {
                dst: 1,
                address: 0,
                volatile: false,
            },
            Inst::Cast {
                dst: 2,
                src: 1,
                boolean: false,
            },
            Inst::Const { dst: 3, value: 99 },
            Inst::Store {
                address: 0,
                src: 3,
                volatile: false,
            },
        ],
    };
    if mutation == 1 {
        f.instructions.push(Inst::Const { dst: 1, value: 17 });
    }
    if mutation == 2 {
        f.instructions.extend([
            Inst::Address {
                dst: 4,
                address: Address::Value(2),
            },
            Inst::Store {
                address: 4,
                src: 3,
                volatile: false,
            },
        ]);
    }
    let mut next = 5;
    for key in 0..cases {
        let constant = next;
        let condition = next + 1;
        next += 2;
        f.values.extend([
            ValueType::WORD,
            ValueType {
                size: 2,
                signed: true,
            },
        ]);
        f.instructions.extend([
            Inst::Const {
                dst: constant,
                value: key,
            },
            Inst::Binary {
                dst: condition,
                op: Binary::Eq,
                lhs: 2,
                rhs: constant,
            },
            Inst::Branch {
                condition,
                yes: 100 + key as usize,
                no: 200 + key as usize,
            },
            Inst::Label(200 + key as usize),
        ]);
    }
    f.instructions.push(Inst::Jump(300));
    for key in 0..cases {
        f.values.push(ValueType::BYTE);
        f.instructions.extend([
            Inst::Label(100 + key as usize),
            Inst::Const {
                dst: next,
                value: key * 7 + 3,
            },
            Inst::Return(Some(next)),
        ]);
        next += 1;
    }
    f.values.push(ValueType::BYTE);
    f.instructions.extend([
        Inst::Label(300),
        Inst::Const {
            dst: next,
            value: 199,
        },
        Inst::Return(Some(next)),
    ]);
    Program {
        objects: vec![Object {
            placement: Default::default(),
            name: "input".into(),
            data: vec![0],
            relocations: vec![],
            read_only: false,
            alignment: 1,
        }],
        functions: vec![f],
        roots: vec!["captured".into()],
    }
}
#[test]
fn a_promoted_snapshot_stays_captured_across_stores_and_mutable_ancestors() {
    for optimized in [false, true] {
        for mutation in 0..3 {
            let mut p = captured_program(mutation, 8);
            c99::verify::verify(&p).unwrap();
            if optimized {
                c99::opt::optimize(&mut p).unwrap();
            }
            let mut n = Native::program(p, "");
            assert!(
                !n.assembly.contains("jmp (__eb_dst)"),
                "capture across a store must retain the linear chain"
            );
            let input = usize::from(n.symbols["input"]);
            for key in 0..256u32 {
                n.cpu.memory[input] = key as u8;
                assert_eq!(
                    n.call("captured", "captured", &[]),
                    if mutation == 2 || key >= 8 {
                        199
                    } else {
                        key * 7 + 3
                    }
                );
                assert_eq!(n.cpu.memory[input], 99);
            }
        }
    }
}

#[test]
fn indirect_case_successors_preserve_private_temporaries_and_external_entries() {
    // A short chain can beat a table once its comparisons are optimized.
    // Keep that crossover and a dense chain that exercises indirect edges.
    for (cases, optimized) in [(8, false), (8, true), (24, false), (24, true)] {
        for external in [false, true] {
            let mut p = captured_program(0, cases);
            let f = &mut p.functions[0];
            // Keep the selector's capture prefix pure, so this fixture still
            // exercises indirect CFG edges rather than the safe fallback.
            f.instructions.remove(4);
            let address = f.values.len();
            let loaded = address + 1;
            let constant = address + 2;
            let live = address + 3;
            f.values.extend([
                ValueType::WORD,
                ValueType::BYTE,
                ValueType::BYTE,
                ValueType::BYTE,
            ]);
            f.instructions.splice(
                0..0,
                [
                    Inst::Address {
                        dst: address,
                        address: Address::Global("payload".into()),
                    },
                    Inst::Load {
                        dst: loaded,
                        address,
                        volatile: false,
                    },
                    Inst::Const {
                        dst: constant,
                        value: 0x5a,
                    },
                    Inst::Binary {
                        dst: live,
                        op: Binary::Xor,
                        lhs: loaded,
                        rhs: constant,
                    },
                ],
            );
            if external {
                f.instructions.splice(
                    8..8,
                    [
                        Inst::Branch {
                            condition: 3,
                            yes: 203,
                            no: 10,
                        },
                        Inst::Label(10),
                    ],
                );
            }
            let mut instructions = vec![];
            for inst in &f.instructions {
                if let Inst::Return(Some(value)) = inst {
                    let dst = f.values.len();
                    f.values.push(ValueType::BYTE);
                    instructions.push(Inst::Binary {
                        dst,
                        op: Binary::Xor,
                        lhs: *value,
                        rhs: live,
                    });
                    instructions.push(Inst::Return(Some(dst)));
                } else {
                    instructions.push(inst.clone());
                }
            }
            f.instructions = instructions;
            p.objects.push(Object {
                placement: Default::default(),
                name: "payload".into(),
                data: vec![0],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            });
            c99::verify::verify(&p).unwrap();
            if optimized {
                c99::opt::optimize(&mut p).unwrap();
            }
            let (_, mut n) = dispatch_pair(p);
            if external || cases == 24 {
                assert_eq!(n.assembly.contains("jmp (__eb_dst)"), !external);
            }
            if cases == 8 && optimized && !external {
                // The previous indirect version cost 110 code bytes plus
                // the two eight-byte halves of the address table.
                assert!(
                    n.rom < 126,
                    "lost the short comparison chain: {} bytes",
                    n.rom
                );
            }
            let input = usize::from(n.symbols["input"]);
            let payload = usize::from(n.symbols["payload"]);
            for key in 0..256u32 {
                for seed in [0u8, 1, 127, 128, 255] {
                    n.cpu.memory[input] = key as u8;
                    n.cpu.memory[payload] = seed;
                    let selected = if key < cases && (!external || key >= 4) {
                        key * 7 + 3
                    } else {
                        199
                    };
                    assert_eq!(
                        n.call("captured", "captured", &[]),
                        selected ^ u32::from(seed ^ 0x5a),
                        "key{key} seed{seed} cases{cases} external{external} optimized{optimized}"
                    );
                }
            }
        }
    }
}

fn switch_pair(source: &str, optimized: bool) -> (Native, Native) {
    let p = c99::compile(source, &[], &[], optimized).unwrap();
    dispatch_pair(p)
}

fn dispatch_pair(p: Program) -> (Native, Native) {
    let off = Native::program_with_options(
        p.clone(),
        "",
        c99::backend::EmitOptions {
            switch_tables: false,
            ..Default::default()
        },
    );
    let on = Native::program_with_options(p, "", c99::backend::EmitOptions::default());
    for n in [&off, &on] {
        // These fixtures contain neither initialized data nor alignment gaps.
        // The independently linked image must include both halves of every
        // split address table, even when its instructions alone look smaller.
        assert_eq!(n.rom, n.code + n.rodata);
    }
    assert!(on.rom <= off.rom, "ROM {} -> {}", off.rom, on.rom);
    assert!(on.bss <= off.bss, "BSS {} -> {}", off.bss, on.bss);
    (off, on)
}

#[test]
fn native_switch_selection_counts_split_tables_and_preserves_a_neighboring_chain() {
    // Put zero inside the chain. After folding, its branch has neither
    // the constant nor the equality instruction of the surrounding cases.
    let benefit = (16..32u16)
        .chain(0..16)
        .map(|key| format!("case {key}u:return {}u;", key.wrapping_mul(109) ^ 0xa55a))
        .collect::<String>();
    let pressure = (240..246u16)
        .map(|key| format!("case {key}u:return {}u;", key ^ 0xa7))
        .collect::<String>();
    let source = format!(
        "#include <stdint.h>\nuint16_t benefit(uint8_t key){{switch(key){{{benefit}default:return 777u;}}}}\nuint16_t pressure(uint8_t key){{switch(key){{{pressure}default:return 999u;}}}}"
    );
    for optimized in [false, true] {
        let (mut off, mut on) = switch_pair(&source, optimized);
        assert!(on.assembly.contains("jmp (__eb_dst)"));
        if optimized {
            let pressure_body = |n: &Native| {
                n.assembly
                    .split_once("__eb_fn_pressure:\n")
                    .unwrap()
                    .1
                    .split(".segment")
                    .next()
                    .unwrap()
                    .trim()
                    .to_owned()
            };
            assert_eq!(pressure_body(&on), pressure_body(&off));
            assert!(!pressure_body(&on).contains("jmp (__eb_dst)"));
            assert_eq!(on.rodata, 64, "only the profitable 32-case table remains");
        }
        for key in 0..256u32 {
            let benefit = if key < 32 { (key * 109) ^ 0xa55a } else { 777 };
            let pressure = if (240..246).contains(&key) {
                key ^ 0xa7
            } else {
                999
            };
            for n in [&mut off, &mut on] {
                assert_eq!(n.call("benefit", "benefit", &[key]), benefit);
                assert_eq!(n.call("pressure", "pressure", &[key]), pressure);
            }
        }
        println!(
            "6502 mixed switches optimized{optimized}: CODE {} -> {}, RODATA {} -> {}, total {} -> {}; {}",
            off.code, on.code, off.rodata, on.rodata, off.rom, on.rom, on.directory.display()
        );
    }
    let directory = directory("mixed-host");
    let path = directory.join("source.c");
    fs::write(&path, format!("{source}\n#include <stdio.h>\nstatic void word(uint16_t v){{putchar((uint8_t)v);putchar((uint8_t)(v>>8));}}\nint main(void){{uint16_t k;for(k=0u;k<256u;++k){{word(benefit((uint8_t)k));word(pressure((uint8_t)k));}}return ferror(stdout)!=0;}}\n")).unwrap();
    let wanted: Vec<_> = (0..256u16)
        .flat_map(|key| {
            let a = if key < 32 { (key * 109) ^ 0xa55a } else { 777 };
            let b = if (240..246).contains(&key) {
                key ^ 0xa7
            } else {
                999
            };
            a.to_le_bytes().into_iter().chain(b.to_le_bytes())
        })
        .collect();
    for cc in ["clang", gcc()] {
        for optimization in ["-O0", "-O2"] {
            let exe = directory.join(format!("{cc}{optimization}"));
            execute(
                Command::new(cc)
                    .args(["-std=c99", optimization, "-Wall", "-Wextra", "-Werror"])
                    .arg(&path)
                    .arg("-o")
                    .arg(&exe),
            );
            assert_eq!(execute(&mut Command::new(exe)), wanted);
        }
    }
}

/// Re-enter the comparison chain after changing the selector's original
/// memory location. Its earlier captured value must remain stable. The label,
/// repeated flag read, and back edge require the conservative linear fallback
/// rather than treating the original load as a fresh dispatch-time read.
fn loop_capture_program() -> Program {
    let mut p = captured_program(0, 8);
    let f = &mut p.functions[0];
    let flag_address = f.values.len();
    let flag = flag_address + 1;
    let one = flag_address + 2;
    f.values
        .extend([ValueType::WORD, ValueType::BYTE, ValueType::BYTE]);
    let chain = f.instructions[5..].to_vec();
    f.instructions = vec![
        Inst::Address {
            dst: 0,
            address: Address::Global("input".into()),
        },
        Inst::Address {
            dst: flag_address,
            address: Address::Global("flag".into()),
        },
        Inst::Const { dst: one, value: 1 },
        Inst::Load {
            dst: 1,
            address: 0,
            volatile: false,
        },
        Inst::Cast {
            dst: 2,
            src: 1,
            boolean: false,
        },
        Inst::Label(400),
        Inst::Load {
            dst: flag,
            address: flag_address,
            volatile: false,
        },
    ];
    for inst in chain {
        let repeat_case = matches!(inst, Inst::Label(107));
        f.instructions.push(inst);
        if repeat_case {
            f.instructions.extend([
                Inst::Branch {
                    condition: flag,
                    yes: 404,
                    no: 403,
                },
                Inst::Label(403),
                Inst::Store {
                    address: 0,
                    src: one,
                    volatile: false,
                },
                Inst::Store {
                    address: flag_address,
                    src: one,
                    volatile: false,
                },
                Inst::Jump(400),
                Inst::Label(404),
            ]);
        }
    }
    p.objects.push(Object {
        placement: Default::default(),
        name: "flag".into(),
        data: vec![0],
        relocations: vec![],
        read_only: false,
        alignment: 1,
    });
    p
}

#[test]
fn a_loop_keeps_its_captured_selector_when_the_source_memory_changes() {
    for optimized in [false, true] {
        let mut p = loop_capture_program();
        c99::verify::verify(&p).unwrap();
        if optimized {
            c99::opt::optimize(&mut p).unwrap();
        }
        for tables in [false, true] {
            let mut n = Native::program_with_options(
                p.clone(),
                "",
                c99::backend::EmitOptions {
                    switch_tables: tables,
                    ..Default::default()
                },
            );
            assert!(!n.assembly.contains("jmp (__eb_dst)"));
            let input = usize::from(n.symbols["input"]);
            let flag = usize::from(n.symbols["flag"]);
            for key in 0..=255u8 {
                n.cpu.memory[input] = key;
                n.cpu.memory[flag] = 0;
                let expected = if key < 8 { u32::from(key) * 7 + 3 } else { 199 };
                assert_eq!(
                    n.call("captured", "captured", &[]),
                    expected,
                    "key{key} tables{tables} optimized{optimized}; {}",
                    n.directory.display()
                );
                assert_eq!(n.cpu.memory[input], if key == 7 { 1 } else { key });
                assert_eq!(n.cpu.memory[flag], u8::from(key == 7));
            }
        }
    }
}

#[test]
fn initializing_a_separate_local_keeps_a_profitable_captured_switch() {
    let cases = (0..16u16)
        .map(|key| format!("case {key}u:result={}u;break;", (key * 109) ^ 0x985a))
        .collect::<String>();
    let source=format!("#include <stdint.h>\nuint8_t input;\nuint16_t choose(void){{uint8_t saved=input;uint16_t result;switch(saved){{{cases}default:result=777u;break;}}input=99u;return (uint16_t)(result+saved);}}");
    let wanted: Vec<_> = (0..256u16)
        .flat_map(|key| {
            let base = if key < 16 { (key * 109) ^ 0x985a } else { 777 };
            base.wrapping_add(key).to_le_bytes().into_iter().chain([99])
        })
        .collect();
    for optimized in [false, true] {
        let (mut off, mut on) = switch_pair(&source, optimized);
        assert_eq!(
            on.assembly.matches("jmp (__eb_dst)").count(),
            1,
            "a bounded local initialization should preserve dispatch"
        );
        for n in [&mut off, &mut on] {
            let input = usize::from(n.symbols["input"]);
            let mut actual = vec![];
            for key in 0..=255u8 {
                n.cpu.memory[input] = key;
                actual.extend((n.call("choose", "choose", &[]) as u16).to_le_bytes());
                actual.push(n.cpu.memory[input]);
            }
            assert_eq!(actual, wanted);
        }
    }
    let directory = directory("local-capture-host");
    let path = directory.join("source.c");
    fs::write(&path,format!("{source}\n#include <stdio.h>\nint main(void){{uint16_t k;for(k=0u;k<256u;++k){{uint16_t v;input=(uint8_t)k;v=choose();putchar((uint8_t)v);putchar((uint8_t)(v>>8));putchar(input);}}return ferror(stdout)!=0;}}\n")).unwrap();
    for cc in ["clang", gcc()] {
        for optimization in ["-O0", "-O2"] {
            let exe = directory.join(format!("{cc}{optimization}"));
            execute(
                Command::new(cc)
                    .args(["-std=c99", optimization, "-Wall", "-Wextra", "-Werror"])
                    .arg(&path)
                    .arg("-o")
                    .arg(&exe),
            );
            assert_eq!(execute(&mut Command::new(exe)), wanted);
        }
    }
}
