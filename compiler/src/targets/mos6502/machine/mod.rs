//! Structured NMOS 6502 machine IR, separate from typed C value optimization.
//!
//! Instruction selection produces these records before any assembly text exists.
//! Effects describe registers, flags, memory and control flow. Local peepholes
//! stop at control-flow boundaries; a separate bounded carry analysis follows
//! proven branch edges. Neither pass removes volatile accesses or guesses flags.
use std::fmt::Write;
use std::ops::{BitAnd, BitOr, BitOrAssign, RangeInclusive};

mod carry;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Opcode {
    Lda,
    Ldx,
    Ldy,
    Sta,
    Stx,
    Sty,
    Adc,
    Sbc,
    And,
    Ora,
    Eor,
    Cmp,
    Cpx,
    Cpy,
    Bit,
    Asl,
    Lsr,
    Rol,
    Ror,
    Inc,
    Dec,
    Clc,
    Sec,
    Cld,
    Sed,
    Clv,
    Cli,
    Sei,
    Tax,
    Txa,
    Tay,
    Tya,
    Inx,
    Dex,
    Iny,
    Dey,
    Bcc,
    Bcs,
    Beq,
    Bne,
    Bmi,
    Bpl,
    Bvc,
    Bvs,
    Jmp,
    Jsr,
    Rts,
    Nop,
    Pha,
    Pla,
    Php,
    Plp,
}
impl Opcode {
    pub fn mnemonic(self) -> &'static str {
        use Opcode::*;
        match self {
            Lda => "lda",
            Ldx => "ldx",
            Ldy => "ldy",
            Sta => "sta",
            Stx => "stx",
            Sty => "sty",
            Adc => "adc",
            Sbc => "sbc",
            And => "and",
            Ora => "ora",
            Eor => "eor",
            Cmp => "cmp",
            Cpx => "cpx",
            Cpy => "cpy",
            Bit => "bit",
            Asl => "asl",
            Lsr => "lsr",
            Rol => "rol",
            Ror => "ror",
            Inc => "inc",
            Dec => "dec",
            Clc => "clc",
            Sec => "sec",
            Cld => "cld",
            Sed => "sed",
            Clv => "clv",
            Cli => "cli",
            Sei => "sei",
            Tax => "tax",
            Txa => "txa",
            Tay => "tay",
            Tya => "tya",
            Inx => "inx",
            Dex => "dex",
            Iny => "iny",
            Dey => "dey",
            Bcc => "bcc",
            Bcs => "bcs",
            Beq => "beq",
            Bne => "bne",
            Bmi => "bmi",
            Bpl => "bpl",
            Bvc => "bvc",
            Bvs => "bvs",
            Jmp => "jmp",
            Jsr => "jsr",
            Rts => "rts",
            Nop => "nop",
            Pha => "pha",
            Pla => "pla",
            Php => "php",
            Plp => "plp",
        }
    }
    /// Bridges backend opcode selection to typed records; never parses an
    /// assembly file or infers effects from a formatted instruction string.
    pub fn from_mnemonic(name: &str) -> Option<Self> {
        use Opcode::*;
        Some(match name {
            "lda" => Lda,
            "ldx" => Ldx,
            "ldy" => Ldy,
            "sta" => Sta,
            "stx" => Stx,
            "sty" => Sty,
            "adc" => Adc,
            "sbc" => Sbc,
            "and" => And,
            "ora" => Ora,
            "eor" => Eor,
            "cmp" => Cmp,
            "cpx" => Cpx,
            "cpy" => Cpy,
            "bit" => Bit,
            "asl" => Asl,
            "lsr" => Lsr,
            "rol" => Rol,
            "ror" => Ror,
            "inc" => Inc,
            "dec" => Dec,
            "clc" => Clc,
            "sec" => Sec,
            "cld" => Cld,
            "sed" => Sed,
            "clv" => Clv,
            "cli" => Cli,
            "sei" => Sei,
            "tax" => Tax,
            "txa" => Txa,
            "tay" => Tay,
            "tya" => Tya,
            "inx" => Inx,
            "dex" => Dex,
            "iny" => Iny,
            "dey" => Dey,
            "bcc" => Bcc,
            "bcs" => Bcs,
            "beq" => Beq,
            "bne" => Bne,
            "bmi" => Bmi,
            "bpl" => Bpl,
            "bvc" => Bvc,
            "bvs" => Bvs,
            "jmp" => Jmp,
            "jsr" => Jsr,
            "rts" => Rts,
            "nop" => Nop,
            "pha" => Pha,
            "pla" => Pla,
            "php" => Php,
            "plp" => Plp,
            _ => return None,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Operand {
    Implied,
    Accumulator,
    Immediate(u8),
    /// Link-time bytes of a symbol plus a fixed native byte offset.
    LowByte(String, u16),
    HighByte(String, u16),
    ZeroPage(u8),
    Absolute(u16),
    AbsoluteLabel(String, u16),
    /// Linker-resolved object plus a fixed offset and unsigned Y. The effective
    /// native address may cross a page, so load timing is not statically fixed.
    AbsoluteLabelY(String, u16),
    /// A little-endian zero-page pointer plus unsigned Y, wrapping at 16 bits.
    IndirectY(u8),
    Label(String),
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Instruction {
    pub opcode: Opcode,
    pub operand: Operand,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Directive {
    Cpu6502,
    Segment(String),
    Export(String),
    Import(String),
    Proc(String),
    EndProc,
    /// Initialized data, counted separately from instruction-byte statistics.
    Bytes(Vec<u8>),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Instruction(Instruction),
    Label(String),
    Directive(Directive),
    Comment(String),
    Blank,
}

/// Explicit CPU state atoms. PC is represented by Flow rather than a live value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    A,
    X,
    Y,
    C,
    N,
    Z,
    V,
    D,
    Sp,
    I,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StateSet(u16);
impl StateSet {
    pub const EMPTY: Self = Self(0);
    pub const A: Self = Self(1 << State::A as u8);
    pub const X: Self = Self(1 << State::X as u8);
    pub const Y: Self = Self(1 << State::Y as u8);
    pub const C: Self = Self(1 << State::C as u8);
    pub const N: Self = Self(1 << State::N as u8);
    pub const Z: Self = Self(1 << State::Z as u8);
    pub const V: Self = Self(1 << State::V as u8);
    pub const D: Self = Self(1 << State::D as u8);
    pub const SP: Self = Self(1 << State::Sp as u8);
    pub const I: Self = Self(1 << State::I as u8);
    pub const ALL: Self = Self((1 << 10) - 1);
    pub fn contains(self, state: State) -> bool {
        self.0 & (1 << state as u8) != 0
    }
    pub fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
    pub fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}
impl BitAnd for StateSet {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}
impl BitOr for StateSet {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}
impl BitOrAssign for StateSet {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryLocation {
    ZeroPage(u8),
    Absolute(u16),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryEffect {
    None,
    Read(MemoryLocation),
    Write(MemoryLocation),
    ReadWrite(MemoryLocation),
    Stack { read: bool, write: bool },
    Unknown,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Next,
    Branch,
    Jump,
    Call,
    Return,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Effects {
    pub reads: StateSet,
    pub writes: StateSet,
    pub memory: MemoryEffect,
    pub flow: Flow,
}
impl Instruction {
    pub fn effects(&self) -> Effects {
        use Opcode::*;
        use StateSet as S;
        let nz = S::N | S::Z;
        let mut e = Effects {
            reads: S::EMPTY,
            writes: S::EMPTY,
            memory: MemoryEffect::None,
            flow: Flow::Next,
        };
        let location = match self.operand {
            Operand::ZeroPage(a) => Some(MemoryLocation::ZeroPage(a)),
            Operand::Absolute(a) => Some(MemoryLocation::Absolute(a)),
            _ => None,
        };
        let read = location.map_or(MemoryEffect::None, MemoryEffect::Read);
        let write = location.map_or(MemoryEffect::None, MemoryEffect::Write);
        let readwrite = location.map_or(MemoryEffect::None, MemoryEffect::ReadWrite);
        match self.opcode {
            Lda | Ldx | Ldy => {
                e.writes = nz
                    | match self.opcode {
                        Lda => S::A,
                        Ldx => S::X,
                        _ => S::Y,
                    };
                e.memory = read;
            }
            Sta | Stx | Sty => {
                e.reads = match self.opcode {
                    Sta => S::A,
                    Stx => S::X,
                    _ => S::Y,
                };
                e.memory = write;
            }
            Adc | Sbc => {
                e.reads = S::A | S::C | S::D;
                e.writes = S::A | S::C | nz | S::V;
                e.memory = read;
            }
            And | Ora | Eor => {
                e.reads = S::A;
                e.writes = S::A | nz;
                e.memory = read;
            }
            Cmp | Cpx | Cpy => {
                e.reads = match self.opcode {
                    Cmp => S::A,
                    Cpx => S::X,
                    _ => S::Y,
                };
                e.writes = S::C | nz;
                e.memory = read;
            }
            Bit => {
                e.reads = S::A;
                e.writes = nz | S::V;
                e.memory = read;
            }
            Asl | Lsr | Rol | Ror => {
                if matches!(self.opcode, Rol | Ror) {
                    e.reads = S::C;
                }
                e.writes = S::C | nz;
                if self.operand == Operand::Accumulator {
                    e.reads |= S::A;
                    e.writes |= S::A;
                } else {
                    e.memory = readwrite;
                }
            }
            Inc | Dec => {
                e.writes = nz;
                e.memory = readwrite;
            }
            Clc | Sec => e.writes = S::C,
            Cld | Sed => e.writes = S::D,
            Clv => e.writes = S::V,
            Cli | Sei => e.writes = S::I,
            Tax => {
                e.reads = S::A;
                e.writes = S::X | nz;
            }
            Txa => {
                e.reads = S::X;
                e.writes = S::A | nz;
            }
            Tay => {
                e.reads = S::A;
                e.writes = S::Y | nz;
            }
            Tya => {
                e.reads = S::Y;
                e.writes = S::A | nz;
            }
            Inx | Dex => {
                e.reads = S::X;
                e.writes = S::X | nz;
            }
            Iny | Dey => {
                e.reads = S::Y;
                e.writes = S::Y | nz;
            }
            Bcc | Bcs | Beq | Bne | Bmi | Bpl | Bvc | Bvs => {
                e.reads = match self.opcode {
                    Bcc | Bcs => S::C,
                    Beq | Bne => S::Z,
                    Bmi | Bpl => S::N,
                    _ => S::V,
                };
                e.flow = Flow::Branch;
            }
            Jmp => e.flow = Flow::Jump,
            // A call may read/change any caller state and arbitrary memory.
            Jsr => {
                e.reads = S::ALL;
                e.writes = S::ALL;
                e.memory = MemoryEffect::Unknown;
                e.flow = Flow::Call;
            }
            Rts => {
                e.reads = S::SP;
                e.writes = S::SP;
                e.memory = MemoryEffect::Stack {
                    read: true,
                    write: false,
                };
                e.flow = Flow::Return;
            }
            Pha => {
                e.reads = S::A | S::SP;
                e.writes = S::SP;
                e.memory = MemoryEffect::Stack {
                    read: false,
                    write: true,
                };
            }
            Pla => {
                e.reads = S::SP;
                e.writes = S::A | nz | S::SP;
                e.memory = MemoryEffect::Stack {
                    read: true,
                    write: false,
                };
            }
            Php => {
                e.reads = S::C | nz | S::V | S::D | S::I | S::SP;
                e.writes = S::SP;
                e.memory = MemoryEffect::Stack {
                    read: false,
                    write: true,
                };
            }
            Plp => {
                e.reads = S::SP;
                e.writes = S::C | nz | S::V | S::D | S::I | S::SP;
                e.memory = MemoryEffect::Stack {
                    read: true,
                    write: false,
                };
            }
            Nop => {}
        }
        if matches!(
            self.operand,
            Operand::IndirectY(_) | Operand::AbsoluteLabelY(_, _)
        ) {
            // Indexed object access (and pointer-byte fetches for IndirectY)
            // never describes compiler-private scratch, even if the linker
            // happens to place the resolved address in page zero.
            e.reads |= S::Y;
            e.memory = MemoryEffect::Unknown;
        }
        if matches!(self.operand, Operand::AbsoluteLabel(_, _)) {
            // A linker-resolved object is not a compiler-private scratch slot.
            e.memory = MemoryEffect::Unknown;
        }
        e
    }
    pub fn cost(&self) -> Result<Cost, String> {
        use Opcode::*;
        use Operand::*;
        let (bytes, cycles) = match (&self.opcode, &self.operand) {
            (
                Lda | Ldx | Ldy | Adc | Sbc | And | Ora | Eor | Cmp | Cpx | Cpy,
                Immediate(_) | LowByte(_, _) | HighByte(_, _),
            ) => (2, Some(2)),
            (
                Lda | Ldx | Ldy | Sta | Stx | Sty | Adc | Sbc | And | Ora | Eor | Cmp | Cpx | Cpy
                | Bit,
                ZeroPage(_),
            ) => (2, Some(3)),
            (
                Lda | Ldx | Ldy | Sta | Stx | Sty | Adc | Sbc | And | Ora | Eor | Cmp | Cpx | Cpy
                | Bit,
                Absolute(_) | AbsoluteLabel(_, _),
            ) => (3, Some(4)),
            (Lda | Ldx, AbsoluteLabelY(_, _)) => (3, None),
            (Sta, AbsoluteLabelY(_, _)) => (3, Some(5)),
            (Asl | Lsr | Rol | Ror, Accumulator) => (1, Some(2)),
            (Asl | Lsr | Rol | Ror | Inc | Dec, ZeroPage(_)) => (2, Some(5)),
            (Asl | Lsr | Rol | Ror | Inc | Dec, Absolute(_)) => (3, Some(6)),
            // A page crossing adds a load cycle; runtime pointer values are
            // unknown here. Store timing is fixed even when crossing a page.
            (Lda | Adc | Sbc | And | Ora | Eor | Cmp, IndirectY(_)) => (2, None),
            (Sta, IndirectY(_)) => (2, Some(6)),
            (
                Clc | Sec | Cld | Sed | Clv | Cli | Sei | Tax | Txa | Tay | Tya | Inx | Dex | Iny
                | Dey | Nop,
                Implied,
            ) => (1, Some(2)),
            (Rts, Implied) => (1, Some(6)),
            (Pha | Php, Implied) => (1, Some(3)),
            (Pla | Plp, Implied) => (1, Some(4)),
            (Bcc | Bcs | Beq | Bne | Bmi | Bpl | Bvc | Bvs, Label(_)) => (2, None),
            (Jmp | Jsr, Label(_) | Absolute(_)) => (3, None),
            _ => {
                return Err(format!(
                    "unsupported NMOS 6502 addressing mode: {:?} {:?}",
                    self.opcode, self.operand
                ))
            }
        };
        Ok(Cost { bytes, cycles })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cost {
    pub bytes: u32,
    pub cycles: Option<u32>,
}
pub fn cost(nodes: &[Node]) -> Result<Cost, String> {
    let mut total = Cost {
        bytes: 0,
        cycles: Some(0),
    };
    for node in nodes {
        if let Node::Instruction(inst) = node {
            let c = inst.cost()?;
            total.bytes += c.bytes;
            total.cycles = total.cycles.zip(c.cycles).map(|(a, b)| a + b);
        }
    }
    Ok(total)
}

pub fn serialize(nodes: &[Node]) -> String {
    let mut output = String::new();
    for node in nodes {
        match node {
            Node::Instruction(inst) => {
                write!(output, "    {}", inst.opcode.mnemonic()).unwrap();
                match &inst.operand {
                    Operand::Implied => {}
                    Operand::Accumulator => output.push_str(" a"),
                    Operand::Immediate(v) => write!(output, " #${v:02x}").unwrap(),
                    Operand::LowByte(label, offset) => {
                        write!(output, " #<({label}+${offset:04x})").unwrap()
                    }
                    Operand::HighByte(label, offset) => {
                        write!(output, " #>({label}+${offset:04x})").unwrap()
                    }
                    Operand::ZeroPage(v) => write!(output, " ${v:02x}").unwrap(),
                    // ca65 otherwise shortens numeric addresses below $100,
                    // breaking the typed addressing mode and exact byte cost.
                    Operand::Absolute(v) => write!(output, " a:${v:04x}").unwrap(),
                    Operand::AbsoluteLabel(label, offset) => {
                        write!(output, " a:{label}+${offset:04x}").unwrap()
                    }
                    Operand::AbsoluteLabelY(label, offset) => {
                        write!(output, " a:{label}+${offset:04x},y").unwrap()
                    }
                    Operand::IndirectY(v) => write!(output, " (${v:02x}),y").unwrap(),
                    Operand::Label(s) => write!(output, " {s}").unwrap(),
                }
                output.push('\n');
            }
            Node::Label(label) => writeln!(output, "{label}:").unwrap(),
            Node::Comment(text) => {
                for line in text.lines() {
                    writeln!(output, "; {line}").unwrap();
                }
            }
            Node::Blank => output.push('\n'),
            Node::Directive(d) => match d {
                Directive::Cpu6502 => output.push_str(".setcpu \"6502\"\n"),
                Directive::Segment(name) => writeln!(
                    output,
                    ".segment \"{}\"",
                    name.replace('\\', "\\\\").replace('"', "\\\"")
                )
                .unwrap(),
                Directive::Export(name) => writeln!(output, ".export {name}").unwrap(),
                Directive::Import(name) => writeln!(output, ".import {name}").unwrap(),
                Directive::Proc(name) => writeln!(output, ".proc {name}").unwrap(),
                Directive::EndProc => output.push_str(".endproc\n"),
                Directive::Bytes(bytes) => {
                    for chunk in bytes.chunks(16) {
                        output.push_str(".byte ");
                        for (index, byte) in chunk.iter().enumerate() {
                            if index != 0 {
                                output.push_str(", ");
                            }
                            write!(output, "${byte:02x}").unwrap();
                        }
                        output.push('\n');
                    }
                }
            },
        }
    }
    output
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OptimizationStats {
    pub removed_instructions: usize,
    pub removed_bytes: u32,
}
/// The default range is reserved exclusively by this compiler's leaf ABI.
/// A platform with a different allocation must supply its actual private range.
/// Interrupt handlers and external observers must not access private scratch.
pub fn optimize(nodes: &mut Vec<Node>) -> OptimizationStats {
    optimize_with_private_range(nodes, 0x40..=0xef)
}
pub fn optimize_with_private_range(
    nodes: &mut Vec<Node>,
    private: RangeInclusive<u8>,
) -> OptimizationStats {
    let mut stats = optimize_immediate_loads(nodes);
    let mut i = 0;
    while i + 1 < nodes.len() {
        let remove = match (&nodes[i], &nodes[i + 1]) {
            (Node::Instruction(first), Node::Instruction(second)) => {
                if first.opcode == Opcode::Cld
                    && second.opcode == Opcode::Cld
                    && first.operand == Operand::Implied
                    && second.operand == Operand::Implied
                {
                    true
                } else if let (Opcode::Sta, Operand::ZeroPage(address)) =
                    (first.opcode, &first.operand)
                {
                    private.contains(address)
                        && second.operand == first.operand
                        && (second.opcode == Opcode::Sta
                            || (second.opcode == Opcode::Lda && nz_dead_after(&nodes[i + 2..])))
                } else {
                    false
                }
            }
            _ => false,
        };
        if remove {
            if let Node::Instruction(inst) = &nodes[i + 1] {
                stats.removed_bytes += inst
                    .cost()
                    .expect("matched instructions have valid modes")
                    .bytes;
            }
            nodes.remove(i + 1);
            stats.removed_instructions += 1;
        } else {
            i += 1;
        }
    }
    let carry = carry::optimize(nodes);
    stats.removed_instructions += carry.removed_instructions;
    stats.removed_bytes += carry.removed_bytes;
    stats
}

/// Track register constants within one straight-line region. This never tracks
/// memory contents: a volatile read must still happen even when its result is
/// predictable. Loads also establish N/Z, so value equality alone is not enough
/// to remove one. A known adjacent X/Y constant can instead use a one-byte
/// increment/decrement with identical register/flag effects. Labels, calls and
/// control transfers invalidate all facts.
fn optimize_immediate_loads(nodes: &mut Vec<Node>) -> OptimizationStats {
    let mut registers = [None; 3]; // A, X, Y
    let states = [State::A, State::X, State::Y];
    let mut nz = None;
    let mut stats = OptimizationStats::default();
    let mut i = 0;
    while i < nodes.len() {
        let mut replacement = None;
        match &nodes[i] {
            Node::Instruction(inst) => {
                let effects = inst.effects();
                let loaded = match (&inst.opcode, &inst.operand) {
                    (Opcode::Lda, Operand::Immediate(value)) => Some((0, *value)),
                    (Opcode::Ldx, Operand::Immediate(value)) => Some((1, *value)),
                    (Opcode::Ldy, Operand::Immediate(value)) => Some((2, *value)),
                    _ => None,
                };
                if let Some((register, value)) = loaded {
                    let flags = (value & 0x80) | if value == 0 { 2 } else { 0 };
                    if registers[register] == Some(value)
                        && (nz == Some(flags) || nz_dead_after(&nodes[i + 1..]))
                    {
                        stats.removed_bytes += inst.cost().expect("valid immediate load").bytes;
                        stats.removed_instructions += 1;
                        nodes.remove(i);
                        // In particular, do not pretend the removed instruction
                        // restored N/Z: later removals must use the actual flags.
                        continue;
                    }
                    if register != 0 {
                        if let Some(previous) = registers[register] {
                            if previous.wrapping_add(1) == value {
                                replacement = Some(if register == 1 {
                                    Opcode::Inx
                                } else {
                                    Opcode::Iny
                                });
                            } else if previous.wrapping_sub(1) == value {
                                replacement = Some(if register == 1 {
                                    Opcode::Dex
                                } else {
                                    Opcode::Dey
                                });
                            }
                        }
                    }
                }
                let stepped = match inst.opcode {
                    Opcode::Inx => registers[1].map(|v| (1, v.wrapping_add(1))),
                    Opcode::Dex => registers[1].map(|v| (1, v.wrapping_sub(1))),
                    Opcode::Iny => registers[2].map(|v| (2, v.wrapping_add(1))),
                    Opcode::Dey => registers[2].map(|v| (2, v.wrapping_sub(1))),
                    _ => None,
                };
                for (register, state) in states.iter().enumerate() {
                    if effects.writes.contains(*state) {
                        registers[register] = None;
                    }
                }
                if effects.writes.intersects(StateSet::N | StateSet::Z) {
                    nz = None;
                }
                if let Some((register, value)) = loaded.or(stepped) {
                    registers[register] = Some(value);
                    nz = Some((value & 0x80) | if value == 0 { 2 } else { 0 });
                }
                if effects.flow != Flow::Next {
                    registers = [None; 3];
                    nz = None;
                }
            }
            Node::Label(_) | Node::Directive(_) => {
                registers = [None; 3];
                nz = None;
            }
            Node::Comment(_) | Node::Blank => {}
        }
        if let Some(opcode) = replacement {
            nodes[i] = Node::Instruction(Instruction {
                opcode,
                operand: Operand::Implied,
            });
            // This replaces an instruction rather than removing one, but
            // reduces the final byte count by one without adding cycles.
            stats.removed_bytes += 1;
        }
        i += 1;
    }
    stats
}
/// Removing a reload preserves A but can change N/Z. Prove those exact flags
/// unobservable before an overwrite; never assume a store sets flags. At RTS
/// this compiler's leaf ABI explicitly makes flags caller-clobbered. At other
/// exits, labels and directives there is insufficient information, so stop.
fn nz_dead_after(nodes: &[Node]) -> bool {
    let mut needed = StateSet::N | StateSet::Z;
    for node in nodes {
        match node {
            Node::Instruction(inst) => {
                let effects = inst.effects();
                if effects.reads.intersects(needed) {
                    return false;
                }
                if effects.flow == Flow::Return {
                    return true;
                }
                if effects.flow != Flow::Next {
                    return false;
                }
                needed = needed.without(effects.writes);
                if needed.is_empty() {
                    return true;
                }
            }
            Node::Comment(_) | Node::Blank => {}
            Node::Label(_) | Node::Directive(_) => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ins(opcode: Opcode, operand: Operand) -> Node {
        Node::Instruction(Instruction { opcode, operand })
    }
    fn zp(opcode: Opcode, address: u8) -> Node {
        ins(opcode, Operand::ZeroPage(address))
    }
    fn imp(opcode: Opcode) -> Node {
        ins(opcode, Operand::Implied)
    }

    #[test]
    fn effects_track_register_flags_memory_and_control_separately() {
        use StateSet as S;
        let store = Instruction {
            opcode: Opcode::Sta,
            operand: Operand::ZeroPage(0x40),
        }
        .effects();
        assert_eq!(store.reads, S::A);
        assert_eq!(store.writes, S::EMPTY); // STA does not establish N or Z.
        assert_eq!(
            store.memory,
            MemoryEffect::Write(MemoryLocation::ZeroPage(0x40))
        );
        let rotate = Instruction {
            opcode: Opcode::Ror,
            operand: Operand::ZeroPage(0x40),
        }
        .effects();
        assert_eq!(rotate.reads, S::C);
        assert_eq!(rotate.writes, S::C | S::N | S::Z);
        assert_eq!(
            rotate.memory,
            MemoryEffect::ReadWrite(MemoryLocation::ZeroPage(0x40))
        );
        let adc = Instruction {
            opcode: Opcode::Adc,
            operand: Operand::Immediate(1),
        }
        .effects();
        assert_eq!(adc.reads, S::A | S::C | S::D);
        assert_eq!(adc.writes, S::A | S::C | S::N | S::Z | S::V);
        let bne = Instruction {
            opcode: Opcode::Bne,
            operand: Operand::Label("@loop".into()),
        }
        .effects();
        assert_eq!(bne.reads, S::Z);
        assert_eq!(bne.flow, Flow::Branch);
        let php = Instruction {
            opcode: Opcode::Php,
            operand: Operand::Implied,
        }
        .effects();
        assert!(php.reads.intersects(S::N | S::Z));
        let call = Instruction {
            opcode: Opcode::Jsr,
            operand: Operand::Label("_external".into()),
        }
        .effects();
        assert_eq!(call.reads, S::ALL);
        assert_eq!(call.memory, MemoryEffect::Unknown);
    }

    #[test]
    fn relocated_objects_have_exact_modes_and_nonprivate_memory_effects() {
        let low = Instruction {
            opcode: Opcode::Adc,
            operand: Operand::LowByte("table".into(), 512),
        };
        let high = Instruction {
            opcode: Opcode::Adc,
            operand: Operand::HighByte("table".into(), 512),
        };
        for immediate in [&low, &high] {
            assert_eq!(
                immediate.cost().unwrap(),
                Cost {
                    bytes: 2,
                    cycles: Some(2)
                }
            );
            assert_eq!(immediate.effects().memory, MemoryEffect::None);
        }
        let load = Instruction {
            opcode: Opcode::Lda,
            operand: Operand::AbsoluteLabel("table".into(), 512),
        };
        let store = Instruction {
            opcode: Opcode::Sta,
            operand: Operand::AbsoluteLabel("table".into(), 512),
        };
        assert_eq!(
            load.cost().unwrap(),
            Cost {
                bytes: 3,
                cycles: Some(4)
            }
        );
        assert_eq!(load.effects().memory, MemoryEffect::Unknown);
        assert_eq!(store.effects().memory, MemoryEffect::Unknown);
        let mut nodes = vec![
            Node::Instruction(low),
            Node::Instruction(high),
            Node::Instruction(store.clone()),
            Node::Instruction(store),
            Node::Instruction(load),
        ];
        assert_eq!(optimize(&mut nodes).removed_instructions, 0);
        let text = serialize(&nodes);
        assert!(text.contains("adc #<(table+$0200)"));
        assert!(text.contains("adc #>(table+$0200)"));
        assert!(text.contains("lda a:table+$0200"));
    }

    #[test]
    fn indexed_relocations_read_y_and_preserve_external_memory_effects() {
        use StateSet as S;
        for (opcode, writes, cycles) in [
            (Opcode::Lda, S::A | S::N | S::Z, None),
            (Opcode::Ldx, S::X | S::N | S::Z, None),
            (Opcode::Sta, S::EMPTY, Some(5)),
        ] {
            let instruction = Instruction {
                opcode,
                operand: Operand::AbsoluteLabelY("table".into(), 1),
            };
            let effects = instruction.effects();
            assert_eq!(
                effects.reads,
                if opcode == Opcode::Sta {
                    S::A | S::Y
                } else {
                    S::Y
                }
            );
            assert_eq!(effects.writes, writes);
            assert_eq!(effects.memory, MemoryEffect::Unknown);
            assert_eq!(effects.flow, Flow::Next);
            assert_eq!(instruction.cost().unwrap(), Cost { bytes: 3, cycles });
        }
        // The typed operand does not silently enable nonexistent NMOS modes.
        for opcode in [
            Opcode::Ldy,
            Opcode::Stx,
            Opcode::Sty,
            Opcode::Asl,
            Opcode::Bit,
        ] {
            assert!(Instruction {
                opcode,
                operand: Operand::AbsoluteLabelY("table".into(), 0)
            }
            .cost()
            .is_err());
        }
    }

    #[test]
    fn indexed_relocations_force_absolute_modes_and_keep_word_byte_offsets() {
        let nodes = vec![
            ins(Opcode::Lda, Operand::AbsoluteLabelY("table".into(), 0)),
            ins(Opcode::Ldx, Operand::AbsoluteLabelY("table".into(), 1)),
            ins(Opcode::Sta, Operand::AbsoluteLabelY("table".into(), 0x1234)),
        ];
        assert_eq!(
            serialize(&nodes),
            "    lda a:table+$0000,y\n    ldx a:table+$0001,y\n    sta a:table+$1234,y\n"
        );
        assert_eq!(
            cost(&nodes).unwrap(),
            Cost {
                bytes: 9,
                cycles: None
            }
        );
    }

    #[test]
    fn indexed_external_loads_and_stores_never_match_private_peepholes() {
        let operand = Operand::AbsoluteLabelY("page_zero_table".into(), 0x40);
        let original = vec![
            ins(Opcode::Sta, operand.clone()),
            ins(Opcode::Sta, operand.clone()),
            ins(Opcode::Lda, operand.clone()),
            ins(Opcode::Lda, operand.clone()),
            imp(Opcode::Rts),
        ];
        let mut optimized = original.clone();
        assert_eq!(
            optimize_with_private_range(&mut optimized, 0..=255),
            OptimizationStats::default()
        );
        assert_eq!(optimized, original);
        // Indexed loads invalidate tracked register constants, including X for
        // the terminal high-byte return load; their unknown values are real.
        for opcode in [Opcode::Lda, Opcode::Ldx] {
            let original = vec![
                ins(opcode, Operand::Immediate(7)),
                ins(opcode, operand.clone()),
                ins(opcode, Operand::Immediate(7)),
                imp(Opcode::Rts),
            ];
            let mut optimized = original.clone();
            assert_eq!(optimize(&mut optimized), OptimizationStats::default());
            assert_eq!(optimized, original);
        }
    }

    #[test]
    fn indirect_bus_accesses_preserve_unknown_memory_effects_and_address_modes() {
        let load = Instruction {
            opcode: Opcode::Lda,
            operand: Operand::IndirectY(0x40),
        };
        let store = Instruction {
            opcode: Opcode::Sta,
            operand: Operand::IndirectY(0x40),
        };
        assert!(load.effects().reads.contains(State::Y));
        assert!(store.effects().reads.contains(State::Y));
        assert!(store.effects().reads.contains(State::A));
        assert_eq!(load.effects().memory, MemoryEffect::Unknown);
        assert_eq!(store.effects().memory, MemoryEffect::Unknown);
        assert_eq!(
            load.cost().unwrap(),
            Cost {
                bytes: 2,
                cycles: None
            }
        );
        assert_eq!(
            store.cost().unwrap(),
            Cost {
                bytes: 2,
                cycles: Some(6)
            }
        );
        let mut nodes = vec![
            Node::Instruction(store.clone()),
            Node::Instruction(store),
            Node::Instruction(load),
        ];
        assert_eq!(optimize(&mut nodes).removed_instructions, 0);
        assert!(serialize(&nodes).contains("sta ($40),y"));
        assert!(serialize(&[ins(Opcode::Lda, Operand::Absolute(0x40))]).contains("lda a:$0040"));
        assert!(Instruction {
            opcode: Opcode::Ldx,
            operand: Operand::IndirectY(0x40)
        }
        .cost()
        .is_err());
    }

    #[test]
    fn serialization_and_costs_come_from_typed_instructions() {
        let code = vec![
            Node::Directive(Directive::Cpu6502),
            Node::Directive(Directive::Segment("CODE".into())),
            Node::Directive(Directive::Export("_f".into())),
            Node::Directive(Directive::Proc("_f".into())),
            imp(Opcode::Cld),
            ins(Opcode::Lda, Operand::Immediate(42)),
            imp(Opcode::Rts),
            Node::Directive(Directive::EndProc),
        ];
        assert_eq!(
            cost(&code).unwrap(),
            Cost {
                bytes: 4,
                cycles: Some(10)
            }
        );
        assert!(serialize(&code).contains(".proc _f\n    cld\n    lda #$2a\n    rts\n.endproc"));
        assert_eq!(
            cost(&[ins(Opcode::Bne, Operand::Label("@x".into()))])
                .unwrap()
                .cycles,
            None
        );
        assert!(cost(&[ins(Opcode::Sta, Operand::Immediate(2))]).is_err());
        assert!(cost(&[ins(Opcode::Inc, Operand::Accumulator)]).is_err()); // not NMOS 6502
    }

    #[test]
    fn stores_only_disappear_in_the_declared_private_range() {
        for address in 0u8..=255 {
            let mut code = vec![
                zp(Opcode::Sta, address),
                zp(Opcode::Sta, address),
                imp(Opcode::Rts),
            ];
            let stats = optimize(&mut code);
            assert_eq!(
                stats.removed_instructions,
                usize::from((0x40..=0xef).contains(&address))
            );
        }
        let mut absolute = vec![
            ins(Opcode::Sta, Operand::Absolute(0x0040)),
            ins(Opcode::Sta, Operand::Absolute(0x0040)),
        ];
        assert_eq!(optimize(&mut absolute).removed_instructions, 0);
        let mut relocated = vec![zp(Opcode::Sta, 0x20), zp(Opcode::Sta, 0x20)];
        assert_eq!(
            optimize_with_private_range(&mut relocated, 0x20..=0x2f).removed_instructions,
            1
        );
    }

    #[test]
    fn reload_near_matches_preserve_flag_and_control_observers() {
        let barriers = vec![
            ins(Opcode::Beq, Operand::Label("@z".into())),
            ins(Opcode::Bmi, Operand::Label("@n".into())),
            ins(Opcode::Bcc, Operand::Label("@c".into())), // flags may be used in successor
            imp(Opcode::Php),
            ins(Opcode::Jsr, Operand::Label("_callee".into())),
            ins(Opcode::Jmp, Operand::Label("@exit".into())),
            Node::Label("@join".into()),
            Node::Directive(Directive::EndProc),
        ];
        for barrier in barriers {
            let mut code = vec![
                zp(Opcode::Sta, 0x40),
                zp(Opcode::Lda, 0x40),
                barrier,
                imp(Opcode::Rts),
            ];
            let original = code.clone();
            assert_eq!(optimize(&mut code).removed_instructions, 0);
            assert_eq!(code, original);
        }
        let mut end = vec![zp(Opcode::Sta, 0x40), zp(Opcode::Lda, 0x40)];
        assert_eq!(optimize(&mut end).removed_instructions, 0); // no proven ABI exit
        let mut different = vec![
            zp(Opcode::Sta, 0x40),
            zp(Opcode::Lda, 0x41),
            imp(Opcode::Rts),
        ];
        assert_eq!(optimize(&mut different).removed_instructions, 0);
        let mut carry_only = vec![
            zp(Opcode::Sta, 0x40),
            zp(Opcode::Lda, 0x40),
            imp(Opcode::Clc),
            ins(Opcode::Bne, Operand::Label("@nz".into())),
            imp(Opcode::Rts),
        ];
        assert_eq!(optimize(&mut carry_only).removed_instructions, 0); // CLC doesn't kill NZ
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Cpu {
        a: u8,
        x: u8,
        y: u8,
        p: u8,
        memory: [u8; 256],
    }
    impl Cpu {
        fn nz(&mut self, value: u8) {
            self.p = (self.p & !0x82) | (value & 0x80) | if value == 0 { 2 } else { 0 };
        }
    }
    /// Tiny semantic model only for these local rules, independent of the
    /// effects table. Full generated-code tests use the separate 6502 runner.
    fn execute(code: &[Node], mut cpu: Cpu) -> Cpu {
        for node in code {
            let Node::Instruction(inst) = node else {
                continue;
            };
            let value = match inst.operand {
                Operand::Immediate(v) => v,
                Operand::ZeroPage(a) => cpu.memory[a as usize],
                _ => 0,
            };
            match inst.opcode {
                Opcode::Sta => {
                    if let Operand::ZeroPage(a) = inst.operand {
                        cpu.memory[a as usize] = cpu.a
                    } else {
                        panic!("test mode")
                    }
                }
                Opcode::Lda => {
                    cpu.a = value;
                    cpu.nz(value);
                }
                Opcode::Ldx => {
                    cpu.x = value;
                    cpu.nz(value);
                }
                Opcode::Ldy => {
                    cpu.y = value;
                    cpu.nz(value);
                }
                Opcode::Inx | Opcode::Dex => {
                    cpu.x = if inst.opcode == Opcode::Inx {
                        cpu.x.wrapping_add(1)
                    } else {
                        cpu.x.wrapping_sub(1)
                    };
                    cpu.nz(cpu.x);
                }
                Opcode::Iny | Opcode::Dey => {
                    cpu.y = if inst.opcode == Opcode::Iny {
                        cpu.y.wrapping_add(1)
                    } else {
                        cpu.y.wrapping_sub(1)
                    };
                    cpu.nz(cpu.y);
                }
                Opcode::Tax => {
                    cpu.x = cpu.a;
                    cpu.nz(cpu.x);
                }
                Opcode::Cmp => {
                    let result = cpu.a.wrapping_sub(value);
                    cpu.p = (cpu.p & !1) | u8::from(cpu.a >= value);
                    cpu.nz(result);
                }
                Opcode::Cld => cpu.p &= !8,
                Opcode::Rts => break,
                Opcode::Nop => {}
                _ => panic!("test instruction"),
            }
        }
        cpu
    }

    #[test]
    fn exhaustive_accumulator_and_status_prove_local_rule_observations() {
        let cases = vec![
            vec![imp(Opcode::Cld), imp(Opcode::Cld), imp(Opcode::Rts)],
            vec![
                zp(Opcode::Sta, 0x40),
                zp(Opcode::Sta, 0x40),
                imp(Opcode::Rts),
            ],
            vec![
                zp(Opcode::Sta, 0x40),
                zp(Opcode::Lda, 0x40),
                imp(Opcode::Tax),
                imp(Opcode::Rts),
            ],
            vec![
                zp(Opcode::Sta, 0x40),
                zp(Opcode::Lda, 0x40),
                ins(Opcode::Cmp, Operand::Immediate(128)),
                imp(Opcode::Rts),
            ],
        ];
        for original in cases {
            let mut optimized = original.clone();
            let stats = optimize(&mut optimized);
            assert_eq!(stats.removed_instructions, 1);
            assert_eq!(
                cost(&original).unwrap().bytes - cost(&optimized).unwrap().bytes,
                stats.removed_bytes
            );
            for a in 0u8..=255 {
                for p in 0u8..=255 {
                    let input = Cpu {
                        a,
                        x: 93,
                        y: 141,
                        p,
                        memory: [0xa5; 256],
                    };
                    assert_eq!(
                        execute(&original, input.clone()),
                        execute(&optimized, input)
                    );
                }
            }
        }
    }

    #[test]
    fn return_reload_removal_observes_the_flags_clobbered_abi() {
        let original = vec![
            zp(Opcode::Sta, 0x40),
            zp(Opcode::Lda, 0x40),
            imp(Opcode::Rts),
        ];
        let mut optimized = original.clone();
        assert_eq!(optimize(&mut optimized).removed_instructions, 1);
        for a in 0u8..=255 {
            for p in 0u8..=255 {
                let input = Cpu {
                    a,
                    x: 3,
                    y: 4,
                    p,
                    memory: [0x5a; 256],
                };
                let mut before = execute(&original, input.clone());
                let mut after = execute(&optimized, input);
                // N/Z are explicitly caller-clobbered on return; all other state
                // happens to remain identical and is checked here as well.
                before.p &= !0x82;
                after.p &= !0x82;
                assert_eq!(before, after);
            }
        }
    }

    #[test]
    fn immediate_loads_keep_live_flags_and_stop_at_unknown_control_entries() {
        for opcode in [Opcode::Lda, Opcode::Ldx, Opcode::Ldy] {
            let load = ins(opcode, Operand::Immediate(0));
            let mut live = vec![
                load.clone(),
                ins(Opcode::Cmp, Operand::Immediate(1)),
                load.clone(),
                ins(Opcode::Bne, Operand::Label("@taken".into())),
            ];
            assert_eq!(optimize(&mut live).removed_instructions, 0);
            for boundary in [
                Node::Label("@join".into()),
                Node::Directive(Directive::Proc("boundary".into())),
                ins(Opcode::Jsr, Operand::Label("external".into())),
                ins(Opcode::Jmp, Operand::Label("@join".into())),
                ins(Opcode::Bne, Operand::Label("@join".into())),
            ] {
                let mut code = vec![load.clone(), boundary, load.clone(), imp(Opcode::Rts)];
                assert_eq!(optimize(&mut code).removed_instructions, 0);
            }
        }
        let mut equal_flags = vec![
            ins(Opcode::Lda, Operand::Immediate(7)),
            ins(Opcode::Ldx, Operand::Immediate(9)),
            ins(Opcode::Lda, Operand::Immediate(7)),
            ins(Opcode::Bne, Operand::Label("@taken".into())),
        ];
        assert_eq!(optimize(&mut equal_flags).removed_instructions, 1);
    }

    #[test]
    fn register_facts_never_remove_memory_accesses_or_survive_clobbers() {
        let read = ins(Opcode::Lda, Operand::Absolute(0x4000));
        let write = ins(Opcode::Sta, Operand::Absolute(0x4000));
        let indirect = ins(Opcode::Lda, Operand::IndirectY(0x20));
        let mut code = vec![
            ins(Opcode::Ldy, Operand::Immediate(0)),
            read.clone(),
            write.clone(),
            read.clone(),
            indirect.clone(),
            ins(Opcode::Ldy, Operand::Immediate(0)),
            indirect.clone(),
            imp(Opcode::Rts),
        ];
        assert_eq!(optimize(&mut code).removed_instructions, 1);
        assert_eq!(code.iter().filter(|node| **node == read).count(), 2);
        assert_eq!(code.iter().filter(|node| **node == write).count(), 1);
        assert_eq!(code.iter().filter(|node| **node == indirect).count(), 2);
        for (load, clobber) in [
            (Opcode::Lda, Opcode::Txa),
            (Opcode::Ldx, Opcode::Tax),
            (Opcode::Ldy, Opcode::Tay),
        ] {
            let mut code = vec![
                ins(load, Operand::Immediate(7)),
                imp(clobber),
                ins(load, Operand::Immediate(7)),
                imp(Opcode::Rts),
            ];
            assert_eq!(optimize(&mut code).removed_instructions, 0);
        }
    }

    #[test]
    fn exhaustive_register_constants_and_status_prove_immediate_load_rules() {
        for value in 0u8..=255 {
            for (load, other) in [
                (Opcode::Lda, Opcode::Ldx),
                (Opcode::Ldx, Opcode::Ldy),
                (Opcode::Ldy, Opcode::Lda),
            ] {
                let original = vec![
                    ins(load, Operand::Immediate(value)),
                    ins(other, Operand::Immediate(value)),
                    ins(load, Operand::Immediate(value)),
                    ins(Opcode::Cmp, Operand::Immediate(128)),
                    imp(Opcode::Rts),
                ];
                let mut optimized = original.clone();
                let stats = optimize(&mut optimized);
                assert_eq!(stats.removed_instructions, 1);
                assert_eq!(stats.removed_bytes, 2);
                for p in 0u8..=255 {
                    let input = Cpu {
                        a: value.wrapping_mul(17),
                        x: 93,
                        y: 141,
                        p,
                        memory: [0xa5; 256],
                    };
                    assert_eq!(
                        execute(&original, input.clone()),
                        execute(&optimized, input)
                    );
                }
            }
        }
    }

    #[test]
    fn exhaustive_index_steps_preserve_flags_and_wrap_at_byte_boundaries() {
        for value in 0u8..=255 {
            for (load, up, down) in [
                (Opcode::Ldx, Opcode::Inx, Opcode::Dex),
                (Opcode::Ldy, Opcode::Iny, Opcode::Dey),
            ] {
                for (next, step) in [(value.wrapping_add(1), up), (value.wrapping_sub(1), down)] {
                    let original = vec![
                        ins(load, Operand::Immediate(value)),
                        ins(Opcode::Lda, Operand::Immediate(value ^ 0x55)),
                        ins(load, Operand::Immediate(next)),
                    ];
                    let mut optimized = original.clone();
                    let stats = optimize(&mut optimized);
                    assert_eq!(stats.removed_instructions, 0);
                    assert_eq!(stats.removed_bytes, 1);
                    assert_eq!(optimized.last(), Some(&imp(step)));
                    assert_eq!(
                        cost(&original).unwrap().cycles,
                        cost(&optimized).unwrap().cycles
                    );
                    for p in 0u8..=255 {
                        let input = Cpu {
                            a: 71,
                            x: 93,
                            y: 141,
                            p,
                            memory: [0xa5; 256],
                        };
                        assert_eq!(
                            execute(&original, input.clone()),
                            execute(&optimized, input)
                        );
                    }
                    let mut natural_step = vec![
                        ins(load, Operand::Immediate(value)),
                        imp(step),
                        ins(load, Operand::Immediate(next)),
                        imp(Opcode::Rts),
                    ];
                    assert_eq!(optimize(&mut natural_step).removed_instructions, 1);
                }
            }
        }
    }
}
