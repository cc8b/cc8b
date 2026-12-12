//! Typed control-flow IR. Values are SSA; mutable C objects are explicit locals.
//! Keeping loads/stores visible makes loops and joins precise before promotion
//! to SSA, and prevents the scalar scheduler from moving observable effects.
use crate::ir::{self, Function, InstKind, Instruction, Program, Type, ValueId};
use crate::{Diagnostic, Span};

#[cfg(test)]
mod array_tests;
mod verify;
pub use verify::{verify, verify_program};
mod constraints;
pub use constraints::ValueConstraint;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContractKind {
    Assume,
    Prove,
    Assert,
}

pub type BlockId = usize;
pub type LocalId = usize;

/// Memory intrinsics retain byte significance until target lowering. This is
/// separate from the SSA integer value, which has no memory byte order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryKind {
    Byte,
    Word,
    High,
    Low,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteOrder {
    Little,
    Big,
}

impl MemoryKind {
    pub fn ty(self) -> Type {
        if self == Self::Word {
            Type::U16
        } else {
            Type::U8
        }
    }

    /// High/Low take the base address of a word, not an adjusted byte address.
    pub fn address(self, base: u16, order: ByteOrder) -> u16 {
        if matches!(
            (self, order),
            (Self::High, ByteOrder::Little) | (Self::Low, ByteOrder::Big)
        ) {
            base.wrapping_add(1)
        } else {
            base
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Local {
    pub name: String,
    pub ty: Type,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Body {
    pub locals: Vec<Local>,
    pub value_types: Vec<Type>,
    pub blocks: Vec<Block>,
    pub entry: BlockId,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub instructions: Vec<Inst>,
    pub terminator: Terminator,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NumberFormat {
    pub radix: u8,
    pub signed: bool,
    pub uppercase: bool,
    pub min_width: u8,
    pub zero_pad: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inst {
    Value(Instruction),
    /// A source-level obligation, resolved after reachability and inlining.
    Contract {
        condition: ValueId,
        kind: ContractKind,
        site: u16,
        span: Span,
    },
    /// Runtime guard on the original predicate; never justified by its own fact.
    Assert {
        condition: ValueId,
        site: u16,
        span: Span,
    },
    /// Identity snapshot whose facts apply only after the annotation point.
    Refine {
        dest: ValueId,
        value: ValueId,
        constraint: ValueConstraint,
        span: Span,
    },
    Load {
        dest: ValueId,
        local: LocalId,
        span: Span,
    },
    Store {
        local: LocalId,
        value: ValueId,
        span: Span,
    },
    /// Ordinary C array accesses, distinct from volatile device transactions.
    /// Object names survive inlining; indices retain signedness for UB checks.
    ArrayLoad {
        dest: ValueId,
        array: String,
        index: ValueId,
        element_type: Type,
        span: Span,
    },
    ArrayStore {
        array: String,
        index: ValueId,
        value: ValueId,
        element_type: Type,
        span: Span,
    },
    /// Volatile device-memory access: even an unused read is observable.
    Peek {
        dest: ValueId,
        address: ValueId,
        kind: MemoryKind,
        span: Span,
    },
    Poke {
        address: ValueId,
        value: ValueId,
        kind: MemoryKind,
        span: Span,
    },
    Compare {
        dest: ValueId,
        op: CompareOp,
        operand_type: Type,
        lhs: ValueId,
        rhs: ValueId,
        span: Span,
    },
    Call {
        dest: ValueId,
        callee: String,
        args: Vec<ValueId>,
        span: Span,
    },
    Printf {
        format: String,
        args: Vec<ValueId>,
        span: Span,
    },
    PutChar {
        value: ValueId,
        span: Span,
    },
    PrintNumber {
        value: ValueId,
        format: NumberFormat,
        span: Span,
    },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Terminator {
    Jump(BlockId),
    Branch {
        condition: ValueId,
        then_block: BlockId,
        else_block: BlockId,
    },
    Return(ValueId),
    Unreachable,
}
impl Inst {
    pub fn dest(&self) -> Option<ValueId> {
        match self {
            Self::Value(i) => Some(i.dest),
            Self::Load { dest, .. }
            | Self::Refine { dest, .. }
            | Self::ArrayLoad { dest, .. }
            | Self::Compare { dest, .. }
            | Self::Call { dest, .. }
            | Self::Peek { dest, .. } => Some(*dest),
            _ => None,
        }
    }
    pub fn span(&self) -> Span {
        match self {
            Self::Value(i) => i.span,
            Self::Load { span, .. }
            | Self::Refine { span, .. }
            | Self::Contract { span, .. }
            | Self::Assert { span, .. }
            | Self::Store { span, .. }
            | Self::ArrayLoad { span, .. }
            | Self::ArrayStore { span, .. }
            | Self::Peek { span, .. }
            | Self::Poke { span, .. }
            | Self::Compare { span, .. }
            | Self::Call { span, .. }
            | Self::Printf { span, .. }
            | Self::PutChar { span, .. }
            | Self::PrintNumber { span, .. } => *span,
        }
    }
    pub fn operands(&self) -> Vec<ValueId> {
        match self {
            Self::Value(i) => i.kind.operands(),
            Self::Load { .. } => vec![],
            Self::Contract { condition, .. } | Self::Assert { condition, .. } => vec![*condition],
            Self::Refine { value, .. } => vec![*value],
            Self::ArrayLoad { index, .. } => vec![*index],
            Self::ArrayStore { index, value, .. } => vec![*index, *value],
            Self::Peek { address, .. } => vec![*address],
            Self::Poke { address, value, .. } => vec![*address, *value],
            Self::Store { value, .. }
            | Self::PutChar { value, .. }
            | Self::PrintNumber { value, .. } => vec![*value],
            Self::Compare { lhs, rhs, .. } => vec![*lhs, *rhs],
            Self::Call { args, .. } | Self::Printf { args, .. } => args.clone(),
        }
    }
    pub fn remap(&self, values: &[ValueId], locals: &[LocalId]) -> Self {
        match self {
            Self::Contract {
                condition,
                kind,
                site,
                span,
            } => Self::Contract {
                condition: values[*condition],
                kind: *kind,
                site: *site,
                span: *span,
            },
            Self::Assert {
                condition,
                site,
                span,
            } => Self::Assert {
                condition: values[*condition],
                site: *site,
                span: *span,
            },
            Self::Refine {
                dest,
                value,
                constraint,
                span,
            } => Self::Refine {
                dest: values[*dest],
                value: values[*value],
                constraint: constraint.clone(),
                span: *span,
            },
            Self::Value(i) => Self::Value(Instruction {
                dest: values[i.dest],
                kind: i.kind.remap(values),
                ..i.clone()
            }),
            Self::Load { dest, local, span } => Self::Load {
                dest: values[*dest],
                local: locals[*local],
                span: *span,
            },
            Self::Store { local, value, span } => Self::Store {
                local: locals[*local],
                value: values[*value],
                span: *span,
            },
            Self::ArrayLoad {
                dest,
                array,
                index,
                element_type,
                span,
            } => Self::ArrayLoad {
                dest: values[*dest],
                array: array.clone(),
                index: values[*index],
                element_type: *element_type,
                span: *span,
            },
            Self::ArrayStore {
                array,
                index,
                value,
                element_type,
                span,
            } => Self::ArrayStore {
                array: array.clone(),
                index: values[*index],
                value: values[*value],
                element_type: *element_type,
                span: *span,
            },
            Self::Peek {
                dest,
                address,
                kind,
                span,
            } => Self::Peek {
                dest: values[*dest],
                address: values[*address],
                kind: *kind,
                span: *span,
            },
            Self::Poke {
                address,
                value,
                kind,
                span,
            } => Self::Poke {
                address: values[*address],
                value: values[*value],
                kind: *kind,
                span: *span,
            },
            Self::Compare {
                dest,
                op,
                operand_type,
                lhs,
                rhs,
                span,
            } => Self::Compare {
                dest: values[*dest],
                op: *op,
                operand_type: *operand_type,
                lhs: values[*lhs],
                rhs: values[*rhs],
                span: *span,
            },
            Self::Call {
                dest,
                callee,
                args,
                span,
            } => Self::Call {
                dest: values[*dest],
                callee: callee.clone(),
                args: args.iter().map(|v| values[*v]).collect(),
                span: *span,
            },
            Self::Printf { format, args, span } => Self::Printf {
                format: format.clone(),
                args: args.iter().map(|v| values[*v]).collect(),
                span: *span,
            },
            Self::PutChar { value, span } => Self::PutChar {
                value: values[*value],
                span: *span,
            },
            Self::PrintNumber {
                value,
                format,
                span,
            } => Self::PrintNumber {
                value: values[*value],
                format: *format,
                span: *span,
            },
        }
    }
}
impl Terminator {
    pub fn operands(&self) -> Vec<ValueId> {
        match self {
            Self::Branch { condition, .. } => vec![*condition],
            Self::Return(v) => vec![*v],
            _ => vec![],
        }
    }
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            Self::Jump(b) => vec![*b],
            Self::Branch {
                then_block,
                else_block,
                ..
            } => vec![*then_block, *else_block],
            _ => vec![],
        }
    }
    pub fn remap(&self, values: &[ValueId], blocks: &[BlockId]) -> Self {
        match self {
            Self::Jump(b) => Self::Jump(blocks[*b]),
            Self::Branch {
                condition,
                then_block,
                else_block,
            } => Self::Branch {
                condition: values[*condition],
                then_block: blocks[*then_block],
                else_block: blocks[*else_block],
            },
            Self::Return(v) => Self::Return(values[*v]),
            Self::Unreachable => Self::Unreachable,
        }
    }
}
impl Body {
    pub fn from_function(function: &Function) -> Self {
        function.cfg.clone().unwrap_or_else(|| Self {
            locals: vec![],
            value_types: function.instructions.iter().map(|i| i.ty).collect(),
            entry: 0,
            blocks: vec![Block {
                instructions: function
                    .instructions
                    .iter()
                    .cloned()
                    .map(Inst::Value)
                    .collect(),
                terminator: Terminator::Return(function.return_value),
            }],
        })
    }
    pub fn new_value(&mut self, ty: Type) -> ValueId {
        let id = self.value_types.len();
        self.value_types.push(ty);
        id
    }
    pub fn reachable(&self) -> Vec<bool> {
        let mut live = vec![false; self.blocks.len()];
        let mut work = vec![self.entry];
        while let Some(b) = work.pop() {
            if b >= live.len() || live[b] {
                continue;
            }
            live[b] = true;
            work.extend(self.blocks[b].terminator.successors());
        }
        live
    }
}

pub fn compare(op: CompareOp, ty: Type, lhs: u16, rhs: u16) -> u16 {
    let order = if ty.is_signed() {
        (lhs as i16).cmp(&(rhs as i16))
    } else {
        lhs.cmp(&rhs)
    };
    u16::from(match op {
        CompareOp::Eq => order.is_eq(),
        CompareOp::Ne => !order.is_eq(),
        CompareOp::Lt => order.is_lt(),
        CompareOp::Le => !order.is_gt(),
        CompareOp::Gt => order.is_gt(),
        CompareOp::Ge => !order.is_lt(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormatPart {
    Literal(Vec<u8>),
    Character(usize),
    Number(usize, NumberFormat),
}

/// Parse only the explicitly supported 16-bit output vocabulary. No format
/// parser, float conversion, or wider integer runtime is linked into the target.
pub fn parse_format(format: &str, args: usize, span: Span) -> Result<Vec<FormatPart>, Diagnostic> {
    let bytes = format.as_bytes();
    let mut pos = 0;
    let mut arg = 0;
    let mut result = Vec::new();
    let mut literal = Vec::new();
    while pos < bytes.len() && bytes[pos] != 0 {
        if bytes[pos] != b'%' {
            literal.push(bytes[pos]);
            pos += 1;
            continue;
        }
        pos += 1;
        if bytes.get(pos) == Some(&b'%') {
            literal.push(b'%');
            pos += 1;
            continue;
        }
        if !literal.is_empty() {
            result.push(FormatPart::Literal(std::mem::take(&mut literal)));
        }
        let zero_pad = bytes.get(pos) == Some(&b'0');
        let mut width = 0u16;
        while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
            width = width * 10 + u16::from(bytes[pos] - b'0');
            pos += 1;
            if width > 255 {
                return Err(Diagnostic::new(
                    "printf field width exceeds the byte-sized limit of 255",
                    span,
                ));
            }
        }
        let conversion = *bytes
            .get(pos)
            .ok_or_else(|| Diagnostic::new("unterminated printf conversion", span))?;
        pos += 1;
        if arg >= args {
            return Err(Diagnostic::new("printf format has too few arguments", span));
        }
        match conversion {
            b'c' if width==0 && !zero_pad => result.push(FormatPart::Character(arg)),
            b'd'|b'i'|b'u'|b'x'|b'X' => result.push(FormatPart::Number(arg,NumberFormat{radix:if matches!(conversion,b'x'|b'X'){16}else{10},signed:matches!(conversion,b'd'|b'i'),uppercase:conversion==b'X',min_width:width as u8,zero_pad})),
            _=>return Err(Diagnostic::new("unsupported printf conversion; use %c, %d, %i, %u, %x, %X or %% (integer width/zero padding allowed)",span)),
        }
        arg += 1;
    }
    if !literal.is_empty() {
        result.push(FormatPart::Literal(literal));
    }
    // C permits extra arguments; their evaluations are preserved before output.
    Ok(result)
}

pub fn format_number(value: u16, format: NumberFormat) -> Vec<u8> {
    let negative = format.signed && (value as i16) < 0;
    let magnitude = if negative {
        value.wrapping_neg()
    } else {
        value
    };
    let digits = match format.radix {
        16 if format.uppercase => format!("{magnitude:X}"),
        16 => format!("{magnitude:x}"),
        _ => magnitude.to_string(),
    };
    let padding =
        usize::from(format.min_width).saturating_sub(digits.len() + usize::from(negative));
    let mut out = Vec::new();
    if !format.zero_pad {
        out.extend(std::iter::repeat_n(b' ', padding));
    }
    if negative {
        out.push(b'-');
    }
    if format.zero_pad {
        out.extend(std::iter::repeat_n(b'0', padding));
    }
    out.extend(digits.bytes());
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Execution {
    pub return_value: u16,
    pub output: Vec<u8>,
    pub steps: usize,
}

pub fn execute_program(
    program: &Program,
    name: &str,
    args: &[u16],
) -> Result<Execution, ir::EvalError> {
    execute_program_with_memory(program, name, args, &mut [0; 65536])
}

/// Execute against the caller's shared address space using the current 6502
/// target's byte order. Calls within the program see the same memory.
pub fn execute_program_with_memory(
    program: &Program,
    name: &str,
    args: &[u16],
    memory: &mut [u8; 65536],
) -> Result<Execution, ir::EvalError> {
    execute_program_with_memory_order(program, name, args, memory, ByteOrder::Little)
}

pub fn execute_program_with_memory_order(
    program: &Program,
    name: &str,
    args: &[u16],
    memory: &mut [u8; 65536],
    order: ByteOrder,
) -> Result<Execution, ir::EvalError> {
    let function = program
        .functions
        .iter()
        .find(|f| f.name == name)
        .ok_or_else(|| ir::EvalError(format!("unknown function '{name}'")))?;
    let mut execution = Execution {
        return_value: 0,
        output: vec![],
        steps: 0,
    };
    execution.return_value = execute(
        function,
        Some(program),
        args,
        &mut execution,
        &mut EvaluationMemory::new(memory, order, Some(program)),
        0,
    )?;
    Ok(execution)
}
pub fn evaluate(function: &Function, args: &[u16]) -> Result<u16, ir::EvalError> {
    execute(
        function,
        None,
        args,
        &mut Execution {
            return_value: 0,
            output: vec![],
            steps: 0,
        },
        &mut EvaluationMemory::new(&mut [0; 65536], ByteOrder::Little, None),
        0,
    )
}
/// Arrays are language-level objects, separate from the explicit device arena.
/// Each public execution starts a program with its static initializers; nested
/// calls share this state. Array addresses/decay are not exposed in this subset.
struct EvaluationMemory<'a> {
    bytes: &'a mut [u8; 65536],
    order: ByteOrder,
    arrays: std::collections::HashMap<String, Vec<u16>>,
}
impl<'a> EvaluationMemory<'a> {
    fn new(bytes: &'a mut [u8; 65536], order: ByteOrder, program: Option<&Program>) -> Self {
        Self {
            bytes,
            order,
            arrays: program
                .into_iter()
                .flat_map(|p| &p.arrays)
                .map(|a| (a.name.clone(), a.values.clone()))
                .collect(),
        }
    }
    fn array_index(&self, array: &str, index: u16, ty: Type) -> Result<usize, ir::EvalError> {
        let values = self
            .arrays
            .get(array)
            .ok_or_else(|| ir::EvalError(format!("unknown array '{array}'")))?;
        if (ty == Type::I16 && (index as i16) < 0) || index as usize >= values.len() {
            return Err(ir::EvalError(format!(
                "array index out of bounds for '{array}' is undefined in C"
            )));
        }
        Ok(index as usize)
    }
}

fn execute(
    function: &Function,
    program: Option<&Program>,
    args: &[u16],
    execution: &mut Execution,
    memory: &mut EvaluationMemory<'_>,
    depth: usize,
) -> Result<u16, ir::EvalError> {
    if depth >= 64 {
        return Err(ir::EvalError("evaluation call-depth limit exceeded".into()));
    }
    if args.len() != function.params.len() {
        return Err(ir::EvalError("incorrect argument count".into()));
    }
    let body = Body::from_function(function);
    let mut values = vec![None; body.value_types.len()];
    let mut locals = vec![None; body.locals.len()];
    let mut block = body.entry;
    let get = |values: &[Option<u16>], id: usize| {
        values
            .get(id)
            .and_then(|v| *v)
            .ok_or_else(|| ir::EvalError(format!("read of undefined SSA value {id}")))
    };
    loop {
        execution.steps += 1;
        if execution.steps > 1_000_000 {
            return Err(ir::EvalError("evaluation step limit exceeded".into()));
        }
        let current = body
            .blocks
            .get(block)
            .ok_or_else(|| ir::EvalError("invalid block target".into()))?;
        for inst in &current.instructions {
            execution.steps += 1;
            if execution.steps > 1_000_000 {
                return Err(ir::EvalError("evaluation step limit exceeded".into()));
            }
            let value = match inst {
                Inst::Contract {
                    condition, span, ..
                }
                | Inst::Assert {
                    condition, span, ..
                } => {
                    if get(&values, *condition)? == 0 {
                        return Err(ir::EvalError(format!(
                            "contract failed at bytes {}..{}",
                            span.start, span.end
                        )));
                    }
                    None
                }
                Inst::Refine {
                    value,
                    constraint,
                    span,
                    ..
                } => {
                    let value = get(&values, *value)?;
                    if !constraint.contains(value) {
                        return Err(ir::EvalError(format!(
                            "contract failed at bytes {}..{}",
                            span.start, span.end
                        )));
                    }
                    Some(value)
                }
                Inst::Value(i) => Some(match i.kind {
                    InstKind::Param(index) => args[index] & i.ty.mask(),
                    InstKind::Const(v) => v & i.ty.mask(),
                    InstKind::Cast(v) => get(&values, v)? & i.ty.mask(),
                    InstKind::Unary { op, value } => {
                        ir::eval_unary(op, i.ty, get(&values, value)?)?
                    }
                    InstKind::Binary { op, lhs, rhs } => {
                        ir::eval_binary(op, i.ty, get(&values, lhs)?, get(&values, rhs)?)?
                    }
                }),
                Inst::Load { local, .. } => Some(locals[*local].ok_or_else(|| {
                    ir::EvalError(format!(
                        "read of uninitialized local '{}'",
                        body.locals[*local].name
                    ))
                })?),
                Inst::Store { local, value, .. } => {
                    locals[*local] = Some(get(&values, *value)? & body.locals[*local].ty.mask());
                    None
                }
                Inst::ArrayLoad { array, index, .. } => {
                    let index = memory.array_index(
                        array,
                        get(&values, *index)?,
                        body.value_types[*index],
                    )?;
                    Some(memory.arrays[array][index])
                }
                Inst::ArrayStore {
                    array,
                    index,
                    value,
                    element_type,
                    ..
                } => {
                    let object = program
                        .and_then(|p| p.arrays.iter().find(|a| a.name == *array))
                        .ok_or_else(|| ir::EvalError(format!("unknown array '{array}'")))?;
                    if object.read_only {
                        return Err(ir::EvalError(
                            "store to const array is undefined in C".into(),
                        ));
                    }
                    let index = memory.array_index(
                        array,
                        get(&values, *index)?,
                        body.value_types[*index],
                    )?;
                    memory.arrays.get_mut(array).unwrap()[index] =
                        get(&values, *value)? & element_type.mask();
                    None
                }
                Inst::Peek { address, kind, .. } => {
                    let address = kind.address(get(&values, *address)?, memory.order);
                    let first = memory.bytes[address as usize];
                    Some(if *kind == MemoryKind::Word {
                        let second = memory.bytes[address.wrapping_add(1) as usize];
                        match memory.order {
                            ByteOrder::Little => u16::from_le_bytes([first, second]),
                            ByteOrder::Big => u16::from_be_bytes([first, second]),
                        }
                    } else {
                        first as u16
                    })
                }
                Inst::Poke {
                    address,
                    value,
                    kind,
                    ..
                } => {
                    let address = kind.address(get(&values, *address)?, memory.order);
                    let value = get(&values, *value)?;
                    if *kind == MemoryKind::Word {
                        let bytes = match memory.order {
                            ByteOrder::Little => value.to_le_bytes(),
                            ByteOrder::Big => value.to_be_bytes(),
                        };
                        memory.bytes[address as usize] = bytes[0];
                        memory.bytes[address.wrapping_add(1) as usize] = bytes[1];
                    } else {
                        memory.bytes[address as usize] = value as u8;
                    }
                    None
                }
                Inst::Compare {
                    op,
                    operand_type,
                    lhs,
                    rhs,
                    ..
                } => Some(compare(
                    *op,
                    *operand_type,
                    get(&values, *lhs)?,
                    get(&values, *rhs)?,
                )),
                Inst::Call { callee, args, .. } => {
                    let p = program.ok_or_else(|| {
                        ir::EvalError("call evaluation requires the original program".into())
                    })?;
                    let f = p
                        .functions
                        .iter()
                        .find(|f| f.name == *callee)
                        .ok_or_else(|| ir::EvalError(format!("unknown function '{callee}'")))?;
                    let args = args
                        .iter()
                        .map(|v| get(&values, *v))
                        .collect::<Result<Vec<_>, _>>()?;
                    Some(execute(f, Some(p), &args, execution, memory, depth + 1)?)
                }
                Inst::Printf { format, args, span } => {
                    for part in parse_format(format, args.len(), *span)
                        .map_err(|e| ir::EvalError(e.message))?
                    {
                        match part {
                            FormatPart::Literal(bytes) => execution.output.extend(bytes),
                            FormatPart::Character(i) => {
                                execution.output.push(get(&values, args[i])? as u8)
                            }
                            FormatPart::Number(i, f) => execution
                                .output
                                .extend(format_number(get(&values, args[i])?, f)),
                        }
                    }
                    None
                }
                Inst::PutChar { value, .. } => {
                    execution.output.push(get(&values, *value)? as u8);
                    None
                }
                Inst::PrintNumber { value, format, .. } => {
                    execution
                        .output
                        .extend(format_number(get(&values, *value)?, *format));
                    None
                }
            };
            if let Some(value) = value {
                values[inst.dest().unwrap()] = Some(value);
            }
        }
        block = match current.terminator {
            Terminator::Jump(target) => target,
            Terminator::Branch {
                condition,
                then_block,
                else_block,
            } => {
                if get(&values, condition)? != 0 {
                    then_block
                } else {
                    else_block
                }
            }
            Terminator::Return(v) => return Ok(get(&values, v)? & function.return_type.mask()),
            Terminator::Unreachable => {
                return Err(ir::EvalError(
                    "execution reached a path without a return".into(),
                ))
            }
        };
    }
}
