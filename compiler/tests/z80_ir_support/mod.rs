//! Test-only native linker/CPU and host-compiler helpers shared by independent
//! optimization corpora. Every generated program uses the ordinary public API.
#![allow(dead_code)]
use crate::z80_support::Cpu;
use eightbit_c::{c99, z80};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
static NEXT: AtomicUsize = AtomicUsize::new(0);
fn directory() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "z80-ir-{}-{}",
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
pub struct Native {
    pub cpu: Cpu,
    pub labels: BTreeMap<String, u16>,
    widths: BTreeMap<String, Vec<usize>>,
    results: BTreeMap<String, usize>,
    pub code: usize,
    pub bss: usize,
    pub dir: PathBuf,
}
impl Native {
    pub fn program(p: &c99::ir::Program, options: z80::backend::EmitOptions) -> Self {
        Self::with_profile(p, options, &Default::default())
    }

    pub fn with_profile(
        p: &c99::ir::Program,
        options: z80::backend::EmitOptions,
        profile: &eightbit_c::profile::Profile,
    ) -> Self {
        let assembly = z80::backend::emit_with_profile(p, options, profile)
            .unwrap()
            .assembly;
        let dir = directory();
        let binary = dir.join("program.bin");
        z80::link::build(&assembly, &binary, &p.roots).unwrap();
        let manifest = fs::read_to_string(binary.with_extension("json")).unwrap();
        let mut cpu = Cpu::new(
            &fs::read(&binary).unwrap(),
            field(&manifest, "rom_origin") as u16,
        );
        let origin = field(&manifest, "ram_origin");
        let length = field(&manifest, "ram_bytes");
        cpu.allow_memory(origin as u16, length);
        cpu.memory[origin..origin + length].fill(0);
        let data = fs::read(binary.with_extension("data.bin")).unwrap();
        let start = field(&manifest, "data_origin");
        cpu.memory[start..start + data.len()].copy_from_slice(&data);
        let labels = fs::read_to_string(binary.with_extension("lbl"))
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
        let widths = p
            .functions
            .iter()
            .map(|f| {
                (
                    f.name.clone(),
                    f.params
                        .iter()
                        .map(|&p| f.locals[p].size as usize)
                        .collect(),
                )
            })
            .collect();
        let results = p
            .functions
            .iter()
            .map(|f| (f.name.clone(), f.return_type.map_or(0, |t| t.size as usize)))
            .collect();
        Self {
            cpu,
            labels,
            widths,
            results,
            code: field(&manifest, "code_bytes"),
            bss: field(&manifest, "bss_bytes"),
            dir,
        }
    }
    pub fn args(&mut self, name: &str, args: &[u32]) {
        for (i, (&value, &width)) in args.iter().zip(&self.widths[name]).enumerate() {
            let at = self.labels[&format!("{name}__arg{i}")] as usize;
            self.cpu.memory[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
        }
    }
    pub fn call(&mut self, name: &str, args: &[u32]) -> u32 {
        self.args(name, args);
        self.cpu
            .call(self.labels[name])
            .unwrap_or_else(|e| panic!("{name}{args:?}: {e}; {}", self.dir.display()));
        self.result(name)
    }
    pub fn result(&self, name: &str) -> u32 {
        let width = self.results[name];
        if width == 0 {
            return 0;
        }
        let at = self.labels[&format!("{name}__result")] as usize;
        let mut out = [0; 4];
        out[..width].copy_from_slice(&self.cpu.memory[at..at + width]);
        u32::from_le_bytes(out)
    }
    pub fn data(&self, name: &str, size: usize) -> &[u8] {
        let at = self.labels[name] as usize;
        &self.cpu.memory[at..at + size]
    }
    pub fn region(&mut self, name: &str, size: usize) -> &mut [u8] {
        let at = self.labels[name] as usize;
        &mut self.cpu.memory[at..at + size]
    }
    pub fn hand(&mut self, source: &str, origin: u16) -> usize {
        let path = self.dir.join(format!("hand-{origin}.asm"));
        let binary = path.with_extension("bin");
        fs::write(&path, source).unwrap();
        let r = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
            .arg("--bin")
            .arg(&path)
            .arg(&binary)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let image = fs::read(binary).unwrap();
        self.cpu.add_code(&image, origin);
        image.len()
    }
    pub fn size(&self, name: &str) -> usize {
        let start = self.labels[&format!("__eb_fn_{name}")];
        let end = self
            .labels
            .iter()
            .filter(|(n, a)| n.starts_with("__eb_fn_") && **a > start)
            .map(|(_, a)| *a)
            .min()
            .unwrap_or(self.labels["__cc8b_code_end"]);
        (end - start) as usize
    }
}
pub fn hosts(source: &str, expected: &[u8]) {
    let dir = directory();
    let path = dir.join("host.c");
    fs::write(&path, source).unwrap();
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|c| {
            Command::new(c).arg("--version").output().is_ok_and(|r| {
                r.status.success() && !String::from_utf8_lossy(&r.stdout).contains("clang")
            })
        })
        .expect("GNU GCC required");
    for (i, cc) in ["clang", gcc].into_iter().enumerate() {
        let binary = dir.join(format!("host{i}"));
        let r = Command::new(cc)
            .args(["-std=c99", "-O2", "-I"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
            .arg(&path)
            .arg("-o")
            .arg(&binary)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let r = Command::new(binary).output().unwrap();
        assert!(r.status.success());
        assert_eq!(r.stdout, expected, "host {cc}");
    }
}

pub struct IrBuilder {
    pub values: Vec<c99::ir::ValueType>,
    pub instructions: Vec<c99::ir::Inst>,
    pub parameters: Vec<c99::ir::Local>,
}
impl IrBuilder {
    pub fn new(parameter_sizes: &[u16]) -> Self {
        Self {
            values: vec![],
            instructions: vec![],
            parameters: parameter_sizes
                .iter()
                .enumerate()
                .map(|(i, &size)| c99::ir::Local {
                    name: format!("arg{i}"),
                    size,
                    alignment: 1,
                    volatile: false,
                })
                .collect(),
        }
    }
    pub fn value(
        &mut self,
        ty: c99::ir::ValueType,
        instruction: impl FnOnce(usize) -> c99::ir::Inst,
    ) -> usize {
        let dst = self.values.len();
        self.values.push(ty);
        self.instructions.push(instruction(dst));
        dst
    }
    pub fn address(&mut self, address: c99::ir::Address) -> usize {
        self.value(c99::ir::ValueType::WORD, |dst| c99::ir::Inst::Address {
            dst,
            address,
        })
    }
    pub fn global(&mut self, name: &str) -> usize {
        self.address(c99::ir::Address::Global(name.into()))
    }
    pub fn constant(&mut self, ty: c99::ir::ValueType, value: u32) -> usize {
        self.value(ty, |dst| c99::ir::Inst::Const { dst, value })
    }
    pub fn load(&mut self, ty: c99::ir::ValueType, address: usize) -> usize {
        self.value(ty, |dst| c99::ir::Inst::Load {
            dst,
            address,
            volatile: false,
        })
    }
    pub fn store(&mut self, address: usize, src: usize) {
        self.instructions.push(c99::ir::Inst::Store {
            address,
            src,
            volatile: false,
        });
    }
    pub fn binary(
        &mut self,
        ty: c99::ir::ValueType,
        op: c99::ir::Binary,
        lhs: usize,
        rhs: usize,
    ) -> usize {
        self.value(ty, |dst| c99::ir::Inst::Binary { dst, op, lhs, rhs })
    }
    pub fn program(mut self, result: usize) -> c99::ir::Program {
        use c99::ir::*;
        self.instructions.push(Inst::Return(Some(result)));
        let params = (0..self.parameters.len()).collect();
        Program {
            objects: ["g", "h", "out"]
                .map(|name| Object {
                    placement: Default::default(),
                    name: name.into(),
                    data: vec![0; 8],
                    relocations: vec![],
                    read_only: false,
                    alignment: 1,
                })
                .to_vec(),
            functions: vec![Function {
                name: "probe".into(),
                params,
                return_type: Some(self.values[result]),
                locals: self.parameters,
                values: self.values,
                instructions: self.instructions,
            }],
            roots: vec!["probe".into()],
        }
    }
}
pub fn scalar(size: u16) -> c99::ir::ValueType {
    c99::ir::ValueType {
        size,
        signed: false,
    }
}
pub fn scalar_mask(size: u16) -> u32 {
    if size == 4 {
        u32::MAX
    } else {
        (1u32 << (size * 8)) - 1
    }
}
pub fn put(n: &mut Native, name: &str, value: u32, size: usize) {
    n.region(name, size)
        .copy_from_slice(&value.to_le_bytes()[..size]);
}
