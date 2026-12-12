//! Exercise ordered comparisons in assembled whole programs. Each expression
//! must produce both a canonical C boolean and a branch to a distinct store.
mod support;
mod z80_support;
use eightbit_c::{c99, z80};
use std::{collections::BTreeMap, fs, path::Path, process::Command};

fn corpus(bits: u32) -> Vec<(u32, u32)> {
    // All byte pairs. For words exhaust both operands, alternating which
    // byte decides ordering, then exercise equality and difficult boundaries.
    if bits == 8 {
        return (0..=65535).map(|p| (p >> 8, p & 255)).collect();
    }
    let mut cases = Vec::new();
    if bits == 16 {
        cases.extend((0..=65535).map(|x| (x, x ^ if x & 1 == 0 { 0x80 } else { 0x8000 })));
    }
    let edges: Vec<_> = [
        0u32, 0x100, 0x1200, 0x8000, 0xff00, 0x10000, 0x12000000, 0x80000000, 0xffffff00,
    ]
    .into_iter()
    .filter(|&k| bits == 32 || k < 0x10000)
    .flat_map(|k| [k.wrapping_sub(1), k, k + 1])
    .map(|x| x & (u32::MAX >> (32 - bits)))
    .collect();
    for &x in &edges {
        cases.extend(edges.iter().map(|&y| (x, y)));
    }
    cases
}

fn comparisons(bits: u32, signed: bool) -> Vec<&'static str> {
    let mut tests = vec![
        "x<y", "x<=y", "y>x", "y>=x", "x==y", "x!=y", "x==0", "0!=x", "x>0", "0>=x", "x<=HI",
        "x>HI", "HI<=x",
    ];
    // Avoid mixed-sign promotions that differ with the width of int.
    if signed {
        tests.extend(["x<=-1", "-1<x", "x>-1", "x<LO", "LO>=x"]);
    }
    if bits > 8 {
        tests.extend([
            "x<=0x11ff",
            "x<0x1200",
            "x<0x1201",
            "0x1200>x",
            "x>0x11ff",
            "0x11ff<x",
            "0x11ff>=x",
        ]);
        if signed {
            tests.extend(["x<=-257", "x>=-256", "-255>x"]);
        }
    }
    if bits == 32 {
        tests.extend([
            "x<65536",
            "x>65535",
            "x<=0x11ffffff",
            "0x12000000>x",
            "x<0x12000001",
        ]);
    }
    tests
}

fn host(dir: &Path, source: &str, cases: &[(u32, u32)]) -> Vec<u8> {
    // Pass native-endian words to the host compiler. Each C assignment
    // converts to the same fixed-width type as the native test input.
    let input = dir.join("inputs");
    let bytes: Vec<u8> = cases
        .iter()
        .flat_map(|&(x, y)| [x, y])
        .flat_map(u32::to_ne_bytes)
        .collect();
    fs::write(&input, bytes).unwrap();
    let file = dir.join("host.c");
    let driver = r#"
#include <stdio.h>
int main(void) {
    uint32_t p[2];
    while (fread(p, sizeof p, 1, stdin)) {
        x=p[0]; y=p[1]; check();
        if (!fwrite(values, sizeof values, 1, stdout)) return 1;
    }
    return ferror(stdin);
}"#;
    fs::write(&file, format!("{source}{driver}")).unwrap();
    let [clang, gcc] = support::host_compilers().map(|cc| {
        let exe = dir.join("host");
        let mut build = Command::new(cc);
        build
            .args(["-std=c99", "-O2"])
            .arg(&file)
            .arg("-o")
            .arg(&exe);
        assert!(build.status().unwrap().success());
        let result = Command::new(exe)
            .stdin(fs::File::open(&input).unwrap())
            .output()
            .unwrap();
        assert!(result.status.success());
        result.stdout
    });
    assert!(clang == gcc, "host compilers disagree");
    clang
}

