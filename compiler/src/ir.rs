//! Target-independent typed SSA. Every conversion is explicit: in particular,
//! a byte addition is performed as signed 16-bit int before assignment truncates.
use crate::Span;
use std::fmt;

pub type ValueId = usize;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    U8,
    U16,
    I16,
    /// A native volatile byte pointer, distinct from an integer in the typed
    /// frontend. The current 6502 data model uses 16-bit pointers; hosted C
    /// builds use their compiler's pointer width instead.
    BytePtr,
}
impl Type {
    pub fn bits(self) -> u8 {
        if self == Self::U8 {
            8
        } else {
            16
        }
    }
    pub fn is_signed(self) -> bool {
        self == Self::I16
    }
    pub fn mask(self) -> u16 {
        if self == Self::U8 {
            255
        } else {
            65535
        }
    }
    pub fn promoted(self) -> Self {
        if self == Self::U8 {
            Self::I16
        } else {
            self
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    And,
    Or,
    Xor,
    Shl,
    Shr,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    Neg,
    Not,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum InstKind {
    Param(usize),
    Const(u16),
    Cast(ValueId),
    Unary {
        op: UnaryOp,
        value: ValueId,
    },
    Binary {
        op: BinOp,
        lhs: ValueId,
        rhs: ValueId,
    },
}
impl InstKind {
    pub fn operands(&self) -> Vec<ValueId> {
        match *self {
            Self::Cast(v) | Self::Unary { value: v, .. } => vec![v],
            Self::Binary { lhs, rhs, .. } => vec![lhs, rhs],
            _ => Vec::new(),
        }
    }
    pub fn remap(&self, map: &[ValueId]) -> Self {
        match *self {
            Self::Cast(v) => Self::Cast(map[v]),
            Self::Unary { op, value } => Self::Unary {
                op,
                value: map[value],
            },
            Self::Binary { op, lhs, rhs } => Self::Binary {
                op,
                lhs: map[lhs],
                rhs: map[rhs],
            },
            _ => self.clone(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub dest: ValueId,
    pub ty: Type,
    pub kind: InstKind,
    pub span: Span,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub ty: Type,
    pub span: Span,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Function {
    pub name: String,
    pub params: Vec<Param>,
    pub return_type: Type,
    pub instructions: Vec<Instruction>,
    pub return_value: ValueId,
    pub span: Span,
    pub cfg: Option<crate::cfg::Body>,
}
impl Function {
    pub fn value_type(&self, id: ValueId) -> Type {
        if let Some(body) = &self.cfg {
            body.value_types[id]
        } else {
            self.instructions[id].ty
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Array {
    pub name: String,
    pub element_type: Type,
    /// Initial values, including the C-required zero-filled tail. The length
    /// is the declared extent, independent of host pointer or integer width.
    pub values: Vec<u16>,
    pub read_only: bool,
    pub span: Span,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub functions: Vec<Function>,
    pub arrays: Vec<Array>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalError(pub String);
impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for EvalError {}

pub(crate) fn eval_unary(op: UnaryOp, ty: Type, value: u16) -> Result<u16, EvalError> {
    if ty == Type::BytePtr {
        return Err(EvalError("integer unary operation on a pointer".into()));
    }
    match op {
        UnaryOp::Not => Ok(!value & ty.mask()),
        UnaryOp::Neg if ty == Type::I16 && value == 0x8000 => Err(EvalError(
            "signed negation overflow is undefined in C".into(),
        )),
        UnaryOp::Neg => Ok(value.wrapping_neg() & ty.mask()),
    }
}
pub(crate) fn eval_binary(op: BinOp, ty: Type, a: u16, b: u16) -> Result<u16, EvalError> {
    use BinOp::*;
    if ty == Type::BytePtr {
        return Err(EvalError("integer binary operation on a pointer".into()));
    }
    if matches!(op, Shl | Shr) && b >= ty.bits() as u16 {
        return Err(EvalError(
            "shift count is negative or at least the promoted operand width".into(),
        ));
    }
    if ty == Type::I16 && matches!(op, Add | Sub | Mul | Shl) {
        let x = a as i16 as i32;
        let y = b as i16 as i32;
        let result = match op {
            Add => x + y,
            Sub => x - y,
            Mul => x * y,
            Shl => x << b,
            _ => unreachable!(),
        };
        if !(i16::MIN as i32..=i16::MAX as i32).contains(&result) || (op == Shl && x < 0) {
            return Err(EvalError(
                "signed arithmetic overflow is undefined in C".into(),
            ));
        }
        return Ok(result as u16);
    }
    let value = match op {
        Add => a.wrapping_add(b),
        Sub => a.wrapping_sub(b),
        Mul => a.wrapping_mul(b),
        And => a & b,
        Or => a | b,
        Xor => a ^ b,
        Shl => a << b,
        Shr if ty.is_signed() => ((a as i16) >> b) as u16,
        Shr => a >> b,
    };
    Ok(value & ty.mask())
}

/// Small executable specification used to check optimizer/backend behavior.
/// Signed right shift is arithmetic (the documented target implementation).
/// Undefined C overflow and invalid shifts are errors, not reference answers.
pub fn evaluate(function: &Function, args: &[u16]) -> Result<u16, EvalError> {
    if function.cfg.is_some() {
        return crate::cfg::evaluate(function, args);
    }
    if args.len() != function.params.len() {
        return Err(EvalError("incorrect argument count".into()));
    }
    let mut values = Vec::with_capacity(function.instructions.len());
    for inst in &function.instructions {
        let value = match inst.kind {
            InstKind::Param(i) => args[i] & inst.ty.mask(),
            InstKind::Const(v) => v,
            InstKind::Cast(v) => values[v] & inst.ty.mask(),
            InstKind::Unary { op, value } => eval_unary(op, inst.ty, values[value])?,
            InstKind::Binary { op, lhs, rhs } => {
                eval_binary(op, inst.ty, values[lhs], values[rhs])?
            }
        };
        values.push(value);
    }
    Ok(values[function.return_value])
}

pub fn evaluate_program(program: &Program, name: &str, args: &[u16]) -> Result<u16, EvalError> {
    Ok(crate::cfg::execute_program(program, name, args)?.return_value)
}
