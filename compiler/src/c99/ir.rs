//! Memory-aware whole-program IR. Scalars keep their C width; aggregate values
//! are byte sequences with explicit object addresses and copies. The first ABI
//! supports acyclic, non-reentrant call graphs with static activation records.

pub type ValueId = usize;
pub type LocalId = usize;
pub type Label = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValueType {
    pub size: u16,
    pub signed: bool,
}
impl ValueType {
    pub const BYTE: Self = Self {
        size: 1,
        signed: false,
    };
    pub const WORD: Self = Self {
        size: 2,
        signed: false,
    };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relocation {
    pub offset: u16,
    pub symbol: String,
    pub addend: i16,
}

/// File-scope storage requests are properties of objects, never of C types.
/// Targets without a zero page allocate these as ordinary zero-filled RAM.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ObjectPlacement {
    #[default]
    Default,
    ZeroPage,
    Bss,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub placement: ObjectPlacement,
    pub name: String,
    pub data: Vec<u8>,
    pub relocations: Vec<Relocation>,
    pub read_only: bool,
    pub alignment: u8,
}

impl Object {
    pub(crate) fn validate_placement(&self) -> Result<(), String> {
        let prefix = match self.placement {
            ObjectPlacement::Default => return Ok(()),
            ObjectPlacement::ZeroPage => "CC8B_HOT/CC8B_ZP",
            ObjectPlacement::Bss => "CC8B_BSS",
        };
        if self.read_only || !self.relocations.is_empty() || self.data.iter().any(|&b| b != 0) {
            return Err(format!(
                "{}: {prefix} requires a mutable, zero-initialized object without relocations",
                self.name
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Local {
    pub name: String,
    pub size: u16,
    pub alignment: u8,
    /// The object itself or an aggregate subobject is volatile. In particular,
    /// parameter initialization remains an observable write after inlining,
    /// even when the function body never reads that parameter.
    pub volatile: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    Global(String),
    Local(LocalId),
    Value(ValueId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binary {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unary {
    Neg,
    Not,
    LogicalNot,
}

/// Contracts describe the current value, never a promise about future writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContractKind {
    Assume,
    Prove,
    Assert,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inst {
    Const {
        dst: ValueId,
        value: u32,
    },
    Address {
        dst: ValueId,
        address: Address,
    },
    Copy {
        dst: ValueId,
        src: ValueId,
    },
    /// Cast integer widths. `boolean` normalizes nonzero instead of truncating.
    Cast {
        dst: ValueId,
        src: ValueId,
        boolean: bool,
    },
    Load {
        dst: ValueId,
        address: ValueId,
        volatile: bool,
    },
    Store {
        address: ValueId,
        src: ValueId,
        volatile: bool,
    },
    /// Volatile byte access to (bank << 16) | offset. The bank may be
    /// zero, and device reads can have side effects even if dst is unused.
    FarLoad {
        dst: ValueId,
        bank: ValueId,
        offset: ValueId,
    },
    /// Volatile byte write with the same bank-zero aliasing as FarLoad.
    FarStore {
        bank: ValueId,
        offset: ValueId,
        src: ValueId,
    },
    /// Consecutive video writes. Snapshot bank, offset, CPU source pointer
    /// (or repeated byte for a fill) and byte count before the first access.
    /// Zero count touches neither the device nor the source.
    Vram {
        args: [ValueId; 4],
        fill: bool,
    },
    /// Store `count` copies of one byte at ascending 16-bit addresses. Inputs
    /// are snapshots; count zero accesses no memory. This is nonvolatile and
    /// has no C-library dependency or implied alignment requirement.
    Fill {
        address: ValueId,
        value: ValueId,
        count: ValueId,
    },
    Unary {
        dst: ValueId,
        op: Unary,
        src: ValueId,
    },
    /// Operands have already undergone C promotions/conversions and have the
    /// same width except shifts. Comparison signedness comes from the lhs.
    Binary {
        dst: ValueId,
        op: Binary,
        lhs: ValueId,
        rhs: ValueId,
    },
    /// Unsigned fixed-width rotate of one snapshot. Source/result have the
    /// same 1/2/4-byte type; left is nonzero and less than that bit width.
    /// Unlike truncating arithmetic, every input byte remains observable.
    Rotate {
        dst: ValueId,
        src: ValueId,
        left: u8,
    },
    /// Exact unsigned 8-by-8 product, producing all sixteen result bits.
    /// Both operands are BYTE snapshots and the destination is WORD. Keeping
    /// this separate from truncating Binary::Mul prevents demanded-low-byte
    /// optimizations from silently discarding the product's high byte.
    WideningMul {
        dst: ValueId,
        lhs: ValueId,
        rhs: ValueId,
    },
    /// Packed decimal ADD/ADC followed by Z80 DAA for each low-to-high byte,
    /// including malformed digits. Carry is internal and overflow discarded.
    /// Operands/result are unsigned BYTE, WORD, or four-byte scalars; bytes=3
    /// uses four-byte storage, ignores upper input bytes and zeros the result's.
    BcdAdd {
        dst: ValueId,
        lhs: ValueId,
        rhs: ValueId,
        bytes: u8,
    },
    Label(Label),
    Jump(Label),
    Branch {
        condition: ValueId,
        yes: Label,
        no: Label,
    },
    /// A source contract, retained until range analysis has discharged it or
    /// lowered it to a guard. `site` identifies the source statement.
    Contract {
        kind: ContractKind,
        condition: ValueId,
        site: u32,
    },
    /// Inclusive bounds on an existing scalar at this program point. A
    /// resolved assumption can refine a live snapshot without retaining the
    /// predicate or evaluating it at run time. Never a new use for liveness.
    Refine {
        value: ValueId,
        lo: i64,
        hi: i64,
    },
    /// Continue only if the original scalar value is nonzero; otherwise trap.
    Guard {
        condition: ValueId,
        site: u32,
    },
    /// Nonreturning contract failure, including an always-false assertion.
    Trap {
        site: u32,
    },
    Call {
        dst: Option<ValueId>,
        function: String,
        args: Vec<ValueId>,
    },
    Return(Option<ValueId>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Function {
    pub name: String,
    pub params: Vec<LocalId>,
    pub return_type: Option<ValueType>,
    pub locals: Vec<Local>,
    pub values: Vec<ValueType>,
    pub instructions: Vec<Inst>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Program {
    pub objects: Vec<Object>,
    pub functions: Vec<Function>,
    pub roots: Vec<String>,
}

impl Program {
    /// Include all roots and address references. Backends that need this
    /// answer for many functions can index these names in one pass.
    pub(crate) fn exposed_symbols(&self) -> impl Iterator<Item = &str> {
        self.roots
            .iter()
            .map(String::as_str)
            .chain(
                self.objects
                    .iter()
                    .flat_map(|object| object.relocations.iter().map(|r| r.symbol.as_str())),
            )
            .chain(self.functions.iter().flat_map(|f| {
                f.instructions.iter().filter_map(|inst| match inst {
                    Inst::Address {
                        address: Address::Global(name),
                        ..
                    } => Some(name.as_str()),
                    _ => None,
                })
            }))
    }

    /// One visibility bit per function. Rebuild on a different program
    /// rather than retaining names or indices across an IR rewrite.
    pub(crate) fn private_functions(&self) -> Vec<bool> {
        let exposed: std::collections::BTreeSet<_> = self.exposed_symbols().collect();
        self.functions
            .iter()
            .map(|f| !exposed.contains(f.name.as_str()))
            .collect()
    }

    /// Only direct callers inside this program can observe a private
    /// function. Roots and address-taken routines retain their memory ABI,
    /// including the numbering and placement of named local slots.
    pub(crate) fn is_private(&self, function: &Function) -> bool {
        !self.exposed_symbols().any(|name| name == function.name)
    }
}
