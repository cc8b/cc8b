//! Independent linked-size and execution checks for 6502 switch selection.
//! Segment padding is real ROM: a smaller CODE+RODATA sum is not sufficient.
mod support;
use eightbit_c::c99::{self, ir::*};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
use support::Cpu;

static NEXT: AtomicUsize = AtomicUsize::new(0);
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
    labels: BTreeMap<String, u16>,
    code: usize,
    rodata: usize,
    rom: usize,
    assembly: String,
    directory: PathBuf,
}
impl Native {
    fn new(program: &Program, switches: bool, outline: bool) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/switch-review-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).unwrap();
        let assembly = c99::backend::emit_with_options(
            program,
            c99::backend::EmitOptions {
                switch_tables: switches,
                outline,
                ..Default::default()
            },
        )
        .unwrap();
        let path = directory.join("program.bin");
        c99::link::build(&assembly, &path, &program.roots).unwrap();
        let manifest = fs::read_to_string(path.with_extension("json")).unwrap();
        let origin = field(&manifest, "rom_origin");
        let image = fs::read(&path).unwrap();
        let rom = image.len();
        assert_eq!(rom, field(&manifest, "rom_bytes"));
        let mut cpu = Cpu::new(&image, origin as u16);
        cpu.allow_user_memory(0x200, origin - 0x200).unwrap();
        cpu.memory[0x200..origin].fill(0);
        let data = fs::read(path.with_extension("data.bin")).unwrap();
        let data_origin = field(&manifest, "ram_origin");
        cpu.memory[data_origin..data_origin + data.len()].copy_from_slice(&data);
        let labels = fs::read_to_string(path.with_extension("lbl"))
            .unwrap()
            .lines()
            .filter_map(|line| {
                let parts: Vec<_> = line.split_whitespace().collect();
                (parts.len() == 3 && parts[0] == "al").then(|| {
                    (
                        parts[2].trim_start_matches('.').into(),
                        u16::from_str_radix(parts[1], 16).unwrap(),
                    )
                })
            })
            .collect();
        Self {
            cpu,
            labels,
            code: field(&manifest, "code_bytes"),
            rodata: field(&manifest, "rodata_bytes"),
            rom,
            assembly,
            directory,
        }
    }
    fn call(&mut self, key: u8) -> u16 {
        self.call_pair(key, 0)
    }
    fn call_pair(&mut self, key: u8, flag: u8) -> u16 {
        self.cpu.memory[usize::from(self.labels["dispatch__arg0"])] = key;
        if let Some(&at) = self.labels.get("dispatch__arg1") {
            self.cpu.memory[usize::from(at)] = flag;
        }
        self.cpu.call(self.labels["dispatch"], &[]).unwrap();
        let at = usize::from(self.labels["dispatch__result"]);
        u16::from_le_bytes([self.cpu.memory[at], self.cpu.memory[at + 1]])
    }
}

