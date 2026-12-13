//! Independent native checks for product bounds after signed casts and truncation.
//! The private callee writes all 256 possible byte-indexed pairs.
use eightbit_c::{c99, z80};
#[path = "z80_support/mod.rs"]
mod support;
use c99::ir::*;
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
use support::Cpu;
static NEXT: AtomicUsize = AtomicUsize::new(0);

fn value(f: &mut Function, ty: ValueType) -> usize {
    let id = f.values.len();
    f.values.push(ty);
    id
}
fn constant(f: &mut Function, ty: ValueType, n: u32) -> usize {
    let dst = value(f, ty);
    f.instructions.push(Inst::Const { dst, value: n });
    dst
}
fn address(f: &mut Function, place: Address) -> usize {
    let dst = value(f, ValueType::WORD);
    f.instructions.push(Inst::Address {
        dst,
        address: place,
    });
    dst
}
fn cast(f: &mut Function, ty: ValueType, src: usize) -> usize {
    let dst = value(f, ty);
    f.instructions.push(Inst::Cast {
        dst,
        src,
        boolean: false,
    });
    dst
}
fn binary(f: &mut Function, ty: ValueType, op: Binary, lhs: usize, rhs: usize) -> usize {
    let dst = value(f, ty);
    f.instructions.push(Inst::Binary { dst, op, lhs, rhs });
    dst
}
fn function(name: &str, input: ValueType) -> (Function, usize) {
    let mut f = Function {
        name: name.into(),
        params: vec![0],
        return_type: None,
        locals: vec![Local {
            name: "input".into(),
            size: input.size,
            alignment: 1,
            volatile: false,
        }],
        values: vec![],
        instructions: vec![],
    };
    let pointer = address(&mut f, Address::Local(0));
    let v = value(&mut f, input);
    f.instructions.push(Inst::Load {
        dst: v,
        address: pointer,
        volatile: false,
    });
    (f, v)
}
fn program(input: ValueType, product: ValueType, multiplier: u32) -> Program {
    let (mut f, operand) = function("worker", input);
    let operand = cast(&mut f, product, operand);
    let factor = constant(&mut f, product, multiplier);
    let product_value = binary(&mut f, product, Binary::Mul, operand, factor);
    let scalar_output = address(&mut f, Address::Global("result".into()));
    f.instructions.push(Inst::Store {
        address: scalar_output,
        src: product_value,
        volatile: false,
    });
    let low = cast(&mut f, ValueType::BYTE, product_value);
    let wide = cast(&mut f, ValueType::WORD, low);
    let two = constant(&mut f, ValueType::WORD, 2);
    let index = binary(&mut f, ValueType::WORD, Binary::Mul, wide, two);
    let base = address(&mut f, Address::Global("arena".into()));
    let pointer = binary(&mut f, ValueType::WORD, Binary::Add, base, index);
    let marker = constant(&mut f, ValueType::BYTE, 0x42);
    f.instructions.push(Inst::Store {
        address: pointer,
        src: marker,
        volatile: false,
    });
    let one = constant(&mut f, ValueType::WORD, 1);
    let pointer = binary(&mut f, ValueType::WORD, Binary::Add, pointer, one);
    f.instructions.push(Inst::Store {
        address: pointer,
        src: low,
        volatile: false,
    });
    f.instructions.push(Inst::Return(None));
    let (mut entry, argument) = function("entry", input);
    entry.instructions.extend([
        Inst::Call {
            dst: None,
            function: "worker".into(),
            args: vec![argument],
        },
        Inst::Return(None),
    ]);
    Program {
        objects: vec![
            Object {
                placement: Default::default(),
                name: "arena".into(),
                data: vec![0; 512],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            },
            Object {
                placement: Default::default(),
                name: "result".into(),
                data: vec![0; 4],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            },
        ],
        functions: vec![entry, f],
        roots: vec!["entry".into()],
    }
}
fn field(text: &str, name: &str) -> usize {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&format!("\"{name}\": "))
                .map(|n| n.trim_end_matches(',').parse().unwrap())
        })
        .unwrap()
}
struct Native {
    code: usize,
    cpu: Cpu,
    labels: BTreeMap<String, u16>,
    directory: PathBuf,
}
impl Native {
    fn new(program: &Program, enabled: bool) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/z80-product-review-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).unwrap();
        let assembly = z80::backend::emit_with_options(
            program,
            z80::backend::EmitOptions {
                address_retention: enabled,
                spill_promotion: enabled,
                ..Default::default()
            },
        )
        .unwrap();
        let path = directory.join("program.bin");
        z80::link::build(&assembly, &path, &program.roots).unwrap();
        let manifest = fs::read_to_string(path.with_extension("json")).unwrap();
        let mut cpu = Cpu::new(
            &fs::read(&path).unwrap(),
            field(&manifest, "rom_origin") as u16,
        );
        cpu.allow_memory(
            field(&manifest, "ram_origin") as u16,
            field(&manifest, "ram_bytes"),
        );
        let labels: BTreeMap<String, u16> = fs::read_to_string(path.with_extension("lbl"))
            .unwrap()
            .lines()
            .map(|line| {
                let parts: Vec<_> = line.split_whitespace().collect();
                (
                    parts[2].trim_start_matches('.').into(),
                    u16::from_str_radix(parts[1], 16).unwrap(),
                )
            })
            .collect();
        cpu.trace(labels["arena"], 512);
        cpu.trace(labels["result"], 4);
        Self {
            code: field(&manifest, "code_bytes"),
            cpu,
            labels,
            directory,
        }
    }
    fn execute(&mut self, input: u32, input_width: u16) {
        let at = usize::from(self.labels["entry__arg0"]);
        self.cpu.memory[at..at + usize::from(input_width)]
            .copy_from_slice(&input.to_le_bytes()[..usize::from(input_width)]);
        for (name, len) in [("arena", 512), ("result", 4)] {
            let at = usize::from(self.labels[name]);
            self.cpu.memory[at..at + len].fill(0xa5);
        }
        self.cpu.call(self.labels["entry"]).unwrap();
    }
    fn bytes(&self, name: &str, size: usize) -> &[u8] {
        let at = usize::from(self.labels[name]);
        &self.cpu.memory[at..at + size]
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}
fn mask(width: u16) -> u32 {
    if width == 4 {
        u32::MAX
    } else {
        (1u32 << (width * 8)) - 1
    }
}
fn expected(input: u32, source: ValueType, product: ValueType, multiplier: u32) -> u32 {
    let widened = if source.signed
        && source.size < product.size
        && input & (1u32 << (source.size * 8 - 1)) != 0
    {
        input | !mask(source.size)
    } else {
        input
    };
    widened.wrapping_mul(multiplier) & mask(product.size)
}

