//! Local/field escape proofs exercised on native Z80, host compilers and a
//! handwritten tile-address routine using the same public memory interface.
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99, z80};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use z80_support::{Access, Cpu};

const SOURCE: &str = r#"
#include <cc8b.h>
typedef struct { uint8_t row, column; } pair_t;
uint16_t local_tile(uint8_t row, uint8_t column) {
    pair_t tile = {row, column};
    uint8_t y = (uint8_t)(tile.row - 32u);
    uint8_t x = (uint8_t)(tile.column - 32u);
    return (uint16_t)(0x4040u + y + ((uint16_t)(x & 31u) << 5));
}
uint16_t local_loop(uint8_t x, uint8_t count) {
    pair_t position = {x, (uint8_t)(x ^ 0x95u)};
    while (count != 0u) {
        if ((count & 1u) != 0u) position.row = (uint8_t)(position.row + count);
        else position.column = (uint8_t)(position.column ^ count);
        --count;
    }
    return (uint16_t)(position.row | ((uint16_t)position.column << 8));
}
static void mutate(pair_t *position, uint8_t count) {
    while (count != 0u) {
        position->row = (uint8_t)(position->row + position->column);
        position->column = (uint8_t)(position->column + count);
        --count;
    }
}
uint16_t local_alias(uint8_t x, uint8_t count) {
    pair_t position = {x, (uint8_t)(x + 3u)};
    uint8_t old = position.column;
    mutate(&position, count);
    position.row = (uint8_t)(position.row ^ old);
    return (uint16_t)(position.row | ((uint16_t)position.column << 8));
}
uint16_t local_volatile(uint8_t x) {
    volatile pair_t position;
    uint8_t first, second;
    position.row = x;
    position.column = (uint8_t)(x + 1u);
    first = position.row;
    position.row = (uint8_t)(first + position.column);
    second = position.row;
    return (uint16_t)(first | ((uint16_t)second << 8));
}
uint32_t local_wide(uint32_t x, uint8_t select) {
    uint32_t saved = x;
    if ((select & 1u) != 0u) saved = (saved << 1) | (saved >> 31);
    else saved = saved ^ 0xa55a813cUL;
    return saved + (x >> 31);
}
"#;
const ROOTS: [&str; 5] = [
    "local_tile",
    "local_loop",
    "local_alias",
    "local_volatile",
    "local_wide",
];

