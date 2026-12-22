//! One instruction description for both directions. An opcode plus its
//! optional ModR/M extension selects an ordered set of operand fields.
use super::*;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Fixed(&'static str), // Named by the opcode itself, e.g. AX in MOV AX,imm16
    Reg(u8),
    Segment,      // ModR/M reg field
    Rm(u8),       // ModR/M r/m field, register or memory
    Mem,          // Memory only, width inferred (LEA, LES, ...)
    FarMem(u8),   // Far indirect branches
    Absolute(u8), // Accumulator MOV without a ModR/M byte
    Imm(u8),
    SignedByte,
    Relative(u8),
    Far(u8),
}
use Field::*;

#[derive(Clone, Debug)]
pub(super) struct Form {
    pub name: &'static str,
    pub opcode: u16, // 0x0fxx denotes the two-byte opcode map
    pub extension: Option<u8>,
    pub fields: Vec<Field>,
    pub wide: bool,
}

impl Form {
    pub fn modrm(&self) -> bool {
        self.extension.is_some() || self.fields.iter().any(|f| matches!(f, Reg(_) | Segment))
    }

    pub fn directional(&self) -> bool {
        self.opcode == 0x8a
            || self.opcode == 0x8b
            || (self.opcode < 0x40 && matches!(self.opcode & 7, 2 | 3))
    }

    pub fn rm_inferred(&self) -> bool {
        self.fields.iter().any(|f| matches!(f, Reg(_) | Segment))
            && !matches!(self.name, "movzx" | "movsx")
    }
}

const CONDITIONS: [&str; 16] = [
    "jo", "jno", "jb", "jae", "je", "jne", "jbe", "ja", "js", "jns", "jp", "jnp", "jl", "jge",
    "jle", "jg",
];
const SETCC: [&str; 16] = [
    "seto", "setno", "setb", "setae", "sete", "setne", "setbe", "seta", "sets", "setns", "setp",
    "setnp", "setl", "setge", "setle", "setg",
];

pub(super) fn all() -> &'static [Form] {
    static FORMS: OnceLock<Vec<Form>> = OnceLock::new();
    FORMS.get_or_init(build)
}