#[test]
fn signed_promotions_wrapping_products_zero_and_truncation_keep_every_native_write() {
    let signed_byte = ValueType {
        size: 1,
        signed: true,
    };
    let signed_word = ValueType {
        size: 2,
        signed: true,
    };
    let dword = ValueType {
        size: 4,
        signed: false,
    };
    for (source, product, multiplier) in [
        (ValueType::BYTE, ValueType::WORD, 2),
        (signed_byte, signed_word, 3),
        (signed_byte, signed_byte, 3),
        (signed_byte, signed_word, 0),
        (ValueType::WORD, ValueType::WORD, 257),
        (signed_word, signed_word, 3),
        (dword, dword, 3),
    ] {
        let p = program(source, product, multiplier);
        c99::verify::verify(&p).unwrap();
        let mut old = Native::new(&p, false);
        let mut new = Native::new(&p, true);
        assert!(new.code <= old.code);
        let inputs: Vec<u32> = if source.size <= 2 {
            (0..=mask(source.size)).collect()
        } else {
            vec![
                0,
                1,
                127,
                128,
                255,
                256,
                32767,
                32768,
                65535,
                65536,
                0x5555_5555,
                0x7fff_ffff,
                0x8000_0000,
                u32::MAX,
            ]
        };
        for input in inputs {
            let product_value = expected(input, source, product, multiplier);
            let mut arena = [0xa5u8; 512];
            let index = usize::from(product_value as u8) * 2;
            arena[index] = 0x42;
            arena[index + 1] = product_value as u8;
            let mut scalar = [0xa5u8; 4];
            scalar[..usize::from(product.size)]
                .copy_from_slice(&product_value.to_le_bytes()[..usize::from(product.size)]);
            for native in [&mut old, &mut new] {
                native.execute(input, source.size);
                assert_eq!(
                    native.bytes("arena", 512),
                    arena,
                    "{source:?}*{multiplier}, input{input}"
                );
                assert_eq!(
                    native.bytes("result", 4),
                    scalar,
                    "scalar product {source:?}*{multiplier}, input{input}"
                );
            }
            assert_eq!(old.cpu.accesses, new.cpu.accesses, "public write order");
        }
    }
}
