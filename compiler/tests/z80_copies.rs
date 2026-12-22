//! Exact machine-code copies against C compilers and a handwritten LDIR.
//! Negative cases deliberately keep byte wrapping, overlap and volatile order.
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99, z80};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
use z80_support::{Access, Cpu};
static NEXT: AtomicUsize = AtomicUsize::new(0);
fn directory() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "z80-copies-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir_all(&p).unwrap();
    p
}
fn field(s: &str, key: &str) -> usize {
    s.lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix(&format!("\"{key}\": "))
                .map(|v| v.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    labels: BTreeMap<String, u16>,
    code: usize,
    asm: String,
    dir: PathBuf,
}
impl Native {
    fn new(source: &str, roots: &[&str], optimize: bool, copies: bool) -> Self {
        let roots = roots.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let p = c99::compile(source, &[], &roots, optimize).unwrap();
        Self::program(&p, copies)
    }
    fn program(p: &c99::ir::Program, copies: bool) -> Self {
        let asm = z80::backend::emit_with_options(
            p,
            z80::backend::EmitOptions {
                copy_coalescing: copies,
                ..Default::default()
            },
        )
        .unwrap();
        let dir = directory();
        let bin = dir.join("copy.bin");
        z80::link::build(&asm, &bin, &p.roots).unwrap();
        let manifest = fs::read_to_string(bin.with_extension("json")).unwrap();
        let mut cpu = Cpu::new(
            &fs::read(&bin).unwrap(),
            field(&manifest, "rom_origin") as u16,
        );
        let start = field(&manifest, "ram_origin");
        let size = field(&manifest, "ram_bytes");
        cpu.allow_memory(start as u16, size);
        cpu.memory[start..start + size].fill(0);
        let data = fs::read(bin.with_extension("data.bin")).unwrap();
        let at = field(&manifest, "data_origin");
        cpu.memory[at..at + data.len()].copy_from_slice(&data);
        let labels = fs::read_to_string(bin.with_extension("lbl"))
            .unwrap()
            .lines()
            .map(|l| {
                let w = l.split_whitespace().collect::<Vec<_>>();
                (
                    w[2].trim_start_matches('.').to_owned(),
                    u16::from_str_radix(w[1], 16).unwrap(),
                )
            })
            .collect();
        Self {
            cpu,
            labels,
            code: field(&manifest, "code_bytes"),
            asm,
            dir,
        }
    }
    fn call(&mut self, name: &str, args: &[u8]) {
        for (n, &v) in args.iter().enumerate() {
            let a = self.labels[&format!("{name}__arg{n}")];
            self.cpu.memory[a as usize] = v;
        }
        self.cpu
            .call(self.labels[name])
            .unwrap_or_else(|e| panic!("{name}{args:?}: {e}, {}", self.dir.display()));
    }
    fn bytes(&self, name: &str, size: usize) -> &[u8] {
        let a = self.labels[name] as usize;
        &self.cpu.memory[a..a + size]
    }
    fn fill(&mut self, name: &str, size: usize, value: u8) {
        let a = self.labels[name] as usize;
        self.cpu.memory[a..a + size].fill(value);
    }
    fn hand(&mut self, table: &str, output: &str) {
        let asm = format!("org 57344\nld a,({})\nand 248\nld l,a\nld h,0\nld de,{}\nadd hl,de\nld de,{}\nld bc,8\nldir\nret\n", self.labels["run__arg0"], self.labels[table], self.labels[output]);
        let source = self.dir.join("hand.asm");
        let bin = self.dir.join("hand.bin");
        fs::write(&source, asm).unwrap();
        let result = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
            .arg("--bin")
            .arg(source)
            .arg(&bin)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        self.cpu.add_code(&fs::read(bin).unwrap(), 57344);
    }
}
#[test]
fn word_count_fill_preserves_order_without_reading_the_destination() {
    let source = r#"
#include <stdint.h>
void paint(uint8_t *dst, uint16_t count, uint8_t tile) {
    while (count) {
        *dst++ = tile;
        --count;
    }
}
"#;
    let mut native = Native::new(source, &["paint"], true, true);
    let start = 0x40fdu16;
    native.cpu.allow_memory(start, 0x8001);
    native.cpu.trace(start - 1, 0x8003);
    let pointer = usize::from(native.labels["paint__arg0"]);
    let length = usize::from(native.labels["paint__arg1"]);
    for count in [0u16, 1, 2, 255, 256, 257, 511, 512, 513, 0x8001] {
        native.cpu.memory[pointer..pointer + 2].copy_from_slice(&start.to_le_bytes());
        native.cpu.memory[length..length + 2].copy_from_slice(&count.to_le_bytes());
        native.cpu.memory[usize::from(native.labels["paint__arg2"])] = 0x6b;
        native.call("paint", &[]);
        assert_eq!(native.cpu.accesses.len(), usize::from(count));
        for (offset, access) in (0..count).zip(&native.cpu.accesses) {
            assert_eq!(
                *access,
                Access::Write {
                    address: start + offset,
                    value: 0x6b,
                }
            );
        }
        if count >= 256 {
            assert!(native.cpu.cycles < 28 * u64::from(count));
        }
    }
}

fn table(qualifier: &str) -> String {
    format!(
        "#include <stdint.h>\n{qualifier} uint8_t table[256]={{ {} }};\nuint8_t output[32];\n",
        (0..256u32)
            .map(|v| ((v * 73 + 29) & 255).to_string())
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn neighbor_parameter_program() -> c99::ir::Program {
    use c99::ir::*;
    let source = format!(
        "{}static void copy(uint8_t base){{ {} }}\nvoid run(void){{copy(0u);}}\n",
        table("const").replace("<stdint.h>", "<cc8b.h>"),
        assignments("output", "base", "table")
    );
    let mut p = c99::compile(&source, &[], &["run".into()], true).unwrap();
    let function = p.functions.iter_mut().find(|f| f.name == "copy").unwrap();
    for parameter in &mut function.params {
        *parameter += 1;
    }
    for instruction in &mut function.instructions {
        if let Inst::Address {
            address: Address::Local(local),
            ..
        } = instruction
        {
            *local += 1;
        }
    }
    function.locals.insert(
        0,
        Local {
            name: "neighbor".into(),
            size: 1,
            alignment: 1,
            volatile: false,
        },
    );
    let pointer = function.values.len();
    let value = pointer + 1;
    function.values.extend([ValueType::WORD, ValueType::WORD]);
    function.instructions.splice(
        0..0,
        [
            Inst::Address {
                dst: pointer,
                address: Address::Local(0),
            },
            Inst::Const {
                dst: value,
                value: 0xff00,
            },
            // The explicit 16-bit store crosses the local boundary and changes
            // the neighboring byte parameter from its caller-provided 0 to 255.
            Inst::Store {
                address: pointer,
                src: value,
                volatile: false,
            },
        ],
    );
    p
}
fn assert_neighbor_parameter_copy(p: &c99::ir::Program) {
    let mut old = Native::program(p, false);
    let mut new = Native::program(p, true);
    old.call("run", &[]);
    new.call("run", &[]);
    let expected: Vec<_> = (0..8u8)
        .map(|n| 255u8.wrapping_add(n).wrapping_mul(73).wrapping_add(29))
        .collect();
    assert_eq!(old.bytes("output", 8), expected);
    assert_eq!(
        new.bytes("output", 8),
        expected,
        "copy facts ignored the adjacent parameter write: {}",
        new.dir.display()
    );
}

#[test]
fn overwide_neighbor_write_invalidates_private_parameter_copy_facts() {
    assert_neighbor_parameter_copy(&neighbor_parameter_program());
}

#[test]
fn published_neighbor_pointer_or_call_invalidates_private_parameter_copy_facts() {
    use c99::ir::*;
    for global in [false, true] {
        let mut p = neighbor_parameter_program();
        let function = p.functions.iter_mut().find(|f| f.name == "copy").unwrap();
        let pointer = match function.instructions[0] {
            Inst::Address { dst, .. } => dst,
            _ => unreachable!(),
        };
        let mut publish = Vec::new();
        if global {
            let address = function.values.len();
            function.values.push(ValueType::WORD);
            publish.extend([
                Inst::Address {
                    dst: address,
                    address: Address::Global("published".into()),
                },
                Inst::Store {
                    address,
                    src: pointer,
                    volatile: false,
                },
            ]);
        }
        publish.push(Inst::Call {
            dst: None,
            function: "poke".into(),
            args: if global { vec![] } else { vec![pointer] },
        });
        function.instructions.splice(2..3, publish);
        if global {
            p.objects.push(Object {
                placement: Default::default(),
                name: "published".into(),
                data: vec![0; 2],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            });
        }
        p.functions.push(Function {
            name: "poke".into(),
            params: if global { vec![] } else { vec![0] },
            return_type: None,
            locals: if global {
                vec![]
            } else {
                vec![Local {
                    name: "pointer".into(),
                    size: 2,
                    alignment: 1,
                    volatile: false,
                }]
            },
            values: vec![ValueType::WORD; 3],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: if global {
                        Address::Global("published".into())
                    } else {
                        Address::Local(0)
                    },
                },
                Inst::Load {
                    dst: 1,
                    address: 0,
                    volatile: false,
                },
                Inst::Const {
                    dst: 2,
                    value: 0xff00,
                },
                Inst::Store {
                    address: 1,
                    src: 2,
                    volatile: false,
                },
                Inst::Return(None),
            ],
        });
        assert_neighbor_parameter_copy(&p);
    }
}
fn assignments(dst: &str, index: &str, source: &str) -> String {
    (0..8)
        .map(|n| format!("{dst}[{n}u]={source}[(uint8_t)({index}+{n}u)];\n"))
        .collect()
}
fn positive() -> String {
    format!("{}static void copy(uint8_t *dst,uint8_t base,uint8_t index){{ uint8_t cursor=(uint8_t)(base+(uint8_t)(index<<3)); {} }}\nvoid run(uint8_t index,uint8_t which){{if(which==0u)copy(output,0u,index);else if(which==1u)copy(output+8,16u,index);else copy(output+16,80u,index);}}\n",table("const"),assignments("dst","cursor","table"))
}
#[test]
fn aligned_call_context_copies_all_byte_inputs_match_original_and_hosts() {
    let source = positive();
    let mut streams = vec![];
    for frontend in [false, true] {
        let mut old = Native::new(&source, &["run"], frontend, false);
        let mut new = Native::new(&source, &["run"], frontend, true);
        if frontend {
            assert!(new.asm.contains("ldir"), "copy not recognized");
            assert!(new.code < old.code, "{} >= {}", new.code, old.code);
        }
        let mut stream = vec![];
        for which in 0..3u8 {
            for index in 0..=255u8 {
                old.fill("output", 32, 0xA5);
                new.fill("output", 32, 0xA5);
                old.call("run", &[index, which]);
                new.call("run", &[index, which]);
                let cursor = [0u8, 16, 80][which as usize].wrapping_add(index.wrapping_mul(8));
                let mut expected = [0xA5u8; 32];
                for n in 0..8 {
                    expected[which as usize * 8 + n] = cursor
                        .wrapping_add(n as u8)
                        .wrapping_mul(73)
                        .wrapping_add(29);
                }
                assert_eq!(old.bytes("output", 32), expected);
                assert_eq!(new.bytes("output", 32), expected);
                stream.extend_from_slice(&expected);
            }
        }
        eprintln!(
            "copies frontend={frontend}: {} -> {} CODE",
            old.code, new.code
        );
        streams.push(stream);
    }
    assert_eq!(streams[0], streams[1]);
    let dir = directory();
    let path = dir.join("host.c");
    fs::write(&path,format!("{source}\n#include <stdio.h>\n#include <string.h>\nint main(void){{for(uint16_t w=0;w<3;w++)for(uint16_t i=0;i<256;i++){{memset(output,165,32);run((uint8_t)i,(uint8_t)w);fwrite(output,1,32,stdout);}}return 0;}}" )).unwrap();
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|c| {
            Command::new(c).arg("--version").output().is_ok_and(|r| {
                r.status.success() && !String::from_utf8_lossy(&r.stdout).contains("clang")
            })
        })
        .expect("GNU GCC required");
    for (i, cc) in ["clang", gcc].into_iter().enumerate() {
        let bin = dir.join(format!("host{i}"));
        let r = Command::new(cc)
            .args(["-std=c99", "-O2"])
            .arg(&path)
            .arg("-o")
            .arg(&bin)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let r = Command::new(bin).output().unwrap();
        assert!(r.status.success());
        assert_eq!(r.stdout, streams[0]);
    }
}
#[test]
fn direct_masked_copy_matches_handwritten_ldir() {
    let source = format!(
        "{}void run(uint8_t index){{uint8_t cursor=(uint8_t)(index&248u);{}}}",
        table("const"),
        assignments("output", "cursor", "table")
    );
    let mut n = Native::new(&source, &["run"], true, true);
    assert!(n.asm.contains("ldir"));
    n.hand("table", "output");
    for i in 0..=255u8 {
        n.fill("output", 32, 0xCC);
        n.call("run", &[i]);
        let expected = n.bytes("output", 32).to_vec();
        n.fill("output", 32, 0xCC);
        n.cpu.call(57344).unwrap();
        assert_eq!(n.bytes("output", 32), expected);
    }
}
#[test]
fn wrapping_byte_index_is_not_a_linear_copy() {
    let source = format!(
        "{}void run(uint8_t index){{{}}}",
        table("const"),
        assignments("output", "index", "table")
    );
    let mut old = Native::new(&source, &["run"], true, false);
    let mut new = Native::new(&source, &["run"], true, true);
    assert_eq!(new.asm, old.asm);
    for i in 0..=255u8 {
        old.call("run", &[i]);
        new.call("run", &[i]);
        assert_eq!(new.bytes("output", 32), old.bytes("output", 32));
        for n in 0..8 {
            assert_eq!(
                new.bytes("output", 8)[n],
                i.wrapping_add(n as u8).wrapping_mul(73).wrapping_add(29)
            );
        }
    }
}
#[test]
fn unknown_or_unaligned_callers_do_not_authorize_wrapping_copies() {
    for caller in ["copy(output,1u,index);", "copy(output,base,index);"] {
        let source=format!("{}static void copy(uint8_t *dst,uint8_t base,uint8_t index){{uint8_t cursor=(uint8_t)(base+(uint8_t)(index<<3));{}}}void run(uint8_t index,uint8_t base){{copy(output,0u,index);{caller}}}",table("const"),assignments("dst","cursor","table"));
        let old = Native::new(&source, &["run"], false, false);
        let new = Native::new(&source, &["run"], false, true);
        assert_eq!(new.asm, old.asm);
    }
}
#[test]
fn overlapping_mutable_reads_preserve_forward_feedback() {
    let source = format!(
        "#include <stdint.h>\nuint8_t output[32];void run(uint8_t value){{output[0]=value;{}}}",
        (0..8)
            .map(|n| format!("output[{}]=output[{}];", n + 1, n))
            .collect::<String>()
    );
    let mut n = Native::new(&source, &["run"], false, true);
    assert!(!n.asm.contains("ldir"));
    for v in 0..=255u8 {
        n.fill("output", 32, 0xA5);
        n.call("run", &[v]);
        assert_eq!(&n.bytes("output", 32)[..9], &[v; 9]);
    }
}
#[test]
fn volatile_sources_and_destinations_preserve_access_order() {
    for (qualifier, destination) in [("const volatile", "uint8_t"), ("const", "volatile uint8_t")] {
        let source = format!(
            "{}void run(uint8_t index){{uint8_t cursor=(uint8_t)(index&248u);{}}}",
            table(qualifier).replace("uint8_t output[32]", &format!("{destination} output[32]")),
            assignments("output", "cursor", "table")
        );
        let mut old = Native::new(&source, &["run"], true, false);
        let mut new = Native::new(&source, &["run"], true, true);
        assert_eq!(old.asm, new.asm);
        for n in [&mut old, &mut new] {
            n.cpu.trace(n.labels["table"], 256);
            n.cpu.trace(n.labels["output"], 32);
        }
        for index in [0, 7, 127, 248, 255] {
            old.call("run", &[index]);
            new.call("run", &[index]);
            assert_eq!(old.cpu.accesses, new.cpu.accesses);
            assert_eq!(new.cpu.accesses.len(), 16);
            for pair in new.cpu.accesses.chunks(2) {
                assert!(matches!(pair, [Access::Read { .. }, Access::Write { .. }]));
            }
        }
    }
}
#[test]
fn unknown_destination_and_escaped_function_keep_scalar_accesses() {
    let source = format!(
        "{}void run(uint8_t *dst,uint8_t index){{uint8_t cursor=(uint8_t)(index&248u);{}}}",
        table("const"),
        assignments("dst", "cursor", "table")
    );
    let old = Native::new(&source, &["run"], false, false);
    let new = Native::new(&source, &["run"], false, true);
    assert_eq!(old.asm, new.asm);
    let mut p = c99::compile(&positive(), &[], &["run".into()], false).unwrap();
    p.objects.push(c99::ir::Object {
        placement: Default::default(),
        name: "escaped_function".into(),
        data: vec![0, 0],
        relocations: vec![c99::ir::Relocation {
            offset: 0,
            symbol: "copy".into(),
            addend: 0,
        }],
        read_only: true,
        alignment: 1,
    });
    let old = Native::program(&p, false);
    let new = Native::program(&p, true);
    assert_eq!(old.asm, new.asm);
}
#[test]
fn word_scalars_copy_exact_six_byte_payload_with_canaries() {
    let source="#include <stdint.h>\nconst uint16_t source[3]={0x1234u,0x5678u,0x9ABCu};uint16_t output[5];void run(void){output[1]=source[0];output[2]=source[1];output[3]=source[2];}";
    let mut n = Native::new(source, &["run"], false, true);
    assert!(n.asm.contains("ldir"));
    n.fill("output", 10, 0xCD);
    n.call("run", &[]);
    assert_eq!(
        n.bytes("output", 10),
        [0xCD, 0xCD, 0x34, 0x12, 0x78, 0x56, 0xBC, 0x9A, 0xCD, 0xCD]
    );
}
#[test]
fn noncontiguous_known_zero_bits_do_not_round_numeric_bounds_down() {
    for expression in ["(base&247u)+248u", "((base&247u)<<1)+240u"] {
        let source=format!("{}static void copy(uint8_t base){{uint8_t cursor=(uint8_t)({expression});{}}}void run(uint8_t which){{if(which==0u)copy(7u);else copy(8u);}}",table("const"),assignments("output","cursor","table"));
        for frontend in [false, true] {
            let mut old = Native::new(&source, &["run"], frontend, false);
            let mut new = Native::new(&source, &["run"], frontend, true);
            for which in [0, 1] {
                old.call("run", &[which]);
                new.call("run", &[which]);
                assert_eq!(
                    new.bytes("output", 32),
                    old.bytes("output", 32),
                    "{expression} {frontend} {which}"
                );
            }
        }
    }
}
fn wrapped_pointer_program(offset: u16) -> c99::ir::Program {
    use c99::ir::*;
    let mut f = Function {
        name: "run".into(),
        params: vec![],
        return_type: None,
        locals: vec![],
        values: vec![],
        instructions: vec![],
    };
    for byte in 0..8u16 {
        let n = f.values.len();
        f.values.extend([ValueType::WORD; 6]);
        f.values.push(ValueType::BYTE);
        f.instructions.extend([
            Inst::Address {
                dst: n,
                address: Address::Global("output".into()),
            },
            Inst::Const {
                dst: n + 1,
                value: u32::from(byte + 1),
            },
            Inst::Binary {
                dst: n + 2,
                op: Binary::Add,
                lhs: n,
                rhs: n + 1,
            },
            Inst::Address {
                dst: n + 3,
                address: Address::Global("table".into()),
            },
            Inst::Const {
                dst: n + 4,
                value: u32::from(offset.wrapping_add(byte)),
            },
            Inst::Binary {
                dst: n + 5,
                op: Binary::Add,
                lhs: n + 3,
                rhs: n + 4,
            },
            Inst::Load {
                dst: n + 6,
                address: n + 5,
                volatile: false,
            },
            Inst::Store {
                address: n + 2,
                src: n + 6,
                volatile: false,
            },
        ]);
    }
    f.instructions.push(Inst::Return(None));
    Program {
        objects: vec![
            Object {
                placement: Default::default(),
                name: "output".into(),
                data: vec![0; 16],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            },
            Object {
                placement: Default::default(),
                name: "table".into(),
                data: vec![0xBE],
                relocations: vec![],
                read_only: true,
                alignment: 1,
            },
        ],
        functions: vec![f],
        roots: vec!["run".into()],
    }
}
#[test]
fn readonly_base_with_wrapped_address_preserves_forward_overlap_order() {
    for enabled in [false, true] {
        let mut offset = 0u16;
        let mut n = Native::program(&wrapped_pointer_program(offset), enabled);
        for _ in 0..8 {
            let required = n.labels["output"].wrapping_sub(n.labels["table"]);
            if offset == required {
                break;
            }
            offset = required;
            n = Native::program(&wrapped_pointer_program(offset), enabled);
        }
        assert_eq!(n.labels["table"].wrapping_add(offset), n.labels["output"]);
        if enabled {
            assert_eq!(
                n.asm.matches("ldir").count(),
                1,
                "forward transfer must not become two-phase snapshot"
            );
        }
        let start = n.labels["output"];
        n.cpu.trace(start, 16);
        for seed in [0u8, 1, 127, 255] {
            for (i, b) in n.cpu.memory[start as usize..start as usize + 16]
                .iter_mut()
                .enumerate()
            {
                *b = seed.wrapping_add(i as u8);
            }
            n.call("run", &[]);
            assert_eq!(&n.bytes("output", 16)[..9], &[seed; 9]);
            assert_eq!(n.cpu.accesses.len(), 16);
            for (i, pair) in n.cpu.accesses.chunks(2).enumerate() {
                assert_eq!(
                    pair,
                    [
                        Access::Read {
                            address: start + i as u16,
                            value: seed
                        },
                        Access::Write {
                            address: start + i as u16 + 1,
                            value: seed
                        }
                    ]
                );
            }
        }
    }
}
fn escaped_write_program(offset: u16) -> c99::ir::Program {
    use c99::ir::*;
    let mut p = wrapped_pointer_program(offset);
    let f = &mut p.functions[0];
    let escaped = f.values.len();
    f.values
        .extend([ValueType::BYTE, ValueType::WORD, ValueType::BYTE]);
    f.instructions.insert(
        0,
        Inst::Const {
            dst: escaped,
            value: 0x11,
        },
    );
    f.instructions.insert(
        1,
        Inst::Address {
            dst: escaped + 1,
            address: Address::Value(escaped),
        },
    );
    f.instructions.insert(
        34,
        Inst::Const {
            dst: escaped,
            value: 0x99,
        },
    );
    f.instructions.pop();
    f.instructions.push(Inst::Load {
        dst: escaped + 2,
        address: escaped + 1,
        volatile: false,
    });
    f.instructions.push(Inst::Return(Some(escaped + 2)));
    f.return_type = Some(ValueType::BYTE);
    p
}
#[test]
fn address_taken_snapshot_definition_is_a_copy_order_barrier() {
    let mut offset = 0u16;
    let mut old = Native::program(&escaped_write_program(offset), false);
    for _ in 0..8 {
        let required = old.labels["__eb_value_run_56"]
            .wrapping_sub(4)
            .wrapping_sub(old.labels["table"]);
        if offset == required {
            break;
        }
        offset = required;
        old = Native::program(&escaped_write_program(offset), false);
    }
    assert_eq!(
        old.labels["table"].wrapping_add(offset).wrapping_add(4),
        old.labels["__eb_value_run_56"]
    );
    let mut new = Native::program(&escaped_write_program(offset), true);
    assert_eq!(
        old.asm, new.asm,
        "a definition between two four-byte runs must prevent fusion"
    );
    old.call("run", &[]);
    new.call("run", &[]);
    assert_eq!(new.bytes("output", 16), old.bytes("output", 16));
    assert_eq!(new.bytes("output", 16)[5], 0x99);
}
fn mismatched_parameter_load_program(wide: bool) -> c99::ir::Program {
    use c99::ir::*;
    let parameter_size = if wide { 1 } else { 2 };
    let load_size = if wide { 2 } else { 1 };
    let mut f = Function {
        name: "copy".into(),
        params: vec![0],
        return_type: None,
        locals: vec![
            Local {
                name: "parameter".into(),
                size: parameter_size,
                alignment: 1,
                volatile: false,
            },
            Local {
                name: "following_byte".into(),
                size: 1,
                alignment: 1,
                volatile: false,
            },
        ],
        values: vec![
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::WORD,
            ValueType {
                size: load_size,
                signed: false,
            },
            ValueType::WORD,
            ValueType::WORD,
            ValueType::WORD,
        ],
        instructions: vec![
            Inst::Address {
                dst: 0,
                address: Address::Local(1),
            },
            Inst::Const { dst: 1, value: 1 },
            Inst::Store {
                address: 0,
                src: 1,
                volatile: false,
            },
            Inst::Address {
                dst: 2,
                address: Address::Local(0),
            },
            Inst::Load {
                dst: 3,
                address: 2,
                volatile: false,
            },
            Inst::Cast {
                dst: 4,
                src: 3,
                boolean: false,
            },
            Inst::Address {
                dst: 5,
                address: Address::Global("table".into()),
            },
            Inst::Binary {
                dst: 6,
                op: Binary::Add,
                lhs: 5,
                rhs: 4,
            },
        ],
    };
    for byte in 0..8u32 {
        let n = f.values.len();
        f.values.extend([ValueType::WORD; 5]);
        f.values.push(ValueType::BYTE);
        f.instructions.extend([
            Inst::Address {
                dst: n,
                address: Address::Global("output".into()),
            },
            Inst::Const {
                dst: n + 1,
                value: byte,
            },
            Inst::Binary {
                dst: n + 2,
                op: Binary::Add,
                lhs: n,
                rhs: n + 1,
            },
            Inst::Const {
                dst: n + 3,
                value: byte,
            },
            Inst::Binary {
                dst: n + 4,
                op: Binary::Add,
                lhs: 6,
                rhs: n + 3,
            },
            Inst::Load {
                dst: n + 5,
                address: n + 4,
                volatile: false,
            },
            Inst::Store {
                address: n + 2,
                src: n + 5,
                volatile: false,
            },
        ]);
    }
    f.instructions.push(Inst::Return(None));
    let root = Function {
        name: "run".into(),
        params: vec![],
        return_type: None,
        locals: vec![],
        values: vec![ValueType {
            size: parameter_size,
            signed: false,
        }],
        instructions: vec![
            Inst::Const {
                dst: 0,
                value: if wide { 240 } else { 0x107 },
            },
            Inst::Call {
                dst: None,
                function: "copy".into(),
                args: vec![0],
            },
            Inst::Return(None),
        ],
    };
    Program {
        objects: vec![
            Object {
                placement: Default::default(),
                name: "output".into(),
                data: vec![0; 16],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            },
            Object {
                placement: Default::default(),
                name: "table".into(),
                data: (0..256).map(|i| i as u8).collect(),
                relocations: vec![],
                read_only: true,
                alignment: 1,
            },
        ],
        functions: vec![root, f],
        roots: vec!["run".into()],
    }
}
#[test]
fn partial_or_wider_parameter_loads_do_not_inherit_whole_argument_facts() {
    for wide in [false, true] {
        let p = mismatched_parameter_load_program(wide);
        let mut old = Native::program(&p, false);
        let mut new = Native::program(&p, true);
        assert_eq!(
            new.asm.matches("ldir").count(),
            1,
            "only order-preserving forward copy is proved"
        );
        old.call("run", &[]);
        new.call("run", &[]);
        let index = if wide { 496 } else { 7 };
        for n in [&old, &new] {
            let start = n.labels["table"] as usize + index;
            assert_eq!(n.bytes("output", 8), &n.cpu.memory[start..start + 8]);
        }
    }
}