fn value(function: &mut Function, ty: ValueType) -> usize {
    let id = function.values.len();
    function.values.push(ty);
    id
}
fn constant(function: &mut Function, ty: ValueType, literal: u32) -> usize {
    let dst = value(function, ty);
    function.instructions.push(Inst::Const {
        dst,
        value: literal,
    });
    dst
}
fn binary(function: &mut Function, ty: ValueType, op: Binary, lhs: usize, rhs: usize) -> usize {
    let dst = value(function, ty);
    function
        .instructions
        .push(Inst::Binary { dst, op, lhs, rhs });
    dst
}
fn alias_program(count: usize) -> (Program, Vec<usize>) {
    let mut function = Function {
        name: "dispatch".into(),
        params: vec![0, 1],
        return_type: Some(ValueType::WORD),
        locals: (0..2)
            .map(|id| Local {
                name: format!("arg{id}"),
                size: 1,
                alignment: 1,
                volatile: false,
            })
            .collect(),
        values: vec![
            ValueType::WORD,
            ValueType::WORD,
            ValueType::BYTE,
            ValueType::BYTE,
            ValueType::WORD,
        ],
        instructions: vec![
            Inst::Address {
                dst: 0,
                address: Address::Local(0),
            },
            Inst::Address {
                dst: 1,
                address: Address::Local(1),
            },
            Inst::Load {
                dst: 2,
                address: 1,
                volatile: true,
            },
            Inst::Load {
                dst: 3,
                address: 0,
                volatile: true,
            },
            Inst::Cast {
                dst: 4,
                src: 3,
                boolean: false,
            },
        ],
    };
    let live = binary(&mut function, ValueType::BYTE, Binary::Xor, 3, 2);
    let mut extra = Vec::new();
    for index in 0..count {
        let c = constant(&mut function, ValueType::BYTE, ((index + 1) * 17) as u32);
        extra.push(binary(&mut function, ValueType::BYTE, Binary::Add, 2, c));
    }
    for key in 0..16usize {
        let c = constant(&mut function, ValueType::WORD, key as u32);
        let condition = binary(&mut function, ValueType::BYTE, Binary::Eq, 4, c);
        function.instructions.extend([
            Inst::Branch {
                condition,
                yes: 100 + key,
                no: 200 + key,
            },
            Inst::Label(200 + key),
        ]);
    }
    function.instructions.push(Inst::Jump(300));
    for key in 0..=16usize {
        function
            .instructions
            .push(Inst::Label(if key == 16 { 300 } else { 100 + key }));
        let c = constant(
            &mut function,
            ValueType::BYTE,
            if key == 16 { 199 } else { (key * 7 + 3) as u32 },
        );
        let mut result = binary(&mut function, ValueType::BYTE, Binary::Xor, c, live);
        for &operand in &extra {
            result = binary(&mut function, ValueType::BYTE, Binary::Xor, result, operand);
        }
        let word = value(&mut function, ValueType::WORD);
        function.instructions.extend([
            Inst::Cast {
                dst: word,
                src: result,
                boolean: false,
            },
            Inst::Return(Some(word)),
        ]);
    }
    (
        Program {
            objects: vec![],
            functions: vec![function],
            roots: vec!["dispatch".into()],
        },
        extra,
    )
}

#[test]
fn a_reused_byte_ancestor_slot_cannot_replace_the_live_promoted_selector() {
    let mut selected = None;
    for count in 1..=12 {
        let (program, extra) = alias_program(count);
        let assembly = c99::backend::emit(&program).unwrap();
        let slot = |id| {
            assembly.lines().find_map(|line| {
                line.strip_prefix(&format!("dispatch__value{id} = __eb_frames + "))
                    .map(str::to_owned)
            })
        };
        let Some(ancestor) = slot(3) else {
            continue;
        };
        if extra.iter().any(|&id| slot(id).as_ref() == Some(&ancestor)) {
            selected = Some((program, count));
            break;
        }
    }
    let (program, count) =
        selected.expect("corpus must overwrite the dead byte ancestor's physical storage");
    for outline in [false, true] {
        let mut off = Native::new(&program, false, outline);
        let mut on = Native::new(&program, true, outline);
        assert!(
            on.assembly.contains("jmp (__eb_dst)"),
            "fixture must exercise selected table dispatch"
        );
        for key in 0..=255u8 {
            for flag in [0u8, 1, 127, 255] {
                let mut expected = if key < 16 { key * 7 + 3 } else { 199 } ^ key ^ flag;
                for index in 0..count {
                    expected ^= flag.wrapping_add(((index + 1) * 17) as u8);
                }
                assert_eq!(off.call_pair(key, flag), u16::from(expected));
                assert_eq!(on.call_pair(key, flag), u16::from(expected));
            }
        }
    }
}

/// Keep the prefix store observable by loading its value in every case. Modes
/// distinguish real local objects, bounds, volatility, and a deferred ancestor.
fn prefix_store_program(mode: u8) -> Program {
    let (mut program, _) = alias_program(0);
    let f = &mut program.functions[0];
    f.locals.push(Local {
        name: "buffer".into(),
        size: 4,
        alignment: 1,
        volatile: mode == 6,
    });
    if mode == 3 {
        let Inst::Load { volatile, .. } = &mut f.instructions[3] else {
            unreachable!()
        };
        *volatile = false;
    }
    let byte_store = matches!(mode, 3 | 4);
    let width = if byte_store {
        ValueType::BYTE
    } else {
        ValueType::WORD
    };
    let base = value(f, ValueType::WORD);
    let offset = value(f, ValueType::WORD);
    let address = value(f, ValueType::WORD);
    let stored = value(f, width);
    let prefix = [
        Inst::Address {
            dst: base,
            address: Address::Local(if byte_store { 0 } else { 2 }),
        },
        Inst::Const {
            dst: offset,
            value: if mode == 1 { 3 } else { u32::from(!byte_store) },
        },
        Inst::Binary {
            dst: address,
            op: if mode == 2 { Binary::Sub } else { Binary::Add },
            lhs: base,
            rhs: offset,
        },
        Inst::Const {
            dst: stored,
            value: if byte_store { 99 } else { 0x1234 },
        },
        Inst::Store {
            address,
            src: stored,
            volatile: mode == 5,
        },
    ];
    let at = f
        .instructions
        .iter()
        .position(|i| matches!(i, Inst::Binary { op: Binary::Eq, .. }))
        .unwrap()
        - 1;
    f.instructions.splice(at..at, prefix);
    let old = std::mem::take(&mut f.instructions);
    for inst in old {
        if let Inst::Return(Some(result)) = inst {
            let captured = value(f, width);
            f.instructions.push(Inst::Load {
                dst: captured,
                address,
                volatile: mode == 6,
            });
            let word = if byte_store {
                let word = value(f, ValueType::WORD);
                f.instructions.push(Inst::Cast {
                    dst: word,
                    src: captured,
                    boolean: false,
                });
                word
            } else {
                captured
            };
            let result = binary(f, ValueType::WORD, Binary::Add, result, word);
            f.instructions.push(Inst::Return(Some(result)));
        } else {
            f.instructions.push(inst);
        }
    }
    program
}

