//! Outlining must retain linked identities, addends and ordered logical I/O.
mod support;
use eightbit_c::c99::{self, backend::EmitOptions, ir::*};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{Cpu, MemoryAccess};
static NEXT: AtomicUsize = AtomicUsize::new(0);
const TABLE: [u8; 16] = [0, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233, 255, 128, 64];
fn source() -> String {
    let mut s = String::from(
        "#include <stdint.h>\nconst uint8_t table_a[16]={0,1,2,3,5,8,13,21,34,55,89,144,233,255,128,64};\nconst uint8_t table_b[16]={0,1,2,3,5,8,13,21,34,55,89,144,233,255,128,64};\nuint8_t ram[300];uint8_t *ram_pointer=ram+255;const uint8_t *rom_pointer=table_a+7;volatile uint8_t io[6];\n",
    );
    for n in 0..8 {
        s.push_str(&format!("uint16_t probe{n}(uint8_t x,uint8_t index){{const uint8_t *p;uint8_t a,b,c,d;io[0]=x;io[1]=x;io[2]=x;io[3]=x;if(index&1u)p=table_a;else p=table_b;a=p[index&15u];b=rom_pointer[(index>>4)&7u];c=ram_pointer[x&3u];io[0]=a;io[1]=b;io[2]=c;io[3]=(uint8_t)(p==table_a);io[4]=(uint8_t)(&table_a[0]!=&table_b[0]);d=io[2];io[5]=d;ram_pointer[x&3u]=x;return (uint16_t)(((uint16_t)a|((uint16_t)b<<8))^((uint16_t)c*257u)^{n}u);}}\n"));
    }
    s
}
fn roots() -> Vec<String> {
    (0..8).map(|n| format!("probe{n}")).collect()
}
fn directory(tag: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "target/outline-relocations-{}-{}-{tag}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&p).unwrap();
    p
}
fn execute(command: &mut Command) -> Vec<u8> {
    let r = command.output().unwrap();
    assert!(
        r.status.success(),
        "{command:?}: {}{}",
        String::from_utf8_lossy(&r.stdout),
        String::from_utf8_lossy(&r.stderr)
    );
    r.stdout
}
fn number(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|x| x.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    symbols: HashMap<String, u16>,
    assembly: String,
    rodata: usize,
    dir: PathBuf,
}
impl Native {
    fn new(program: &Program, outline: bool) -> Self {
        let normal = c99::backend::emit(program).unwrap();
        assert_eq!(
            normal,
            c99::backend::emit_with_options(program, EmitOptions::default()).unwrap()
        );
        let assembly = c99::backend::emit_with_options(
            program,
            EmitOptions {
                outline,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            assembly.contains("jsr __eb_outline_"),
            outline,
            "expected actual outlining"
        );
        let dir = directory(if outline { "outlined" } else { "default" });
        let binary = dir.join("program.bin");
        c99::link::build(&assembly, &binary, &program.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let origin = number(&manifest, "rom_origin");
        let symbols = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|l| {
                let p: Vec<_> = l.split_whitespace().collect();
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
        let initialized = fs::read(binary.with_extension("data.bin")).unwrap();
        cpu.memory[0x200..0x200 + initialized.len()].copy_from_slice(&initialized);
        Self {
            cpu,
            symbols,
            assembly,
            rodata: number(&manifest, "rodata_origin"),
            dir,
        }
    }
    fn word(&self, at: u16) -> u16 {
        u16::from_le_bytes([
            self.cpu.memory[usize::from(at)],
            self.cpu.memory[usize::from(at) + 1],
        ])
    }
    fn call(&mut self, name: &str, args: &[u8]) -> u16 {
        for (i, &v) in args.iter().enumerate() {
            self.cpu.memory[usize::from(self.symbols[&format!("{name}__arg{i}")])] = v;
        }
        self.cpu
            .call(self.symbols[name], &[])
            .unwrap_or_else(|e| panic!("{name}: {e}; {}", self.dir.display()));
        self.word(self.symbols[&format!("{name}__result")])
    }
    fn check_relocations(&self) {
        assert_ne!(self.symbols["table_a"], self.symbols["table_b"]);
        assert_eq!(
            self.word(self.symbols["ram_pointer"]),
            self.symbols["ram"] + 255
        );
        assert_eq!(
            self.word(self.symbols["rom_pointer"]),
            self.symbols["table_a"] + 7
        );
        for name in ["table_a", "table_b"] {
            let a = usize::from(self.symbols[name]);
            assert_eq!(&self.cpu.memory[a..a + 16], TABLE);
        }
    }
}
fn expected(x: u8, index: u8) -> (u16, [u8; 6], [u8; 4]) {
    let a = TABLE[usize::from(index & 15)];
    let b = TABLE[7 + usize::from((index >> 4) & 7)];
    let mut ram = [0; 4];
    for (i, v) in ram.iter_mut().enumerate() {
        *v = ((255 + i) * 37 + usize::from(x)) as u8;
    }
    let c = ram[usize::from(x & 3)];
    ram[usize::from(x & 3)] = x;
    (
        (u16::from(a) | (u16::from(b) << 8)) ^ (u16::from(c) * 257) ^ u16::from(x & 7),
        [a, b, c, index & 1, 1, c],
        ram,
    )
}
#[test]
fn linked_data_identity_addends_and_ordered_io_match_host_reference() {
    let source = source();
    let host_dir = directory("host");
    let driver = r#"
#include <stdio.h>
static uint16_t run(uint8_t x,uint8_t i){switch(x&7u){case 0:return probe0(x,i);case 1:return probe1(x,i);case 2:return probe2(x,i);case 3:return probe3(x,i);case 4:return probe4(x,i);case 5:return probe5(x,i);case 6:return probe6(x,i);default:return probe7(x,i);}}
int main(void){unsigned x,i,j;for(x=0;x<256u;++x){for(i=0;i<256u;++i){uint16_t r;for(j=0;j<300u;++j)ram[j]=(uint8_t)(j*37u+x);r=run((uint8_t)x,(uint8_t)i);putchar((int)(r&255u));putchar((int)(r>>8));for(j=0;j<6u;++j)putchar(io[j]);for(j=255;j<259u;++j)putchar(ram[j]);}}return ferror(stdout)!=0;}
"#;
    let input = host_dir.join("source.c");
    fs::write(&input, format!("{source}{driver}")).unwrap();
    let wanted: Vec<u8> = (0..=255u8)
        .flat_map(|x| {
            (0..=255u8).flat_map(move |i| {
                let (r, io, ram) = expected(x, i);
                r.to_le_bytes().into_iter().chain(io).chain(ram)
            })
        })
        .collect();
    let gcc = ["gcc-16", "gcc-15", "gcc-14", "gcc"]
        .into_iter()
        .find(|cc| {
            Command::new(cc).arg("--version").output().is_ok_and(|r| {
                r.status.success() && !String::from_utf8_lossy(&r.stdout).contains("clang")
            })
        })
        .expect("GNU GCC required");
    for cc in ["clang", gcc] {
        for opt in ["-O0", "-O2"] {
            let exe = host_dir.join(format!("{cc}{opt}"));
            execute(
                Command::new(cc)
                    .args(["-std=c99", "-Wall", "-Wextra", "-Werror", opt])
                    .arg(&input)
                    .arg("-o")
                    .arg(&exe),
            );
            assert_eq!(execute(&mut Command::new(exe)), wanted);
        }
    }
    for optimized in [false, true] {
        let p = c99::compile(&source, &[], &roots(), optimized).unwrap();
        let mut normal = Native::new(&p, false);
        let mut outlined = Native::new(&p, true);
        assert_ne!(
            normal.rodata, outlined.rodata,
            "linked readonly addresses must move in this test"
        );
        for n in [&mut normal, &mut outlined] {
            n.check_relocations();
            let ram = usize::from(n.symbols["ram"]);
            let io = n.symbols["io"];
            n.cpu.trace_user_memory(true);
            for x in 0..=255u8 {
                for index in 0..=255u8 {
                    for (i, v) in n.cpu.memory[ram..ram + 300].iter_mut().enumerate() {
                        *v = (i * 37 + usize::from(x)) as u8;
                    }
                    let (wanted, ports, bytes) = expected(x, index);
                    assert_eq!(n.call(&format!("probe{}", x & 7), &[x, index]), wanted);
                    assert_eq!(&n.cpu.memory[usize::from(io)..usize::from(io) + 6], ports);
                    assert_eq!(&n.cpu.memory[ram + 255..ram + 259], bytes);
                    let observed: Vec<_> = n
                        .cpu
                        .memory_accesses()
                        .iter()
                        .copied()
                        .filter(|e| match e {
                            MemoryAccess::Read { address, .. }
                            | MemoryAccess::Write { address, .. } => {
                                (*address >= io) && (*address < io + 6)
                            }
                        })
                        .collect();
                    let mut trace = Vec::new();
                    for byte in 0..4 {
                        trace.push(MemoryAccess::Write {
                            address: io + byte,
                            value: x,
                        });
                    }
                    for (byte, &value) in ports[..5].iter().enumerate() {
                        trace.push(MemoryAccess::Write {
                            address: io + byte as u16,
                            value,
                        });
                    }
                    trace.push(MemoryAccess::Read {
                        address: io + 2,
                        value: ports[2],
                    });
                    trace.push(MemoryAccess::Write {
                        address: io + 5,
                        value: ports[5],
                    });
                    assert_eq!(observed, trace);
                }
            }
            println!("data identity optimized={optimized}: {}", n.dir.display());
        }
    }
    println!(
        "262,144 native calls and65,536 records per Clang/GCC O0/O2; exact11-access volatile traces"
    );
}
#[test]
fn code_relocations_and_immediate_addresses_resolve_after_helpers_move_functions() {
    for optimized in [false, true] {
        let mut p = c99::compile(&source(), &[], &roots(), optimized).unwrap();
        p.objects.push(Object {
            placement: Default::default(),
            name: "entry_table".into(),
            data: vec![0; 8],
            relocations: vec![
                Relocation {
                    offset: 0,
                    symbol: "probe3".into(),
                    addend: 0,
                },
                Relocation {
                    offset: 2,
                    symbol: "probe7".into(),
                    addend: 0,
                },
                Relocation {
                    offset: 4,
                    symbol: "table_a".into(),
                    addend: 7,
                },
                Relocation {
                    offset: 6,
                    symbol: "table_b".into(),
                    addend: 7,
                },
            ],
            read_only: true,
            alignment: 1,
        });
        for i in 0..8 {
            let name = format!("address{i}");
            p.roots.push(name.clone());
            p.functions.push(Function {
                name,
                params: vec![],
                return_type: Some(ValueType::WORD),
                locals: vec![],
                values: vec![ValueType::WORD],
                instructions: vec![
                    Inst::Address {
                        dst: 0,
                        address: Address::Global(
                            if i & 1 == 0 { "probe3" } else { "probe7" }.into(),
                        ),
                    },
                    Inst::Return(Some(0)),
                ],
            });
        }
        p.roots.push("relocated_entry".into());
        p.functions.push(Function {
            name: "relocated_entry".into(),
            params: vec![],
            return_type: Some(ValueType::WORD),
            locals: vec![],
            values: vec![ValueType::WORD; 2],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Global("entry_table".into()),
                },
                Inst::Load {
                    dst: 1,
                    address: 0,
                    volatile: false,
                },
                Inst::Return(Some(1)),
            ],
        });
        c99::verify::verify(&p).unwrap();
        let mut normal = Native::new(&p, false);
        let mut outlined = Native::new(&p, true);
        assert_ne!(normal.symbols["probe7"], outlined.symbols["probe7"]);
        // Exercise symbolic function immediates inside the newly extracted
        // leaves, not merely code pointers relocated elsewhere in the image.
        let leaves = outlined
            .assembly
            .split("\n__eb_outline_")
            .skip(1)
            .collect::<String>();
        assert!(leaves.contains("#<(__eb_fn_probe3)"));
        assert!(leaves.contains("#>(__eb_fn_probe7)"));
        for n in [&mut normal, &mut outlined] {
            n.check_relocations();
            let address = n.symbols["entry_table"];
            for (i, (target, addend)) in
                [("probe3", 0), ("probe7", 0), ("table_a", 7), ("table_b", 7)]
                    .into_iter()
                    .enumerate()
            {
                assert_eq!(n.word(address + i as u16 * 2), n.symbols[target] + addend);
            }
            for i in 0..8 {
                assert_eq!(
                    n.call(&format!("address{i}"), &[]),
                    n.symbols[if i & 1 == 0 { "probe3" } else { "probe7" }]
                );
            }
            assert_eq!(n.call("relocated_entry", &[]), n.symbols["probe3"]);
            // This fixture uses absolute frames. Only the compiler's complete
            // zero-page scratch pointers may move into an outlined leaf.
            for leaf in n.assembly.split("\n__eb_outline_").skip(1) {
                for line in leaf.lines().map(str::trim) {
                    if line == "rts" || line.starts_with("jmp ") {
                        break;
                    }
                    if let Some((_, operand)) = line.split_once(char::is_whitespace) {
                        assert!(
                            !operand.trim().starts_with('(')
                                || matches!(line, "lda (__eb_src),y" | "sta (__eb_dst),y"),
                            "unproven indirect operand in helper: {line}"
                        );
                    }
                }
            }
            println!("code identities optimized={optimized}: {}", n.dir.display());
        }
    }
}
