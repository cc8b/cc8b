//! Exercise size sharing on both real linked images, including volatile I/O,
//! byte argument wrapping and the cost of calls and returns.
mod support;
mod z80_support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

fn source() -> String {
    let mut c = String::from("#include <stdint.h>\nvolatile uint8_t port[4];\n");
    // The second store to port[1] is observable even though its value is
    // unchanged. Distinct return values keep the four entry points separate.
    for index in 0..4 {
        c.push_str(&format!(
            "uint8_t output{index}(void) {{
                uint8_t value = port[0];
                port[1] = value;
                port[2] = value;
                port[1] = value;
                port[3] = value;
                if (value < 173u) return {}u;
                return {}u;
            }}\n",
            index + 1,
            index + 5
        ));
    }
    c
}

fn field(manifest: &str, name: &str) -> usize {
    manifest
        .lines()
        .find_map(|line| line.trim().strip_prefix(&format!("\"{name}\": ")))
        .unwrap_or_else(|| panic!("missing field {name}"))
        .trim_end_matches(',')
        .parse()
        .unwrap()
}

struct Image {
    bytes: Vec<u8>,
    origin: u16,
    ram: u16,
    ram_len: usize,
    symbols: BTreeMap<String, u16>,
    asm: String,
    stack: usize,
}

fn compile(dir: &Path, target: &str, outline: bool, entry: Option<&str>) -> Image {
    let file = dir.join(format!("{target}-{outline}.bin"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cc8b"));
    cmd.args(["--whole-program", "--target", target, "-O1", "--link"]);
    if outline {
        cmd.arg("--outline");
    }
    if let Some(name) = entry {
        cmd.args(["--entry", name]);
    }
    let output = cmd
        .arg(dir.join("io.c"))
        .arg("-o")
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let manifest = fs::read_to_string(file.with_extension("json")).unwrap();
    let bytes = fs::read(&file).unwrap();
    // This fixture has no constants or initializers. The complete binary
    // includes all emitted leaves, even ones placed after the entry points.
    assert_eq!(bytes.len(), field(&manifest, "code_bytes"));
    let symbols = fs::read_to_string(file.with_extension("lbl"))
        .unwrap()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            if fields.next()? != "al" {
                return None;
            }
            let addr = u16::from_str_radix(fields.next()?, 16).ok()?;
            Some((fields.next()?.trim_start_matches('.').to_string(), addr))
        })
        .collect();
    Image {
        bytes,
        symbols,
        origin: field(&manifest, "rom_origin") as u16,
        ram: field(&manifest, "bss_origin") as u16,
        ram_len: field(&manifest, "bss_bytes"),
        asm: fs::read_to_string(file.with_extension("asm")).unwrap(),
        stack: if target == "z80" {
            field(&manifest, "stack_required")
        } else {
            0
        },
    }
}

enum Runner {
    Mos(support::Cpu),
    Z80(z80_support::Cpu),
}

impl Runner {
    fn new(target: &str, image: &Image) -> Self {
        if target == "z80" {
            let mut cpu = z80_support::Cpu::new(&image.bytes, image.origin);
            cpu.allow_memory(image.ram, image.ram_len);
            cpu.trace(image.symbols["port"], 4);
            Self::Z80(cpu)
        } else {
            let mut cpu = support::Cpu::new(&image.bytes, image.origin);
            cpu.allow_user_memory(image.ram, image.ram_len).unwrap();
            cpu.trace_user_memory(true);
            Self::Mos(cpu)
        }
    }

    fn memory(&mut self) -> &mut [u8] {
        match self {
            Self::Mos(cpu) => &mut cpu.memory,
            Self::Z80(cpu) => &mut cpu.memory,
        }
    }

    fn check(&mut self, image: &Image, index: u8, value: u8) -> (usize, u64) {
        use support::MemoryAccess::{Read, Write};
        let port = image.symbols["port"];
        let range = port..port + 4;
        let window = usize::from(port)..usize::from(port) + 4;
        let entry = image.symbols[&format!("output{index}")];
        let result = usize::from(image.symbols[&format!("output{index}__result")]);
        self.memory()[window.clone()].fill(!value);
        self.memory()[usize::from(port)] = value;
        self.memory()[result] = 0xa5;
        let write = |offset: u16| Write {
            address: port + offset,
            value,
        };
        let expected = [
            Read {
                address: port,
                value,
            },
            write(1),
            write(2),
            write(1),
            write(3),
        ];
        let cost = match self {
            Self::Mos(cpu) => {
                let (_, instructions) = cpu.call(entry, &[]).unwrap();
                let trace: Vec<_> = cpu
                    .memory_accesses()
                    .iter()
                    .copied()
                    .filter(|op| match op {
                        Read { address, .. } | Write { address, .. } => range.contains(address),
                    })
                    .collect();
                assert_eq!(trace, expected);
                (instructions, cpu.last_cycles())
            }
            Self::Z80(cpu) => {
                cpu.call(entry).unwrap();
                let trace: Vec<_> = cpu
                    .accesses
                    .iter()
                    .map(|&op| match op {
                        z80_support::Access::Read { address, value } => Read { address, value },
                        z80_support::Access::Write { address, value } => Write { address, value },
                    })
                    .collect();
                assert_eq!(trace, expected);
                (cpu.steps, cpu.cycles)
            }
        };
        assert_eq!(&self.memory()[window], &[value; 4]);
        let answer = index + if value < 173 { 1 } else { 5 };
        assert_eq!(self.memory()[result], answer);
        cost
    }
}