#[test]
fn prefix_stores_require_bounded_local_objects_and_preserved_snapshot_backing() {
    for mode in 0..7u8 {
        let program = prefix_store_program(mode);
        for outline in [false, true] {
            let mut off = Native::new(&program, false, outline);
            let mut on = Native::new(&program, true, outline);
            assert_eq!(
                on.assembly.contains("jmp (__eb_dst)"),
                matches!(mode, 0 | 4),
                "prefix store mode{mode} outline{outline}"
            );
            assert!(on.rom <= off.rom && on.code <= off.code);
            // Out-of-object addresses are deliberately rejected; do not assign
            // C semantics to their native memory beyond checking the guard.
            if matches!(mode, 1 | 2) {
                continue;
            }
            for key in 0..=255u8 {
                for flag in [0u8, 1, 127, 255] {
                    let byte = (if key < 16 { key * 7 + 3 } else { 199 }) ^ key ^ flag;
                    let expected =
                        u16::from(byte) + if matches!(mode, 3 | 4) { 99 } else { 0x1234 };
                    assert_eq!(off.call_pair(key, flag), expected, "control mode{mode}");
                    assert_eq!(on.call_pair(key, flag), expected, "table mode{mode}");
                }
            }
        }
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

#[test]
fn aligned_constants_and_outlining_cannot_turn_switch_selection_into_rom_growth() {
    let mut tables_kept = 0;
    let mut padded_images = 0;
    for cases in [6usize, 8, 10, 12] {
        let arms = (0..cases)
            .map(|key| format!("case {key}:return {};", (key * 71) ^ 0xa5))
            .collect::<String>();
        let source = format!("#include <stdint.h>\nuint16_t dispatch(uint8_t key){{switch(key){{{arms}default:return 777;}}}}");
        for alignment in [1u8, 2, 8, 32, 128] {
            let mut program = c99::compile(&source, &[], &[], false).unwrap();
            // This constant need not be referenced to participate in layout;
            // the native emitter receives an already retained IR object.
            program.objects.push(Object {
                placement: Default::default(),
                name: "aligned".into(),
                data: vec![77],
                relocations: vec![],
                read_only: true,
                alignment,
            });
            for outline in [false, true] {
                let mut off = Native::new(&program, false, outline);
                let mut on = Native::new(&program, true, outline);
                assert!(
                    on.code <= off.code,
                    "cases{cases} align{alignment} outline{outline}: CODE {} -> {}",
                    off.code,
                    on.code
                );
                assert!(on.rom <= off.rom, "cases{cases} align{alignment} outline{outline}: ROM {} -> {} (CODE {} -> {}, RODATA {} -> {})", off.rom, on.rom, off.code, on.code, off.rodata, on.rodata);
                tables_kept += usize::from(on.assembly.contains("jmp (__eb_dst)"));
                padded_images += usize::from(off.rom > off.code + off.rodata);
                for key in 0..=255u8 {
                    let expected = if usize::from(key) < cases {
                        (u16::from(key) * 71) ^ 0xa5
                    } else {
                        777
                    };
                    assert_eq!(off.call(key), expected);
                    assert_eq!(on.call(key), expected);
                }
            }
        }
    }
    assert!(tables_kept > 0, "profitable tables must still be selected");
    assert!(
        padded_images > 0,
        "the corpus must exercise actual linker padding"
    );
}