fn build() -> Vec<Form> {
    let mut list = Vec::new();
    for size in [WORD, DWORD] {
        let wide = size == DWORD;
        let reg = regs(size);
        let mut add =
            |name: &'static str, opcode: u16, extension: Option<u8>, fields: Vec<Field>| {
                list.push(Form {
                    name,
                    opcode,
                    extension,
                    fields,
                    wide,
                });
            };
        macro_rules! op {
            ($name:expr,$opcode:expr $(,$arg:expr)*)=>{
                add($name,$opcode,None,vec![$($arg),*])
            };
        }
        macro_rules! group {
            ($name:expr,$opcode:expr,$ext:expr $(,$arg:expr)*)=>{
                add($name,$opcode,Some($ext),vec![$($arg),*])
            };
        }
        // Short forms precede the generic ModR/M forms during assembly.
        for r in 0..8u16 {
            let register = Fixed(reg[r as usize]);
            op!("inc", 0x40 + r, register);
            op!("dec", 0x48 + r, register);
            op!("push", 0x50 + r, register);
            op!("pop", 0x58 + r, register);
            op!("xchg", 0x90 + r, Fixed(reg[0]), register);
            op!("mov", 0xb8 + r, register, Imm(size));
            if !wide {
                op!("mov", 0xb0 + r, Fixed(REG8[r as usize]), Imm(BYTE));
            }
        }
        for (index, name) in SEG.iter().enumerate() {
            let code = [0x06, 0x0e, 0x16, 0x1e, 0x0fa0, 0x0fa8][index];
            op!("push", code, Fixed(name));
            if index != 1 {
                op!("pop", code + 1, Fixed(name));
            }
        }
        for (code, word, dword) in [
            (0x60, "pusha", "pushad"),
            (0x61, "popa", "popad"),
            (0x98, "cbw", "cwde"),
            (0x99, "cwd", "cdq"),
            (0x9c, "pushf", "pushfd"),
            (0x9d, "popf", "popfd"),
            (0xcf, "iret", "iretd"),
        ] {
            op!(if wide { dword } else { word }, code);
        }
        for (code, byte, word, dword) in [
            (0x6c, "insb", "insw", "insd"),
            (0x6e, "outsb", "outsw", "outsd"),
            (0xa4, "movsb", "movsw", "movsd"),
            (0xa6, "cmpsb", "cmpsw", "cmpsd"),
            (0xaa, "stosb", "stosw", "stosd"),
            (0xac, "lodsb", "lodsw", "lodsd"),
            (0xae, "scasb", "scasw", "scasd"),
        ] {
            if !wide {
                op!(byte, code);
            }
            op!(if wide { dword } else { word }, code + 1);
        }

        op!("push", 0x68, Imm(size));
        op!("imul", 0x69, Reg(size), Rm(size), Imm(size));
        op!("push", 0x6a, SignedByte);
        op!("imul", 0x6b, Reg(size), Rm(size), SignedByte);
        op!("bound", 0x62, Reg(size), Mem);
        op!("mov", 0x8c, Rm(size), Segment);
        op!("lea", 0x8d, Reg(size), Mem);
        op!("lar", 0x0f02, Reg(size), Rm(WORD));
        op!("lsl", 0x0f03, Reg(size), Rm(WORD));
        op!("les", 0xc4, Reg(size), Mem);
        op!("lds", 0xc5, Reg(size), Mem);
        op!("lss", 0x0fb2, Reg(size), Mem);
        op!("lfs", 0x0fb4, Reg(size), Mem);
        op!("lgs", 0x0fb5, Reg(size), Mem);
        op!("movzx", 0x0fb6, Reg(size), Rm(BYTE));
        op!("movsx", 0x0fbe, Reg(size), Rm(BYTE));
        if wide {
            op!("movzx", 0x0fb7, Reg(size), Rm(WORD));
            op!("movsx", 0x0fbf, Reg(size), Rm(WORD));
        }
        for (code, name) in [(0x0faf, "imul"), (0x0fbc, "bsf"), (0x0fbd, "bsr")] {
            op!(name, code, Reg(size), Rm(size));
        }
        for (i, name) in ["bt", "bts", "btr", "btc"].into_iter().enumerate() {
            op!(name, 0x0fa3 + 8 * i as u16, Rm(size), Reg(size));
            group!(name, 0x0fba, 4 + i as u8, Rm(size), Imm(BYTE));
        }
        for (name, code) in [("shld", 0x0fa4), ("shrd", 0x0fac)] {
            op!(name, code, Rm(size), Reg(size), Imm(BYTE));
            op!(name, code + 1, Rm(size), Reg(size), Fixed("cl"));
        }

        // Short branches and near branches are separate recipes. Their
        // length is stable between symbol layout and final resolution.
        for (i, name) in CONDITIONS.iter().enumerate() {
            op!(name, 0x0f80 + i as u16, Relative(size));
            if !wide {
                op!(name, 0x70 + i as u16, Relative(BYTE));
                group!(SETCC[i], 0x0f90 + i as u16, 0, Rm(BYTE));
            }
        }
        op!("call", 0xe8, Relative(size));
        op!("jmp", 0xe9, Relative(size));
        op!("call", 0x9a, Far(size));
        op!("jmp", 0xea, Far(size));
        op!("ret", 0xc3);
        op!("ret", 0xc2, Imm(WORD));
        op!("retf", 0xcb);
        op!("retf", 0xca, Imm(WORD));
        op!("enter", 0xc8, Imm(WORD), Imm(BYTE));
        op!("leave", 0xc9);
        group!("pop", 0x8f, 0, Rm(size));
        group!("call", 0xff, 2, Rm(size));
        group!("call", 0xff, 3, FarMem(size));
        group!("jmp", 0xff, 4, Rm(size));
        group!("jmp", 0xff, 5, FarMem(size));
        group!("push", 0xff, 6, Rm(size));

        for w in [BYTE, size] {
            if wide && w == BYTE {
                continue;
            }
            let bit = u16::from(w != BYTE);
            let acc = Fixed(regs(w)[0]);
            op!("in", 0xe4 + bit, acc, Imm(BYTE));
            op!("out", 0xe6 + bit, Imm(BYTE), acc);
            op!("in", 0xec + bit, acc, Fixed("dx"));
            op!("out", 0xee + bit, Fixed("dx"), acc);
            op!("mov", 0xa0 + bit, acc, Absolute(w));
            op!("mov", 0xa2 + bit, Absolute(w), acc);
            op!("mov", 0x88 + bit, Rm(w), Reg(w));
            op!("mov", 0x8a + bit, Reg(w), Rm(w));
            group!("mov", 0xc6 + bit, 0, Rm(w), Imm(w));
            op!("xchg", 0x86 + bit, Rm(w), Reg(w));
            op!("test", 0x84 + bit, Rm(w), Reg(w));
            op!("test", 0xa8 + bit, acc, Imm(w));
            group!("test", 0xf6 + bit, 0, Rm(w), Imm(w));
            group!("inc", 0xfe + bit, 0, Rm(w));
            group!("dec", 0xfe + bit, 1, Rm(w));
            for (i, name) in ["add", "or", "adc", "sbb", "and", "sub", "xor", "cmp"]
                .into_iter()
                .enumerate()
            {
                let base = (i * 8) as u16;
                op!(name, base + bit, Rm(w), Reg(w));
                op!(name, base + bit + 2, Reg(w), Rm(w));
                op!(name, base + bit + 4, acc, Imm(w));
                group!(name, 0x80 + bit, i as u8, Rm(w), Imm(w));
                if w != BYTE {
                    group!(name, 0x83, i as u8, Rm(w), SignedByte);
                }
            }
            for (i, name) in ["not", "neg", "mul", "imul", "div", "idiv"]
                .into_iter()
                .enumerate()
            {
                group!(name, 0xf6 + bit, i as u8 + 2, Rm(w));
            }
            for (i, name) in ["rol", "ror", "rcl", "rcr", "shl", "shr", "", "sar"]
                .into_iter()
                .enumerate()
            {
                if name.is_empty() {
                    continue;
                }
                group!(name, 0xd0 + bit, i as u8, Rm(w), Fixed("1"));
                group!(name, 0xd2 + bit, i as u8, Rm(w), Fixed("cl"));
                group!(name, 0xc0 + bit, i as u8, Rm(w), Imm(BYTE));
            }
        }
    }
    for (opcode, name) in [
        (0x27, "daa"),
        (0x2f, "das"),
        (0x37, "aaa"),
        (0x3f, "aas"),
        (0x90, "nop"),
        (0x9b, "wait"),
        (0x9e, "sahf"),
        (0x9f, "lahf"),
        (0xcc, "int3"),
        (0xce, "into"),
        (0xd7, "xlatb"),
        (0xf4, "hlt"),
        (0xf5, "cmc"),
        (0xf8, "clc"),
        (0xf9, "stc"),
        (0xfa, "cli"),
        (0xfb, "sti"),
        (0xfc, "cld"),
        (0xfd, "std"),
        (0x0f06, "clts"),
    ] {
        list.push(Form {
            name,
            opcode,
            extension: None,
            fields: vec![],
            wide: false,
        });
    }
    for (opcode, name, fields) in [
        (0x8e, "mov", vec![Segment, Rm(WORD)]),
        (0x63, "arpl", vec![Rm(WORD), Reg(WORD)]),
        (0xcd, "int", vec![Imm(BYTE)]),
        (0xd4, "aam", vec![Imm(BYTE)]),
        (0xd5, "aad", vec![Imm(BYTE)]),
        (0xe0, "loopne", vec![Relative(BYTE)]),
        (0xe1, "loope", vec![Relative(BYTE)]),
        (0xe2, "loop", vec![Relative(BYTE)]),
        (0xe3, "jcxz", vec![Relative(BYTE)]),
        (0xeb, "jmp", vec![Relative(BYTE)]),
    ] {
        list.push(Form {
            name,
            opcode,
            extension: None,
            fields,
            wide: false,
        });
    }
    list
}

impl Form {
    /// Some instructions also have a compact encoding without the ModR/M
    /// byte. Preserve the long register form with a mnemonic suffix.
    pub fn has_shorter_form(&self, reg: usize, rm: usize) -> bool {
        match self.opcode {
            0x80 | 0x81 => rm == 0,
            0x87 => reg == 0 || rm == 0,
            0x8f | 0xc6 | 0xc7 => true,
            0xf6 | 0xf7 => reg == 0 && rm == 0,
            0xff => matches!(reg, 0 | 1 | 6),
            _ => false,
        }
    }
    pub fn lockable(&self) -> bool {
        matches!(self.fields.first(), Some(Rm(_)))
            && matches!(
                self.name,
                "add"
                    | "adc"
                    | "and"
                    | "btc"
                    | "btr"
                    | "bts"
                    | "dec"
                    | "inc"
                    | "neg"
                    | "not"
                    | "or"
                    | "sbb"
                    | "sub"
                    | "xor"
                    | "xchg"
            )
    }
}