#[test]
fn shared_volatile_leaf_preserves_flags_and_pays_one_call_per_entry() {
    let dir = std::env::temp_dir().join(format!("cc8b-outline-cost-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("io.c"), source()).unwrap();
    for (target, call, branch, overhead, unit) in [
        ("6502", "jsr __eb_outline_", "bcs ", 12, "cycles"),
        ("z80", "call __eb_z80_outline_", "jr nc,", 27, "T-states"),
    ] {
        let plain = compile(&dir, target, false, None);
        let shared = compile(&dir, target, true, None);
        assert!(shared.bytes.len() < plain.bytes.len());
        assert!(!plain.asm.contains(call));
        assert_eq!(shared.asm.matches(call).count(), 4, "{}", shared.asm);
        // CMP or CP runs in the leaf. The very next instruction in each
        // caller must consume its carry, testing both outcomes after return.
        let code: Vec<_> = shared.asm.lines().map(str::trim).collect();
        for pair in code.windows(2).filter(|pair| pair[0].starts_with(call)) {
            assert!(pair[1].starts_with(branch), "{target}: {pair:?}");
        }
        if target == "z80" {
            assert_eq!(shared.stack, plain.stack + 2);
        }
        // STA zp / RTS is already three bytes. The flat 6502 build keeps
        // it inline. The Z80 store and RET share a tail close enough
        // for a two-byte JR (12 T-states) from every caller.
        let tail = if target == "6502" {
            "jmp __eb_outline_"
        } else {
            "jr __eb_z80_outline_"
        };
        let (tails, extra_steps, tail_cost) = if target == "6502" {
            (0, 2, 0)
        } else {
            (8, 3, 12)
        };
        assert_eq!(shared.asm.matches(tail).count(), tails, "{}", shared.asm);
        let overhead = overhead + tail_cost;
        let mut a = Runner::new(target, &plain);
        let mut b = Runner::new(target, &shared);
        let mut steps = [0; 2];
        let mut clocks = [0; 2];
        for index in 0..4 {
            for value in 0..=255 {
                let base = a.check(&plain, index, value);
                let size = b.check(&shared, index, value);
                assert_eq!(
                    size,
                    (base.0 + extra_steps, base.1 + overhead),
                    "{target} output{index}({value})"
                );
                steps[0] += base.0;
                steps[1] += size.0;
                clocks[0] += base.1;
                clocks[1] += size.1;
            }
        }
        eprintln!(
            "{target} over 1024 calls: {} -> {} code bytes, {} -> {} instructions, \
             {} -> {} {unit} (+{extra_steps} instructions and +{overhead} {unit} per entry)",
            plain.bytes.len(),
            shared.bytes.len(),
            steps[0],
            steps[1],
            clocks[0],
            clocks[1]
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn merged_private_functions_preserve_offsets_and_wrapping_inputs() {
    let dir = std::env::temp_dir().join(format!("cc8b-private-banks-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut c = String::from("#include <stdint.h>\nvolatile uint8_t port[4];\nuint8_t regs[32];\n");
    for bank in 0..4 {
        c.push_str(&format!(
            "static void publish{bank}(uint8_t v) {{ port[{bank}] = v; }}\n\
             static void update{bank}(uint8_t v) {{\n"
        ));
        for i in 0..8 {
            c.push_str(&format!("regs[{}] ^= (uint8_t)(v + {i}u);\n", 8 * bank + i));
        }
        c.push_str(&format!("publish{bank}(regs[{}]); }}\n", 8 * bank + 7));
    }
    c.push_str(
        "void tick(void) {
            uint8_t v = port[0];
            update0(v); update1(v + 1u); update2(v + 2u); update3(v + 3u);
        }",
    );
    fs::write(dir.join("io.c"), c).unwrap();

    for target in ["6502", "z80"] {
        let plain = compile(&dir, target, false, Some("tick"));
        let shared = compile(&dir, target, true, Some("tick"));
        let bodies = |image: &Image| {
            image
                .asm
                .lines()
                .filter(|s| s.starts_with("__eb_fn_update"))
                .count()
        };
        // The flat MOS speed backend folds the four unique sites into
        // tick. The Z80 retains each body. Check both complete executions.
        assert_eq!(bodies(&plain), if target == "6502" { 0 } else { 4 });
        assert_eq!(bodies(&shared), 1);
        assert!(shared.bytes.len() < plain.bytes.len());
        for image in [&plain, &shared] {
            let mut cpu = Runner::new(target, image);
            let port = usize::from(image.symbols["port"]);
            let regs = usize::from(image.symbols["regs"]);
            let entry = image.symbols["tick"];
            for input in 0..=u8::MAX {
                cpu.memory()[port] = input;
                let mut expected = std::array::from_fn::<_, 32, _>(|i| (i * 7) as u8);
                cpu.memory()[regs..regs + 32].copy_from_slice(&expected);
                match &mut cpu {
                    Runner::Mos(m) => {
                        m.call(entry, &[]).unwrap();
                    }
                    Runner::Z80(m) => {
                        m.call(entry).unwrap();
                    }
                }
                for (index, byte) in expected.iter_mut().enumerate() {
                    *byte ^= input.wrapping_add((index / 8 + index % 8) as u8);
                }
                assert_eq!(
                    &cpu.memory()[regs..regs + 32],
                    &expected,
                    "{target} {input}"
                );
                for bank in 0..4 {
                    assert_eq!(cpu.memory()[port + bank], expected[8 * bank + 7]);
                }
            }
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