#[test]
fn ordered_constants_and_ram_operands_match_hosts() {
    let dir = std::env::temp_dir().join(format!("cc8b-order-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for bits in [8, 16, 32] {
        let cases = corpus(bits);
        let width = bits as usize / 8;
        for signed in [false, true] {
            let ty = format!("{}int{bits}_t", if signed { "" } else { "u" });
            let prefix = ty.trim_end_matches("_t").to_uppercase();
            let checks = comparisons(bits, signed);
            let len = 2 * checks.len();
            // Volatile inputs keep the branch independent of the prior result.
            let mut source = format!(
                "#include <stdint.h>\n#define HI {prefix}_MAX\n#define LO {prefix}_MIN\n\
                volatile {ty} x,y; uint8_t values[{len}]; void check(void) {{\n"
            );
            for (i, expr) in checks.iter().enumerate() {
                let v = 2 * i;
                let b = v + 1;
                source.push_str(&format!(
                    "values[{v}]=({expr}); if({expr}) values[{b}]=42; else values[{b}]=93;\n"
                ));
            }
            source.push_str("}\n");
            let expected = host(&dir, &source, &cases);
            assert_eq!(expected.len(), cases.len() * len);
            let program = c99::compile(&source, &[], &[], true).unwrap();
            for target in ["6502", "z80"] {
                let bin = dir.join("check.bin");
                if target == "6502" {
                    c99::link::build(&c99::backend::emit(&program).unwrap(), &bin, &program.roots)
                        .unwrap();
                } else {
                    z80::link::build(&z80::backend::emit(&program).unwrap(), &bin, &program.roots)
                        .unwrap();
                }
                execute(&bin, target, &ty, width, &checks, &cases, &expected);
            }
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

fn execute(
    bin: &Path,
    target: &str,
    ty: &str,
    width: usize,
    checks: &[&str],
    cases: &[(u32, u32)],
    expected: &[u8],
) {
    let len = 2 * checks.len();
    let json = fs::read_to_string(bin.with_extension("json")).unwrap();
    let field = |key: &str| {
        let (_, rest) = json.split_once(&format!("\"{key}\": ")).unwrap();
        rest.split_once(',').unwrap().0.parse::<u16>().unwrap()
    };
    let labels = fs::read_to_string(bin.with_extension("lbl")).unwrap();
    let symbols: BTreeMap<_, _> = labels
        .lines()
        .map(|s| {
            let mut parts = s.split_whitespace();
            let addr = usize::from_str_radix(parts.nth(1).unwrap(), 16).unwrap();
            (parts.next().unwrap().trim_start_matches('.'), addr)
        })
        .collect();
    let image = fs::read(bin).unwrap();
    let entry = symbols["check"] as u16;
    let (a, b, out) = (symbols["x"], symbols["y"], symbols["values"]);
    let (origin, ram, size) = (
        field("rom_origin"),
        field("ram_origin"),
        field("ram_bytes") as usize,
    );
    let mut mos = support::Cpu::new(&image, origin);
    mos.allow_user_memory(ram, size).unwrap();
    let mut zilog = z80_support::Cpu::new(&image, origin);
    zilog.allow_memory(ram, size);
    for (&(x, y), answer) in cases.iter().zip(expected.chunks_exact(len)) {
        let memory = if target == "6502" {
            &mut mos.memory
        } else {
            &mut zilog.memory
        };
        memory[a..a + width].copy_from_slice(&x.to_le_bytes()[..width]);
        memory[b..b + width].copy_from_slice(&y.to_le_bytes()[..width]);
        memory[out..out + len].fill(0xcc);
        let memory = if target == "6502" {
            mos.call(entry, &[]).unwrap();
            &mos.memory
        } else {
            zilog.call(entry).unwrap();
            &zilog.memory
        };
        if let Some(i) = memory[out..out + len]
            .iter()
            .zip(answer)
            .position(|(a, b)| a != b)
        {
            panic!(
                "{target} {ty} x={x:#x} y={y:#x} {} slot {i}: got {} expected {}",
                checks[i / 2],
                memory[out + i],
                answer[i]
            );
        }
    }
}
