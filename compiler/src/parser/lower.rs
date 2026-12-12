//! AST-to-CFG lowering. Mutable objects have explicit slots; expression values
//! are SSA and never reused across control-flow edges without a local store.
use super::*;
use cfg::{Block, BlockId, Body, Inst, Local, LocalId, Terminator};

type Assigned = HashSet<LocalId>;
#[derive(Clone, Copy)]
struct Binding {
    local: LocalId,
    ty: Type,
}
#[derive(Clone)]
struct Signature {
    params: Vec<Type>,
    result: Type,
}
#[derive(Clone, Copy)]
struct ArrayInfo {
    ty: Type,
    length: usize,
    read_only: bool,
    declaration: Span,
}
struct Loop {
    break_to: BlockId,
    continue_to: BlockId,
    breaks: Vec<Assigned>,
    continues: Vec<Assigned>,
}
struct Builder<'a> {
    body: Body,
    current: Option<BlockId>,
    scopes: Vec<HashMap<String, Binding>>,
    assigned: Assigned,
    constants: Vec<Option<u16>>,
    loops: Vec<Loop>,
    signatures: &'a HashMap<String, Signature>,
    arrays: &'a HashMap<String, ArrayInfo>,
    checked_annotations: &'a mut Vec<annotations::CheckedAnnotation>,
    return_type: Type,
    // Detached, provably skipped code still receives name/type diagnostics;
    // uninitialized reads and arithmetic UB there cannot occur at runtime.
    dead: bool,
}

pub(super) fn program(ast: AstProgram) -> Result<Program, Diagnostic> {
    program_with_annotations(ast).map(|(program, _)| program)
}

pub(super) fn program_with_annotations(
    ast: AstProgram,
) -> Result<(Program, Vec<annotations::CheckedAnnotation>), Diagnostic> {
    let AstProgram { functions, arrays } = ast;
    let signatures = functions
        .iter()
        .map(|f| {
            (
                f.name.clone(),
                Signature {
                    params: f.params.iter().map(|p| p.ty).collect(),
                    result: f.return_type,
                },
            )
        })
        .collect();
    let array_info = arrays
        .iter()
        .map(|array| {
            (
                array.name.clone(),
                ArrayInfo {
                    ty: array.element_type,
                    length: array.values.len(),
                    read_only: array.read_only,
                    declaration: array.span,
                },
            )
        })
        .collect();
    let mut output = Program {
        functions: Vec::new(),
        arrays,
    };
    let mut checked_annotations = Vec::new();
    for function in functions {
        let mut b = Builder {
            body: Body {
                locals: Vec::new(),
                value_types: Vec::new(),
                blocks: vec![Block {
                    instructions: Vec::new(),
                    terminator: Terminator::Unreachable,
                }],
                entry: 0,
            },
            current: Some(0),
            scopes: vec![HashMap::new()],
            assigned: HashSet::new(),
            constants: Vec::new(),
            loops: Vec::new(),
            signatures: &signatures,
            arrays: &array_info,
            checked_annotations: &mut checked_annotations,
            return_type: function.return_type,
            dead: false,
        };
        for (index, param) in function.params.iter().enumerate() {
            let binding = b.declare(&param.name, param.ty, param.span)?;
            let value = b.value(param.ty, InstKind::Param(index), param.span)?;
            b.store(binding, value, param.span);
        }
        // Parameters and declarations at the function body's outer level share
        // one C scope. Nested blocks create scopes below that level.
        let StmtKind::Block(statements) = &function.body.kind else {
            unreachable!()
        };
        for statement in statements {
            b.statement(statement)?;
        }
        if b.current.is_some() {
            return Err(Diagnostic::new(
                "not every reachable path returns a value",
                function.body.span,
            ));
        }
        output.functions.push(Function {
            name: function.name,
            params: function.params,
            return_type: function.return_type,
            instructions: Vec::new(),
            return_value: 0,
            span: function.span,
            cfg: Some(b.body),
        });
    }
    Ok((output, checked_annotations))
}