fn number(manifest: &str, field: &str) -> usize {
    manifest
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{field}\": "))
                .map(|s| s.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    cpu: Cpu,
    labels: BTreeMap<String, u16>,
    params: BTreeMap<String, Vec<usize>>,
    results: BTreeMap<String, usize>,
    code_bytes: usize,
    volatile: Vec<(u16, usize)>,
}
impl Native {
    fn new(directory: &Path, promoted: bool) -> Self {
        fs::create_dir_all(directory).unwrap();
        let roots = ROOTS.map(str::to_owned);
        let program = c99::compile(SOURCE, &[], &roots, true).unwrap();
        let assembly = z80::backend::emit_with_options(
            &program,
            z80::backend::EmitOptions {
                private_locals: promoted,
                register_arithmetic: false,
                instruction_combine: false,
                copy_coalescing: false,
                ..Default::default()
            },
        )
        .unwrap();
        let binary = directory.join("locals.bin");
        z80::link::build(&assembly, &binary, &roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let mut cpu = Cpu::new(
            &fs::read(&binary).unwrap(),
            number(&manifest, "rom_origin") as u16,
        );
        let ram = number(&manifest, "ram_origin");
        let size = number(&manifest, "ram_bytes");
        cpu.allow_memory(ram as u16, size);
        cpu.memory[ram..ram + size].fill(0);
        let data = fs::read(binary.with_extension("data.bin")).unwrap();
        cpu.memory[ram..ram + data.len()].copy_from_slice(&data);
        let labels: BTreeMap<String, u16> = fs::read_to_string(binary.with_extension("lbl"))
            .unwrap()
            .lines()
            .map(|line| {
                let p = line.split_whitespace().collect::<Vec<_>>();
                (
                    p[2].trim_start_matches('.').into(),
                    u16::from_str_radix(p[1], 16).unwrap(),
                )
            })
            .collect();
        let mut params = BTreeMap::new();
        let mut results = BTreeMap::new();
        let mut volatile = Vec::new();
        for function in &program.functions {
            params.insert(
                function.name.clone(),
                function
                    .params
                    .iter()
                    .map(|&id| usize::from(function.locals[id].size))
                    .collect(),
            );
            results.insert(
                function.name.clone(),
                usize::from(function.return_type.map_or(0, |t| t.size)),
            );
            if function.name == "local_volatile" {
                for (id, local) in function
                    .locals
                    .iter()
                    .enumerate()
                    .filter(|(_, local)| local.volatile)
                {
                    volatile.push((
                        labels[&format!("__eb_local_{}_{}", function.name, id)],
                        usize::from(local.size),
                    ));
                }
            }
        }
        assert!(!volatile.is_empty());
        Self {
            cpu,
            labels,
            params,
            results,
            code_bytes: number(&manifest, "code_bytes"),
            volatile,
        }
    }
    fn call(&mut self, name: &str, args: &[u32]) -> u32 {
        for (index, &value) in args.iter().enumerate() {
            let at = usize::from(self.labels[&format!("{name}__arg{index}")]);
            let size = self.params[name][index];
            self.cpu.memory[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
        self.cpu
            .call(self.labels[name])
            .unwrap_or_else(|e| panic!("{name}{args:?}: {e}"));
        let at = usize::from(self.labels[&format!("{name}__result")]);
        let size = self.results[name];
        let mut data = [0; 4];
        data[..size].copy_from_slice(&self.cpu.memory[at..at + size]);
        u32::from_le_bytes(data)
    }
    fn volatile_trace(&mut self) {
        for &(at, len) in &self.volatile {
            self.cpu.trace(at, len);
        }
    }
    fn normalized_trace(&self) -> Vec<(bool, usize, u8)> {
        self.cpu
            .accesses
            .iter()
            .map(|access| {
                let (write, address, value) = match access {
                    Access::Read { address, value } => (false, *address, *value),
                    Access::Write { address, value } => (true, *address, *value),
                };
                let offset = self
                    .volatile
                    .iter()
                    .find_map(|&(start, len)| {
                        (address >= start && usize::from(address - start) < len)
                            .then_some(usize::from(address.wrapping_sub(start)))
                    })
                    .unwrap();
                (write, offset, value)
            })
            .collect()
    }
}
fn loop_result(x: u8, mut count: u8, alias: bool) -> u16 {
    let mut row = x;
    let mut col = if alias { x.wrapping_add(3) } else { x ^ 0x95 };
    let old = col;
    while count != 0 {
        if alias {
            row = row.wrapping_add(col);
            col = col.wrapping_add(count);
        } else if count & 1 != 0 {
            row = row.wrapping_add(count);
        } else {
            col ^= count;
        }
        count -= 1;
    }
    if alias {
        row ^= old;
    }
    u16::from_le_bytes([row, col])
}
fn execute(binary: &Path) -> Vec<u8> {
    let output = Command::new(binary).output().unwrap();
    assert!(output.status.success());
    output.stdout
}
#[test]
fn promoted_locals_fields_loops_and_escape_barriers_match_independent_oracles() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let directory = root.join(format!("target/z80-locals-{}", std::process::id()));
    let mut before = Native::new(&directory.join("before"), false);
    let mut after = Native::new(&directory.join("after"), true);
    let hand = directory.join("hand.asm");
    fs::write(&hand,format!("org 0xe000\nld a,({})\nsub 32\nld e,a\nld d,0\nld a,({})\nand 31\nld l,a\nld h,0\nadd hl,hl\nadd hl,hl\nadd hl,hl\nadd hl,hl\nadd hl,hl\nld bc,0x4040\nadd hl,bc\nadd hl,de\nld ({}),hl\nret\n",after.labels["local_tile__arg0"],after.labels["local_tile__arg1"],after.labels["local_tile__result"])).unwrap();
    let assembled = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
        .arg("--bin")
        .arg(&hand)
        .arg(directory.join("hand.bin"))
        .output()
        .unwrap();
    assert!(
        assembled.status.success(),
        "{}",
        String::from_utf8_lossy(&assembled.stderr)
    );
    let hand_bytes = fs::read(directory.join("hand.bin")).unwrap();
    after.cpu.add_code(&hand_bytes, 0xe000);
    let mut expected = Vec::new();
    let mut cycles = [0u64; 2];
    for input in 0..=65535u16 {
        let [row, column] = input.to_le_bytes();
        let wanted = 0x4040u16 + u16::from(row.wrapping_sub(32)) + (u16::from(column & 31) << 5);
        assert_eq!(
            before.call("local_tile", &[row.into(), column.into()]),
            u32::from(wanted)
        );
        cycles[0] += before.cpu.cycles;
        assert_eq!(
            after.call("local_tile", &[row.into(), column.into()]),
            u32::from(wanted)
        );
        cycles[1] += after.cpu.cycles;
        after.cpu.call(0xe000).unwrap();
        let at = usize::from(after.labels["local_tile__result"]);
        assert_eq!(
            u16::from_le_bytes([after.cpu.memory[at], after.cpu.memory[at + 1]]),
            wanted
        );
        expected.extend_from_slice(&wanted.to_le_bytes());
    }
    for name in ["local_loop", "local_alias"] {
        for count in 0..32u8 {
            for x in 0..=255u8 {
                let wanted = loop_result(x, count, name == "local_alias");
                assert_eq!(
                    before.call(name, &[x.into(), count.into()]),
                    u32::from(wanted)
                );
                assert_eq!(
                    after.call(name, &[x.into(), count.into()]),
                    u32::from(wanted)
                );
                expected.extend_from_slice(&wanted.to_le_bytes());
            }
        }
    }
    before.volatile_trace();
    after.volatile_trace();
    for x in 0..=255u8 {
        let wanted = u16::from_le_bytes([x, x.wrapping_add(x.wrapping_add(1))]);
        assert_eq!(
            before.call("local_volatile", &[x.into()]),
            u32::from(wanted)
        );
        assert_eq!(after.call("local_volatile", &[x.into()]), u32::from(wanted));
        assert_eq!(
            before.normalized_trace(),
            after.normalized_trace(),
            "volatile {x}"
        );
        assert_eq!(after.normalized_trace().len(), 6);
        expected.extend_from_slice(&wanted.to_le_bytes());
    }
    before.cpu.clear_trace();
    after.cpu.clear_trace();
    for index in 0..65536u32 {
        let value = index.wrapping_mul(0x10001) ^ 0x8a55b4c3;
        let select = (index & 1) as u8;
        let wanted = if select != 0 {
            value.rotate_left(1)
        } else {
            value ^ 0xa55a813c
        };
        let wanted = wanted.wrapping_add(value >> 31);
        assert_eq!(before.call("local_wide", &[value, select.into()]), wanted);
        assert_eq!(after.call("local_wide", &[value, select.into()]), wanted);
        expected.extend_from_slice(&wanted.to_le_bytes());
    }
    let driver = r#"
#include <stdio.h>
static void put(uint32_t value,uint8_t bytes){uint8_t i;for(i=0u;i<bytes;++i)putchar((uint8_t)(value>>(8u*i)));}
int main(void){uint32_t i,j,v;
    for(i=0UL;i<65536UL;++i)put(local_tile((uint8_t)i,(uint8_t)(i>>8)),2u);
    for(j=0UL;j<32UL;++j)for(i=0UL;i<256UL;++i)put(local_loop((uint8_t)i,(uint8_t)j),2u);
    for(j=0UL;j<32UL;++j)for(i=0UL;i<256UL;++i)put(local_alias((uint8_t)i,(uint8_t)j),2u);
    for(i=0UL;i<256UL;++i)put(local_volatile((uint8_t)i),2u);
    for(i=0UL;i<65536UL;++i){v=(i*0x10001UL)^0x8a55b4c3UL;put(local_wide(v,(uint8_t)(i&1UL)),4u);}
    return ferror(stdout)?1:0;}
"#;
    let source = directory.join("host.c");
    fs::write(&source, format!("{SOURCE}\n{driver}")).unwrap();
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|cc| {
            Command::new(cc).arg("--version").output().is_ok_and(|o| {
                o.status.success() && !String::from_utf8_lossy(&o.stdout).contains("clang")
            })
        })
        .expect("GNU GCC required");
    for (index, cc) in ["clang", gcc].into_iter().enumerate() {
        let binary: PathBuf = directory.join(format!("host-{index}"));
        let built = Command::new(cc)
            .args(["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror"])
            .arg("-I")
            .arg(root.join("include"))
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        assert_eq!(execute(&binary), expected);
    }
    assert!(
        after.code_bytes < before.code_bytes,
        "{} vs{}",
        after.code_bytes,
        before.code_bytes
    );
    assert!(cycles[1] < cycles[0], "tile costs {cycles:?}");
    println!("Private local corpus CODE {} -> {}; exhaustive tile cycles {} -> {}; handwritten reference {} bytes",before.code_bytes,after.code_bytes,cycles[0],cycles[1],hand_bytes.len());
}