impl Builder<'_> {
    fn block(&mut self) -> BlockId {
        let id = self.body.blocks.len();
        self.body.blocks.push(Block {
            instructions: Vec::new(),
            terminator: Terminator::Unreachable,
        });
        id
    }
    fn emit(&mut self, inst: Inst) {
        self.body.blocks[self.current.expect("expression requires a current block")]
            .instructions
            .push(inst);
    }
    fn end(&mut self, terminator: Terminator) {
        if let Some(block) = self.current.take() {
            self.body.blocks[block].terminator = terminator;
        }
    }
    fn goto(&mut self, target: BlockId) {
        self.end(Terminator::Jump(target));
    }
    fn id(&mut self, ty: Type, constant: Option<u16>) -> ValueId {
        self.constants.push(constant);
        self.body.new_value(ty)
    }
    fn ty(&self, value: ValueId) -> Type {
        self.body.value_types[value]
    }
    fn value(&mut self, ty: Type, kind: InstKind, span: Span) -> Result<ValueId, Diagnostic> {
        let evaluated = match kind {
            InstKind::Param(_) => None,
            InstKind::Const(value) => Some(Ok(value & ty.mask())),
            InstKind::Cast(value) => self.constants[value].map(|v| Ok(v & ty.mask())),
            InstKind::Unary { op, value } => self.constants[value].map(|v| eval_unary(op, ty, v)),
            InstKind::Binary { op, lhs, rhs } => {
                if !self.dead
                    && matches!(op, BinOp::Shl | BinOp::Shr)
                    && self.constants[rhs].is_some_and(|count| count >= u16::from(ty.bits()))
                {
                    return Err(Diagnostic::new(
                        "constant shift count is negative or at least the promoted operand width",
                        span,
                    ));
                }
                self.constants[lhs]
                    .zip(self.constants[rhs])
                    .map(|(a, b)| eval_binary(op, ty, a, b))
            }
        };
        let constant = match evaluated {
            Some(Ok(value)) => Some(value),
            Some(Err(error)) if !self.dead => {
                return Err(Diagnostic::new(
                    format!("invalid constant expression: {error}"),
                    span,
                ))
            }
            _ => None,
        };
        let dest = self.id(ty, constant);
        self.emit(Inst::Value(Instruction {
            dest,
            ty,
            kind,
            span,
        }));
        Ok(dest)
    }
    fn cast(&mut self, value: ValueId, ty: Type, span: Span) -> Result<ValueId, Diagnostic> {
        if self.ty(value) == ty {
            Ok(value)
        } else if self.ty(value) == Type::BytePtr || ty == Type::BytePtr {
            Err(Diagnostic::new("implicit pointer/integer conversions are not supported; use addrof or toptr explicitly", span))
        } else {
            self.value(ty, InstKind::Cast(value), span)
        }
    }
    fn require_integer(&self, value: ValueId, span: Span) -> Result<(), Diagnostic> {
        if self.ty(value) == Type::BytePtr {
            Err(Diagnostic::new("pointer arithmetic, comparisons, conditions, and integer uses are not supported; use addrof explicitly", span))
        } else {
            Ok(())
        }
    }
    fn condition_value(&mut self, expression: &Expr) -> Result<ValueId, Diagnostic> {
        let value = self.expression(expression)?;
        self.require_integer(value, expression.span)?;
        Ok(value)
    }
    fn declare(&mut self, name: &str, ty: Type, span: Span) -> Result<Binding, Diagnostic> {
        if self.scopes.last().unwrap().contains_key(name) {
            return Err(Diagnostic::new(
                "duplicate local or parameter name in this scope",
                span,
            ));
        }
        let local = self.body.locals.len();
        self.body.locals.push(Local {
            name: name.into(),
            ty,
        });
        let binding = Binding { local, ty };
        self.scopes.last_mut().unwrap().insert(name.into(), binding);
        Ok(binding)
    }
    fn find(&self, name: &str) -> Option<Binding> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }
    fn binding(&self, name: &str, span: Span) -> Result<Binding, Diagnostic> {
        if let Some(binding) = self.find(name) {
            return Ok(binding);
        }
        if self.declared_array(name, span)?.is_some() {
            return Err(Diagnostic::new(format!("array '{name}' requires an index; array decay and whole-array assignment are not implemented"), span));
        }
        Err(Diagnostic::new(format!("unknown variable '{name}'"), span))
    }
    fn declared_array(&self, name: &str, span: Span) -> Result<Option<ArrayInfo>, Diagnostic> {
        let array = self.arrays.get(name).copied();
        if array.is_some_and(|array| array.declaration.start > span.start) {
            return Err(Diagnostic::new(
                format!("array '{name}' is not declared before this use"),
                span,
            ));
        }
        Ok(array)
    }
    fn array(&self, name: &str, span: Span) -> Result<ArrayInfo, Diagnostic> {
        if self.find(name).is_some() {
            let shadow = if self
                .arrays
                .get(name)
                .is_some_and(|array| array.declaration.start < span.start)
            {
                "; it shadows the file-scope array"
            } else {
                ""
            };
            return Err(Diagnostic::new(format!("local or parameter '{name}' is not an array{shadow}; pointer indexing is not implemented"), span));
        }
        self.declared_array(name, span)?
            .ok_or_else(|| Diagnostic::new(format!("unknown file-scope array '{name}'"), span))
    }
    fn array_index(&mut self, expression: &Expr, array: ArrayInfo) -> Result<ValueId, Diagnostic> {
        let value = self.expression(expression)?;
        self.require_integer(value, expression.span)?;
        // Subscripting itself does not need a wider temporary: a bare byte
        // already represents exactly 0..255. Arithmetic inside the index has
        // performed its usual C promotions during expression lowering.
        let ty = self.ty(value);
        // Retain signedness until the evaluator checks bounds: converting -1
        // to unsigned can hide an invalid negative index in a large byte array.
        if !self.dead
            && self.constants[value].is_some_and(|index| {
                (ty.is_signed() && (index as i16) < 0) || usize::from(index) >= array.length
            })
        {
            return Err(Diagnostic::new(
                "constant array index is outside the declared extent",
                expression.span,
            ));
        }
        Ok(value)
    }
    fn load(&mut self, name: &str, span: Span) -> Result<ValueId, Diagnostic> {
        let binding = self.binding(name, span)?;
        if !self.dead && !self.assigned.contains(&binding.local) {
            return Err(Diagnostic::new(
                format!("read of uninitialized local '{name}'"),
                span,
            ));
        }
        let dest = self.id(binding.ty, None);
        self.emit(Inst::Load {
            dest,
            local: binding.local,
            span,
        });
        Ok(dest)
    }
    fn store(&mut self, binding: Binding, value: ValueId, span: Span) {
        self.emit(Inst::Store {
            local: binding.local,
            value,
            span,
        });
        self.assigned.insert(binding.local);
    }
    fn pop_scope(&mut self) {
        for binding in self.scopes.pop().unwrap().values() {
            self.assigned.remove(&binding.local);
        }
    }
    fn compare(
        &mut self,
        op: CompareOp,
        ty: Type,
        lhs: ValueId,
        rhs: ValueId,
        span: Span,
    ) -> ValueId {
        let constant = self.constants[lhs]
            .zip(self.constants[rhs])
            .map(|(a, b)| cfg::compare(op, ty, a, b));
        let dest = self.id(Type::I16, constant);
        self.emit(Inst::Compare {
            dest,
            op,
            operand_type: ty,
            lhs,
            rhs,
            span,
        });
        dest
    }
    fn boolean(
        &mut self,
        value: ValueId,
        inverted: bool,
        span: Span,
    ) -> Result<ValueId, Diagnostic> {
        self.require_integer(value, span)?;
        let ty = self.ty(value);
        let zero = self.value(ty, InstKind::Const(0), span)?;
        Ok(self.compare(
            if inverted {
                CompareOp::Eq
            } else {
                CompareOp::Ne
            },
            ty,
            value,
            zero,
            span,
        ))
    }
    fn branch(
        &mut self,
        condition: ValueId,
        then_block: BlockId,
        else_block: BlockId,
    ) -> Option<bool> {
        let known = self.constants[condition].map(|value| value != 0);
        self.end(match known {
            Some(true) => Terminator::Jump(then_block),
            Some(false) => Terminator::Jump(else_block),
            None => Terminator::Branch {
                condition,
                then_block,
                else_block,
            },
        });
        known
    }
    fn expression(&mut self, expr: &Expr) -> Result<ValueId, Diagnostic> {
        let span = expr.span;
        match &expr.kind {
            ExprKind::Constant(ty, value) => self.value(*ty, InstKind::Const(*value), span),
            ExprKind::Variable(name) => self.load(name, span),
            ExprKind::Index { name, index } => {
                let array = self.array(name, span)?;
                let index = self.array_index(index, array)?;
                let dest = self.id(array.ty, None);
                self.emit(Inst::ArrayLoad {
                    dest,
                    array: name.clone(),
                    index,
                    element_type: array.ty,
                    span,
                });
                Ok(dest)
            }
            ExprKind::Cast(ty, value) => {
                let value = self.expression(value)?;
                if *ty == Type::BytePtr || self.ty(value) == Type::BytePtr {
                    return Err(Diagnostic::new(
                        "pointer casts are not supported; use addrof or toptr explicitly",
                        span,
                    ));
                }
                self.cast(value, *ty, span)
            }
            ExprKind::Unary(op, value) => {
                let value = self.expression(value)?;
                if matches!(op, AstUnary::LogicalNot) {
                    return self.boolean(value, true, span);
                }
                self.require_integer(value, span)?;
                let ty = self.ty(value).promoted();
                let value = self.cast(value, ty, span)?;
                match op {
                    AstUnary::Plus => Ok(value),
                    AstUnary::Neg => self.value(
                        ty,
                        InstKind::Unary {
                            op: UnaryOp::Neg,
                            value,
                        },
                        span,
                    ),
                    AstUnary::BitNot => self.value(
                        ty,
                        InstKind::Unary {
                            op: UnaryOp::Not,
                            value,
                        },
                        span,
                    ),
                    AstUnary::LogicalNot => unreachable!(),
                }
            }
            ExprKind::Binary(AstBinary::LogicalAnd, lhs, rhs) => self.logical(lhs, rhs, true, span),
            ExprKind::Binary(AstBinary::LogicalOr, lhs, rhs) => self.logical(lhs, rhs, false, span),
            ExprKind::Binary(op, lhs, rhs) => {
                // One explicitly chosen C-permitted order: left before right.
                let lhs = self.expression(lhs)?;
                let rhs = self.expression(rhs)?;
                self.require_integer(lhs, span)?;
                self.require_integer(rhs, span)?;
                let lt = self.ty(lhs).promoted();
                let rt = self.ty(rhs).promoted();
                let shift = matches!(op, AstBinary::Arithmetic(BinOp::Shl | BinOp::Shr));
                let ty = if shift {
                    lt
                } else if lt == Type::U16 || rt == Type::U16 {
                    Type::U16
                } else {
                    Type::I16
                };
                let lhs = self.cast(lhs, ty, span)?;
                let rhs = self.cast(rhs, if shift { rt } else { ty }, span)?;
                match op {
                    AstBinary::Arithmetic(op) => {
                        self.value(ty, InstKind::Binary { op: *op, lhs, rhs }, span)
                    }
                    AstBinary::Compare(op) => Ok(self.compare(*op, ty, lhs, rhs, span)),
                    _ => unreachable!(),
                }
            }
            ExprKind::Call(name, args) => {
                if self.find(name).is_some() {
                    return Err(Diagnostic::new(
                        format!("called object '{name}' is a local, not a function"),
                        span,
                    ));
                }
                if self.declared_array(name, span)?.is_some() {
                    return Err(Diagnostic::new(
                        format!("called object '{name}' is an array, not a function"),
                        span,
                    ));
                }
                if matches!(name.as_str(), "toptr" | "addrof") {
                    if args.len() != 1 {
                        return Err(Diagnostic::new(
                            format!("{name} expects 1 argument, got {}", args.len()),
                            span,
                        ));
                    }
                    let value = self.expression(&args[0])?;
                    if name == "toptr" {
                        self.require_integer(value, args[0].span)?;
                        let address = self.cast(value, Type::U16, args[0].span)?;
                        return self.value(Type::BytePtr, InstKind::Cast(address), span);
                    }
                    if self.ty(value) != Type::BytePtr {
                        return Err(Diagnostic::new(
                            "addrof requires a volatile uint8_t * pointer",
                            args[0].span,
                        ));
                    }
                    return self.value(Type::U16, InstKind::Cast(value), span);
                }
                if let Some(kind) = memory_kind(name) {
                    if args.len() != 1 {
                        return Err(Diagnostic::new(
                            format!("{name} expects 1 address argument, got {}", args.len()),
                            span,
                        ));
                    }
                    let address = self.expression(&args[0])?;
                    let address = self.cast(address, Type::U16, args[0].span)?;
                    let dest = self.id(
                        if kind == cfg::MemoryKind::Word {
                            Type::U16
                        } else {
                            Type::U8
                        },
                        None,
                    );
                    // Reads are explicit observable instructions, even when the
                    // resulting expression value is not subsequently used.
                    self.emit(Inst::Peek {
                        dest,
                        address,
                        kind,
                        span,
                    });
                    return Ok(dest);
                }
                let signature =
                    self.signatures.get(name).cloned().ok_or_else(|| {
                        Diagnostic::new(format!("unknown function '{name}'"), span)
                    })?;
                if signature.params.len() != args.len() {
                    return Err(Diagnostic::new(
                        format!(
                            "function '{name}' expects {} arguments, got {}",
                            signature.params.len(),
                            args.len()
                        ),
                        span,
                    ));
                }
                let mut values = Vec::new();
                for (arg, ty) in args.iter().zip(signature.params) {
                    let value = self.expression(arg)?;
                    values.push(self.cast(value, ty, arg.span)?);
                }
                let dest = self.id(signature.result, None);
                self.emit(Inst::Call {
                    dest,
                    callee: name.clone(),
                    args: values,
                    span,
                });
                Ok(dest)
            }
        }
    }
    fn logical(
        &mut self,
        lhs: &Expr,
        rhs: &Expr,
        and: bool,
        span: Span,
    ) -> Result<ValueId, Diagnostic> {
        let lhs = self.expression(lhs)?;
        self.require_integer(lhs, span)?;
        let rhs_block = self.block();
        let skip_block = self.block();
        let merge = self.block();
        let known = self.branch(
            lhs,
            if and { rhs_block } else { skip_block },
            if and { skip_block } else { rhs_block },
        );
        let local = self.body.locals.len();
        self.body.locals.push(Local {
            name: format!("$logical{local}"),
            ty: Type::I16,
        });
        let binding = Binding {
            local,
            ty: Type::I16,
        };
        let assigned = self.assigned.clone();
        let parent_dead = self.dead;
        self.current = Some(skip_block);
        self.dead = parent_dead || known == Some(and);
        let skipped = self.value(Type::I16, InstKind::Const(u16::from(!and)), span)?;
        self.store(binding, skipped, span);
        self.goto(merge);
        self.current = Some(rhs_block);
        self.assigned = assigned.clone();
        self.dead = parent_dead || known == Some(!and);
        let rhs = self.expression(rhs)?;
        let rhs = self.boolean(rhs, false, span)?;
        self.store(binding, rhs, span);
        self.goto(merge);
        self.current = Some(merge);
        self.assigned = assigned;
        self.dead = parent_dead;
        let dest = self.id(
            Type::I16,
            match known {
                Some(v) if v != and => Some(u16::from(!and)),
                Some(_) => self.constants[rhs],
                None if self.constants[rhs] == Some(u16::from(!and)) => Some(u16::from(!and)),
                _ => None,
            },
        );
        self.emit(Inst::Load { dest, local, span });
        Ok(dest)
    }
    fn collect_end(&mut self, target: BlockId, paths: &mut Vec<Assigned>) {
        if self.current.is_some() {
            if !self.dead {
                paths.push(self.assigned.clone());
            }
            self.goto(target);
        }
    }
    fn join(&mut self, block: BlockId, paths: Vec<Assigned>) {
        if let Some(mut assigned) = paths.first().cloned() {
            for path in &paths[1..] {
                assigned.retain(|local| path.contains(local));
            }
            self.assigned = assigned;
            self.current = Some(block);
        } else {
            self.current = None;
        }
    }
    fn statement(&mut self, statement: &Stmt) -> Result<(), Diagnostic> {
        if self.current.is_none() {
            // Still check syntax-resolved names/types in unreachable statements.
            // A detached block prevents those statements from becoming live.
            let assigned = self.assigned.clone();
            let dead = self.dead;
            self.current = Some(self.block());
            self.dead = true;
            self.statement_inner(statement)?;
            self.current = None;
            self.assigned = assigned;
            self.dead = dead;
            Ok(())
        } else {
            self.statement_inner(statement)
        }
    }
    fn statement_inner(&mut self, statement: &Stmt) -> Result<(), Diagnostic> {
        let span = statement.span;
        match &statement.kind {
            StmtKind::Empty => {}
            StmtKind::Block(statements) => {
                self.scopes.push(HashMap::new());
                for statement in statements {
                    self.statement(statement)?;
                }
                self.pop_scope();
            }
            StmtKind::Declare { name, ty, init } => {
                // Bind first: `int x=x;` reads this new, uninitialized object.
                let binding = self.declare(name, *ty, span)?;
                if let Some(init) = init {
                    let value = self.expression(init)?;
                    let value = self.cast(value, *ty, span)?;
                    self.store(binding, value, span);
                }
            }
            StmtKind::Assign { name, value } => {
                let binding = self.binding(name, span)?;
                let value = self.expression(value)?;
                let value = self.cast(value, binding.ty, span)?;
                self.store(binding, value, span);
            }
            StmtKind::ArrayAssign { name, index, value } => {
                let array = self.array(name, span)?;
                if array.read_only {
                    return Err(Diagnostic::new(
                        format!("cannot assign to read-only array '{name}'"),
                        span,
                    ));
                }
                // A permitted C evaluation order, consistent with all other
                // expression lowering: evaluate index once, then value once.
                let index = self.array_index(index, array)?;
                let value = self.expression(value)?;
                let value = self.cast(value, array.ty, span)?;
                self.emit(Inst::ArrayStore {
                    array: name.clone(),
                    index,
                    value,
                    element_type: array.ty,
                    span,
                });
            }
            StmtKind::Increment { name, decrement } => {
                let binding = self.binding(name, span)?;
                let value = self.load(name, span)?;
                self.require_integer(value, span)?;
                let ty = binding.ty.promoted();
                let value = self.cast(value, ty, span)?;
                let one = self.value(ty, InstKind::Const(1), span)?;
                let value = self.value(
                    ty,
                    InstKind::Binary {
                        op: if *decrement { BinOp::Sub } else { BinOp::Add },
                        lhs: value,
                        rhs: one,
                    },
                    span,
                )?;
                let value = self.cast(value, binding.ty, span)?;
                self.store(binding, value, span);
            }
            StmtKind::Expression(expr) => {
                self.expression(expr)?;
            }
            StmtKind::Printf { format, args } => {
                if self.find("printf").is_some() {
                    return Err(Diagnostic::new(
                        "called object 'printf' is a local, not the output builtin",
                        span,
                    ));
                }
                cfg::parse_format(format, args.len(), span)?;
                let mut values = Vec::new();
                for arg in args {
                    let value = self.expression(arg)?;
                    self.require_integer(value, arg.span)?;
                    values.push(self.cast(value, self.ty(value).promoted(), arg.span)?);
                }
                self.emit(Inst::Printf {
                    format: format.clone(),
                    args: values,
                    span,
                });
            }
            StmtKind::Poke { kind, args } => {
                let name = match kind {
                    cfg::MemoryKind::Byte => "poke",
                    cfg::MemoryKind::Word => "pokew",
                    cfg::MemoryKind::High => "pokeh",
                    cfg::MemoryKind::Low => "pokel",
                };
                if self.find(name).is_some() {
                    return Err(Diagnostic::new(
                        format!("called object '{name}' is a local, not the memory builtin"),
                        span,
                    ));
                }
                if args.len() != 2 {
                    return Err(Diagnostic::new(
                        format!(
                            "{name} expects address and value arguments, got {}",
                            args.len()
                        ),
                        span,
                    ));
                }
                // Preserve a single evaluation in the compiler's documented
                // left-to-right order, including nested reads and scalar calls.
                let address = self.expression(&args[0])?;
                let address = self.cast(address, Type::U16, args[0].span)?;
                let value = self.expression(&args[1])?;
                let value = self.cast(
                    value,
                    if *kind == cfg::MemoryKind::Word {
                        Type::U16
                    } else {
                        Type::U8
                    },
                    args[1].span,
                )?;
                self.emit(Inst::Poke {
                    address,
                    value,
                    kind: *kind,
                    span,
                });
            }
            StmtKind::Contract {
                kind,
                predicate,
                site,
            } => {
                let analysis =
                    annotations::analyze(predicate, |name, span| Ok(self.binding(name, span)?.ty))?;
                // Compute the complete predicate using the old local values.
                // In particular no Refine can help prove/check its own input.
                let condition = self.expression(predicate)?;
                self.emit(Inst::Contract {
                    condition,
                    kind: *kind,
                    site: *site,
                    span,
                });
                self.checked_annotations
                    .push(annotations::CheckedAnnotation {
                        span,
                        predicate: analysis.checked_predicate,
                        site: *site,
                    });
                for refinement in analysis.refinements {
                    let binding = self.binding(&refinement.name, refinement.span)?;
                    // A repeated && clause refines the newest snapshot. Later
                    // assignments replace this local value normally; joins and
                    // loops cannot globally attach facts to a mutable name.
                    let value = self.load(&refinement.name, refinement.span)?;
                    let dest = self.id(binding.ty, None);
                    self.emit(Inst::Refine {
                        dest,
                        value,
                        constraint: refinement.constraint,
                        span: refinement.span,
                    });
                    self.store(binding, dest, refinement.span);
                }
            }
            StmtKind::Return(expr) => {
                let value = self.expression(expr)?;
                let value = self.cast(value, self.return_type, span)?;
                self.end(Terminator::Return(value));
            }
            StmtKind::If {
                condition,
                then_stmt,
                else_stmt,
            } => self.if_statement(condition, then_stmt, else_stmt.as_deref())?,
            StmtKind::While { condition, body } => self.while_statement(condition, body)?,
            StmtKind::DoWhile { body, condition } => self.do_statement(body, condition)?,
            StmtKind::For {
                init,
                condition,
                step,
                body,
            } => self.for_statement(init.as_deref(), condition.as_ref(), step.as_deref(), body)?,
            StmtKind::Break | StmtKind::Continue => {
                let is_break = matches!(statement.kind, StmtKind::Break);
                let context = self.loops.last_mut().ok_or_else(|| {
                    Diagnostic::new("break/continue is valid only inside a loop", span)
                })?;
                if !self.dead {
                    if is_break {
                        context.breaks.push(self.assigned.clone());
                    } else {
                        context.continues.push(self.assigned.clone());
                    }
                }
                let target = if is_break {
                    context.break_to
                } else {
                    context.continue_to
                };
                self.goto(target);
            }
        }
        Ok(())
    }
    fn if_statement(
        &mut self,
        condition: &Expr,
        then_stmt: &Stmt,
        else_stmt: Option<&Stmt>,
    ) -> Result<(), Diagnostic> {
        let condition = self.condition_value(condition)?;
        let yes = self.block();
        let no = self.block();
        let merge = self.block();
        let known = self.branch(condition, yes, no);
        let assigned = self.assigned.clone();
        let dead = self.dead;
        let mut paths = Vec::new();
        self.current = Some(yes);
        self.dead = dead || known == Some(false);
        self.statement(then_stmt)?;
        self.collect_end(merge, &mut paths);
        self.current = Some(no);
        self.assigned = assigned;
        self.dead = dead || known == Some(true);
        if let Some(statement) = else_stmt {
            self.statement(statement)?;
        }
        self.collect_end(merge, &mut paths);
        self.dead = dead;
        self.join(merge, paths);
        Ok(())
    }
    fn while_statement(&mut self, condition: &Expr, body: &Stmt) -> Result<(), Diagnostic> {
        let check = self.block();
        let run = self.block();
        let exit = self.block();
        self.goto(check);
        self.current = Some(check);
        let condition = self.condition_value(condition)?;
        let known = self.branch(condition, run, exit);
        let incoming = self.assigned.clone();
        let dead = self.dead;
        self.loops.push(Loop {
            break_to: exit,
            continue_to: check,
            breaks: Vec::new(),
            continues: Vec::new(),
        });
        self.current = Some(run);
        self.dead = dead || known == Some(false);
        self.statement(body)?;
        self.goto(check);
        let context = self.loops.pop().unwrap();
        let mut paths = context.breaks;
        if !dead && known != Some(true) {
            paths.push(incoming);
        }
        self.dead = dead;
        self.join(exit, paths);
        Ok(())
    }
    fn do_statement(&mut self, body: &Stmt, condition: &Expr) -> Result<(), Diagnostic> {
        let run = self.block();
        let check = self.block();
        let exit = self.block();
        self.goto(run);
        self.current = Some(run);
        let incoming = self.assigned.clone();
        let dead = self.dead;
        self.loops.push(Loop {
            break_to: exit,
            continue_to: check,
            breaks: Vec::new(),
            continues: Vec::new(),
        });
        self.statement(body)?;
        let mut context = self.loops.pop().unwrap();
        self.collect_end(check, &mut context.continues);
        let condition_live = !context.continues.is_empty();
        self.join(check, context.continues);
        if self.current.is_none() {
            self.current = Some(check);
            self.assigned = incoming;
        }
        self.dead = dead || !condition_live;
        let condition = self.condition_value(condition)?;
        let known = self.branch(condition, run, exit);
        if condition_live && known != Some(true) {
            context.breaks.push(self.assigned.clone());
        }
        self.dead = dead;
        self.join(exit, context.breaks);
        Ok(())
    }
    fn for_statement(
        &mut self,
        init: Option<&Stmt>,
        condition: Option<&Expr>,
        step: Option<&Stmt>,
        body: &Stmt,
    ) -> Result<(), Diagnostic> {
        self.scopes.push(HashMap::new());
        if let Some(init) = init {
            self.statement(init)?;
        }
        let check = self.block();
        let run = self.block();
        let advance = self.block();
        let exit = self.block();
        self.goto(check);
        self.current = Some(check);
        let condition = if let Some(condition) = condition {
            self.condition_value(condition)?
        } else {
            self.value(Type::I16, InstKind::Const(1), body.span)?
        };
        let known = self.branch(condition, run, exit);
        let incoming = self.assigned.clone();
        let dead = self.dead;
        self.loops.push(Loop {
            break_to: exit,
            continue_to: advance,
            breaks: Vec::new(),
            continues: Vec::new(),
        });
        self.current = Some(run);
        self.dead = dead || known == Some(false);
        self.statement(body)?;
        let mut context = self.loops.pop().unwrap();
        self.collect_end(advance, &mut context.continues);
        let step_live = !context.continues.is_empty();
        self.join(advance, context.continues);
        if self.current.is_none() {
            self.current = Some(advance);
            self.assigned = incoming.clone();
        }
        self.dead = dead || !step_live;
        if let Some(step) = step {
            self.statement(step)?;
        }
        self.goto(check);
        if !dead && known != Some(true) {
            context.breaks.push(incoming);
        }
        self.dead = dead;
        self.join(exit, context.breaks);
        self.pop_scope();
        Ok(())
    }
}
