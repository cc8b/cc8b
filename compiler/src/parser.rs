//! Parse the scalar C subset into an AST, resolve all function signatures, then
//! lower structured control flow to explicit blocks and mutable local slots.
//! Keeping syntax separate from lowering makes forward calls and lexical scope
//! independent of source order without guessing signatures or dropping code.
use crate::cfg::{self, CompareOp};
use crate::ir::*;
use crate::lexer::{lex, Token, TokenKind as K};
use crate::{Diagnostic, Span};
use std::collections::{HashMap, HashSet};

mod annotations;
mod arrays;
mod lower;
pub use annotations::checked_c;

pub fn parse(source: &str) -> Result<Program, Diagnostic> {
    let ast = Parser {
        tokens: lex(source)?,
        pos: 0,
        annotation_site: 0,
    }
    .program()?;
    lower::program(ast)
}

#[derive(Clone)]
struct AstProgram {
    functions: Vec<AstFunction>,
    arrays: Vec<Array>,
}
#[derive(Clone)]
struct AstFunction {
    name: String,
    params: Vec<Param>,
    return_type: Type,
    body: Stmt,
    span: Span,
}
#[derive(Clone)]
struct Expr {
    kind: ExprKind,
    span: Span,
}
#[derive(Clone)]
enum ExprKind {
    Constant(Type, u16),
    Variable(String),
    Index { name: String, index: Box<Expr> },
    Cast(Type, Box<Expr>),
    Unary(AstUnary, Box<Expr>),
    Binary(AstBinary, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
}
#[derive(Clone, Copy)]
enum AstUnary {
    Plus,
    Neg,
    BitNot,
    LogicalNot,
}
#[derive(Clone, Copy)]
enum AstBinary {
    Arithmetic(BinOp),
    Compare(CompareOp),
    LogicalAnd,
    LogicalOr,
}
#[derive(Clone)]
struct Stmt {
    kind: StmtKind,
    span: Span,
}
#[derive(Clone)]
enum StmtKind {
    Block(Vec<Stmt>),
    Declare {
        name: String,
        ty: Type,
        init: Option<Expr>,
    },
    Assign {
        name: String,
        value: Expr,
    },
    ArrayAssign {
        name: String,
        index: Expr,
        value: Expr,
    },
    Increment {
        name: String,
        decrement: bool,
    },
    Expression(Expr),
    Printf {
        format: String,
        args: Vec<Expr>,
    },
    Poke {
        kind: cfg::MemoryKind,
        args: Vec<Expr>,
    },
    Contract {
        kind: cfg::ContractKind,
        predicate: Expr,
        site: u16,
    },
    If {
        condition: Expr,
        then_stmt: Box<Stmt>,
        else_stmt: Option<Box<Stmt>>,
    },
    While {
        condition: Expr,
        body: Box<Stmt>,
    },
    DoWhile {
        body: Box<Stmt>,
        condition: Expr,
    },
    For {
        init: Option<Box<Stmt>>,
        condition: Option<Expr>,
        step: Option<Box<Stmt>>,
        body: Box<Stmt>,
    },
    Return(Expr),
    Break,
    Continue,
    Empty,
}
struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    annotation_site: u16,
}
impl Parser {
    fn token(&self) -> &Token {
        &self.tokens[self.pos]
    }
    fn bump(&mut self) -> Token {
        let token = self.token().clone();
        if token.kind != K::Eof {
            self.pos += 1;
        }
        token
    }
    fn is(&self, kind: &K) -> bool {
        &self.token().kind == kind
    }
    fn keyword(&self, word: &str) -> bool {
        matches!(&self.token().kind, K::Ident(s) if s == word)
    }
    fn expect(&mut self, kind: K, description: &str) -> Result<Token, Diagnostic> {
        if self.is(&kind) {
            Ok(self.bump())
        } else {
            Err(Diagnostic::new(
                format!("expected {description}; this construct is not supported here"),
                self.token().span,
            ))
        }
    }
    fn ident(&mut self) -> Result<(String, Span), Diagnostic> {
        let token = self.bump();
        match token.kind {
            K::Ident(name) if !is_keyword(&name) && !is_type_name(&name) => Ok((name, token.span)),
            K::Ident(_) => Err(Diagnostic::new(
                "expected an identifier, found a reserved word",
                token.span,
            )),
            _ => Err(Diagnostic::new("expected an identifier", token.span)),
        }
    }
    fn type_start(&self) -> bool {
        matches!(&self.token().kind, K::Ident(name) if is_type_name(name) || ["char", "long", "float", "double", "void", "volatile", "_Bool"].contains(&name.as_str()))
    }
    fn parse_type(&mut self) -> Result<Type, Diagnostic> {
        let span = self.token().span;
        if self.keyword("volatile") {
            self.bump();
            if !self.keyword("uint8_t") {
                return Err(Diagnostic::new(
                    "the only supported pointer spelling is volatile uint8_t *",
                    span,
                ));
            }
            self.bump();
            self.expect(K::Star, "'*' in volatile uint8_t * pointer type")?;
            return Ok(Type::BytePtr);
        }
        if let K::Ident(name) = &self.token().kind {
            let alias = match name.as_str() {
                "byte" | "uint8_t" => Some(Type::U8),
                "word" | "uint16_t" => Some(Type::U16),
                "sword" | "int16_t" => Some(Type::I16),
                _ => None,
            };
            if let Some(ty) = alias {
                self.bump();
                if self.is(&K::Star) {
                    return Err(Diagnostic::new(
                        "plain pointer types are not supported; use volatile uint8_t *",
                        self.token().span,
                    ));
                }
                return Ok(ty);
            }
        }
        let mut words = Vec::new();
        while matches!(&self.token().kind, K::Ident(name) if ["unsigned", "signed", "short", "int", "char", "long", "float", "double", "void", "_Bool"].contains(&name.as_str()))
        {
            let K::Ident(name) = self.bump().kind else {
                unreachable!()
            };
            words.push(name);
        }
        if words.is_empty() {
            return Err(Diagnostic::new("expected a supported integer type", span));
        }
        let count = |word: &str| words.iter().filter(|name| name.as_str() == word).count();
        let invalid = words.iter().any(|name| count(name) > 1)
            || (count("unsigned") != 0 && count("signed") != 0)
            || words
                .iter()
                .any(|name| ["long", "float", "double", "void", "_Bool"].contains(&name.as_str()));
        if !invalid && count("char") != 0 {
            if count("unsigned") == 1 && words.len() == 2 {
                return Ok(Type::U8);
            }
        } else if !invalid {
            return Ok(if count("unsigned") != 0 {
                Type::U16
            } else {
                Type::I16
            });
        }
        Err(Diagnostic::new("unsupported type; use unsigned char, unsigned short/int, signed short/int, byte, or word", span))
    }
    fn program(&mut self) -> Result<AstProgram, Diagnostic> {
        let mut functions = Vec::new();
        let mut arrays = Vec::new();
        let mut names = HashSet::new();
        while !self.is(&K::Eof) {
            let start = self.token().span;
            let (mut is_static, mut read_only) = (false, false);
            self.array_qualifiers(&mut is_static, &mut read_only)?;
            let ty = self.parse_type()?;
            self.array_qualifiers(&mut is_static, &mut read_only)?;
            let (name, name_span) = self.ident()?;
            if is_builtin(&name) {
                return Err(Diagnostic::new(
                    format!("'{name}' is reserved for a compiler builtin"),
                    name_span,
                ));
            }
            if !names.insert(name.clone()) {
                return Err(Diagnostic::new(
                    "duplicate file-scope function or array name",
                    name_span,
                ));
            }
            if self.is(&K::LBracket) {
                arrays.push(self.array(name, ty, read_only, start)?);
            } else if self.is(&K::LParen) {
                if is_static || read_only {
                    return Err(Diagnostic::new(
                        "file-scope static/const qualifiers are supported only on arrays",
                        start,
                    ));
                }
                functions.push(self.function(name, ty, start)?);
            } else {
                return Err(Diagnostic::new(
                    "expected a function or fixed-size file-scope array; scalar global objects are not implemented",
                    self.token().span,
                ));
            }
        }
        if functions.is_empty() && arrays.is_empty() {
            return Err(Diagnostic::new(
                "expected at least one function or array definition",
                self.token().span,
            ));
        }
        Ok(AstProgram { functions, arrays })
    }
    fn function(
        &mut self,
        name: String,
        return_type: Type,
        start: Span,
    ) -> Result<AstFunction, Diagnostic> {
        self.expect(K::LParen, "'(' after the function name")?;
        let mut params = Vec::new();
        let mut names = HashSet::new();
        if self.keyword("void") {
            self.bump();
        } else if !self.is(&K::RParen) {
            loop {
                let ty = self.parse_type()?;
                let (name, span) = self.ident()?;
                if !names.insert(name.clone()) {
                    return Err(Diagnostic::new("duplicate parameter name", span));
                }
                params.push(Param { name, ty, span });
                if !self.is(&K::Comma) {
                    break;
                }
                self.bump();
            }
        }
        self.expect(K::RParen, "')' after parameters")?;
        if !self.is(&K::LBrace) {
            return Err(Diagnostic::new(
                "expected a function definition; standalone prototypes are not implemented",
                self.token().span,
            ));
        }
        let body = self.block()?;
        Ok(AstFunction {
            name,
            params,
            return_type,
            span: start.join(body.span),
            body,
        })
    }
    fn block(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.expect(K::LBrace, "'{'")?.span;
        let mut statements = Vec::new();
        while !self.is(&K::RBrace) {
            if self.is(&K::Eof) {
                return Err(Diagnostic::new("unterminated block", self.token().span));
            }
            statements.push(self.statement()?);
        }
        let span = start.join(self.bump().span);
        Ok(Stmt {
            kind: StmtKind::Block(statements),
            span,
        })
    }
    fn condition(&mut self) -> Result<Expr, Diagnostic> {
        self.expect(K::LParen, "'(' before condition")?;
        let expr = self.expr(0)?;
        self.expect(K::RParen, "')' after condition")?;
        Ok(expr)
    }
    fn substatement(&mut self) -> Result<Stmt, Diagnostic> {
        let statement = self.statement()?;
        if matches!(statement.kind, StmtKind::Declare { .. }) {
            return Err(Diagnostic::new(
                "a declaration used as a control-flow body requires braces",
                statement.span,
            ));
        }
        if matches!(statement.kind, StmtKind::Contract { .. }) {
            return Err(Diagnostic::new(
                "annotations used as a control-flow body require braces; ordinary C ignores comments",
                statement.span,
            ));
        }
        Ok(statement)
    }
    fn statement(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.token().span;
        if matches!(self.token().kind, K::Annotation(_)) {
            return self.annotation();
        }
        if self.is(&K::LBrace) {
            return self.block();
        }
        let kind = if self.keyword("if") {
            self.bump();
            let condition = self.condition()?;
            let then_stmt = Box::new(self.substatement()?);
            let else_stmt = if self.keyword("else") {
                self.bump();
                Some(Box::new(self.substatement()?))
            } else {
                None
            };
            StmtKind::If {
                condition,
                then_stmt,
                else_stmt,
            }
        } else if self.keyword("while") {
            self.bump();
            let condition = self.condition()?;
            let body = Box::new(self.substatement()?);
            StmtKind::While { condition, body }
        } else if self.keyword("do") {
            self.bump();
            let body = Box::new(self.substatement()?);
            if !self.keyword("while") {
                return Err(Diagnostic::new(
                    "expected while after do body",
                    self.token().span,
                ));
            }
            self.bump();
            let condition = self.condition()?;
            self.expect(K::Semicolon, "';' after do/while")?;
            StmtKind::DoWhile { body, condition }
        } else if self.keyword("for") {
            self.bump();
            self.expect(K::LParen, "'(' after for")?;
            let init = if self.is(&K::Semicolon) {
                None
            } else {
                Some(Box::new(self.simple(true)?))
            };
            self.expect(K::Semicolon, "';' after for initializer")?;
            let condition = if self.is(&K::Semicolon) {
                None
            } else {
                Some(self.expr(0)?)
            };
            self.expect(K::Semicolon, "';' after for condition")?;
            let step = if self.is(&K::RParen) {
                None
            } else {
                Some(Box::new(self.simple(false)?))
            };
            self.expect(K::RParen, "')' after for step")?;
            let body = Box::new(self.substatement()?);
            StmtKind::For {
                init,
                condition,
                step,
                body,
            }
        } else if self.keyword("return") {
            self.bump();
            let value = self.expr(0)?;
            self.expect(K::Semicolon, "';' after return")?;
            StmtKind::Return(value)
        } else if self.keyword("break") || self.keyword("continue") {
            let is_break = self.keyword("break");
            self.bump();
            self.expect(K::Semicolon, "';' after break/continue")?;
            if is_break {
                StmtKind::Break
            } else {
                StmtKind::Continue
            }
        } else if self.is(&K::Semicolon) {
            self.bump();
            StmtKind::Empty
        } else {
            let statement = self.simple(true)?;
            let end = self.expect(K::Semicolon, "';' after statement")?.span;
            return Ok(Stmt {
                kind: statement.kind,
                span: start.join(end),
            });
        };
        let end = self.tokens[self.pos.saturating_sub(1)].span;
        Ok(Stmt {
            kind,
            span: start.join(end),
        })
    }
    // Assignment and increment are deliberately statement forms. Their values
    // are not fabricated when nested in expressions or call argument lists.
    fn simple(&mut self, declaration: bool) -> Result<Stmt, Diagnostic> {
        let start = self.token().span;
        let kind = if declaration && self.type_start() {
            let ty = self.parse_type()?;
            let (name, _) = self.ident()?;
            if self.is(&K::LBracket) {
                return Err(Diagnostic::new(
                    "local arrays are not implemented; declare a fixed-size array at file scope",
                    self.token().span,
                ));
            }
            let init = if self.is(&K::Assign) {
                self.bump();
                Some(self.expr(0)?)
            } else {
                None
            };
            StmtKind::Declare { name, ty, init }
        } else if self.is(&K::Increment) || self.is(&K::Decrement) {
            let decrement = self.bump().kind == K::Decrement;
            let (name, _) = self.ident()?;
            StmtKind::Increment { name, decrement }
        } else if self.keyword("printf") {
            self.bump();
            self.expect(K::LParen, "'(' after printf")?;
            let mut format = String::new();
            if !matches!(self.token().kind, K::StringLiteral(_)) {
                return Err(Diagnostic::new(
                    "printf requires a literal format string",
                    self.token().span,
                ));
            }
            while let K::StringLiteral(part) = &self.token().kind {
                format.push_str(part);
                self.bump();
            }
            let mut args = Vec::new();
            while self.is(&K::Comma) {
                self.bump();
                args.push(self.expr(0)?);
            }
            self.expect(K::RParen, "')' after printf arguments")?;
            StmtKind::Printf { format, args }
        } else if matches!(&self.token().kind, K::Ident(name) if is_memory_write(name))
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|token| token.kind == K::LParen)
        {
            let K::Ident(name) = self.bump().kind else {
                unreachable!()
            };
            let kind = memory_kind(&name).unwrap();
            let (args, _) = self.call_arguments()?;
            StmtKind::Poke { kind, args }
        } else if matches!(self.token().kind, K::Ident(_))
            && matches!(
                self.tokens.get(self.pos + 1).map(|t| &t.kind),
                Some(K::Assign | K::Increment | K::Decrement)
            )
        {
            let (name, _) = self.ident()?;
            let operation = self.bump().kind;
            if operation == K::Assign {
                StmtKind::Assign {
                    name,
                    value: self.expr(0)?,
                }
            } else {
                StmtKind::Increment {
                    name,
                    decrement: operation == K::Decrement,
                }
            }
        } else {
            let expression = self.expr(0)?;
            if self.is(&K::Assign) {
                let ExprKind::Index { name, index } = expression.kind else {
                    return Err(Diagnostic::new(
                        "assignment requires a local variable or an indexed array element",
                        expression.span,
                    ));
                };
                self.bump();
                StmtKind::ArrayAssign {
                    name,
                    index: *index,
                    value: self.expr(0)?,
                }
            } else {
                StmtKind::Expression(expression)
            }
        };
        let end = self.tokens[self.pos.saturating_sub(1)].span;
        Ok(Stmt {
            kind,
            span: start.join(end),
        })
    }
    fn call_arguments(&mut self) -> Result<(Vec<Expr>, Span), Diagnostic> {
        self.expect(K::LParen, "'(' before call arguments")?;
        let mut args = Vec::new();
        if !self.is(&K::RParen) {
            loop {
                args.push(self.expr(0)?);
                if !self.is(&K::Comma) {
                    break;
                }
                self.bump();
            }
        }
        let end = self.expect(K::RParen, "')' after call arguments")?.span;
        Ok((args, end))
    }
    fn expr(&mut self, minimum: u8) -> Result<Expr, Diagnostic> {
        let mut lhs = self.unary()?;
        loop {
            let (op, precedence) = match self.token().kind {
                K::LogicalOr => (AstBinary::LogicalOr, 1),
                K::LogicalAnd => (AstBinary::LogicalAnd, 2),
                K::Pipe => (AstBinary::Arithmetic(BinOp::Or), 3),
                K::Caret => (AstBinary::Arithmetic(BinOp::Xor), 4),
                K::Amp => (AstBinary::Arithmetic(BinOp::And), 5),
                K::Eq => (AstBinary::Compare(CompareOp::Eq), 6),
                K::Ne => (AstBinary::Compare(CompareOp::Ne), 6),
                K::Lt => (AstBinary::Compare(CompareOp::Lt), 7),
                K::Le => (AstBinary::Compare(CompareOp::Le), 7),
                K::Gt => (AstBinary::Compare(CompareOp::Gt), 7),
                K::Ge => (AstBinary::Compare(CompareOp::Ge), 7),
                K::Shl => (AstBinary::Arithmetic(BinOp::Shl), 8),
                K::Shr => (AstBinary::Arithmetic(BinOp::Shr), 8),
                K::Plus => (AstBinary::Arithmetic(BinOp::Add), 9),
                K::Minus => (AstBinary::Arithmetic(BinOp::Sub), 9),
                K::Star => (AstBinary::Arithmetic(BinOp::Mul), 10),
                _ => break,
            };
            if precedence < minimum {
                break;
            }
            self.bump();
            let rhs = self.expr(precedence + 1)?;
            let span = lhs.span.join(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)),
                span,
            };
        }
        Ok(lhs)
    }
    fn unary(&mut self) -> Result<Expr, Diagnostic> {
        let token = self.token().clone();
        let operation = match token.kind {
            K::Plus => Some(AstUnary::Plus),
            K::Minus => Some(AstUnary::Neg),
            K::Tilde => Some(AstUnary::BitNot),
            K::Bang => Some(AstUnary::LogicalNot),
            _ => None,
        };
        if let Some(op) = operation {
            self.bump();
            let value = self.unary()?;
            return Ok(Expr {
                span: token.span.join(value.span),
                kind: ExprKind::Unary(op, Box::new(value)),
            });
        }
        if self.is(&K::LParen) {
            self.bump();
            if self.type_start() {
                let ty = self.parse_type()?;
                self.expect(K::RParen, "')' after cast type")?;
                let value = self.unary()?;
                return Ok(Expr {
                    span: token.span.join(value.span),
                    kind: ExprKind::Cast(ty, Box::new(value)),
                });
            }
            let value = self.expr(0)?;
            self.expect(K::RParen, "')' after expression")?;
            return self.postfix(value);
        }
        let token = self.bump();
        let kind = match token.kind {
            K::Number(text) => { let (ty, value) = literal(&text, token.span)?; ExprKind::Constant(ty, value) }
            K::Ident(name) if !is_keyword(&name) && !is_type_name(&name) => {
                if self.is(&K::LParen) {
                    if name == "printf" { return Err(Diagnostic::new("printf is supported only as a statement; its return value is not implemented", token.span)); }
                    if is_memory_write(&name) { return Err(Diagnostic::new(format!("{name} has no return value and is supported only as a statement"), token.span)); }
                    let (args, end) = self.call_arguments()?;
                    return self.postfix(Expr { kind: ExprKind::Call(name, args), span: token.span.join(end) });
                }
                ExprKind::Variable(name)
            }
            K::StringLiteral(_) => return Err(Diagnostic::new("string values are supported only as printf literal formats", token.span)),
            _ => return Err(Diagnostic::new("expected an integer, variable, call, or parenthesized expression; this construct is unsupported", token.span)),
        };
        self.postfix(Expr {
            kind,
            span: token.span,
        })
    }
    fn postfix(&mut self, expression: Expr) -> Result<Expr, Diagnostic> {
        if !self.is(&K::LBracket) {
            return Ok(expression);
        }
        let ExprKind::Variable(name) = expression.kind else {
            return Err(Diagnostic::new(
                "only named one-dimensional file-scope arrays can be indexed; pointer indexing is not implemented",
                expression.span,
            ));
        };
        self.bump();
        let index = self.expr(0)?;
        let end = self.expect(K::RBracket, "']' after array index")?.span;
        if self.is(&K::LBracket) {
            return Err(Diagnostic::new(
                "multidimensional arrays are not implemented",
                self.token().span,
            ));
        }
        Ok(Expr {
            kind: ExprKind::Index {
                name,
                index: Box::new(index),
            },
            span: expression.span.join(end),
        })
    }
}

fn is_builtin(name: &str) -> bool {
    matches!(name, "printf" | "addrof" | "toptr") || memory_kind(name).is_some()
}

fn is_memory_write(name: &str) -> bool {
    matches!(name, "poke" | "pokew" | "pokeh" | "pokel")
}

fn memory_kind(name: &str) -> Option<cfg::MemoryKind> {
    match name {
        "peek" | "poke" => Some(cfg::MemoryKind::Byte),
        "peekw" | "pokew" => Some(cfg::MemoryKind::Word),
        "peekh" | "pokeh" => Some(cfg::MemoryKind::High),
        "peekl" | "pokel" => Some(cfg::MemoryKind::Low),
        _ => None,
    }
}

fn is_keyword(name: &str) -> bool {
    [
        "auto",
        "break",
        "case",
        "char",
        "const",
        "continue",
        "default",
        "do",
        "double",
        "else",
        "enum",
        "extern",
        "float",
        "for",
        "goto",
        "if",
        "inline",
        "int",
        "long",
        "register",
        "restrict",
        "return",
        "short",
        "signed",
        "sizeof",
        "static",
        "struct",
        "switch",
        "typedef",
        "union",
        "unsigned",
        "void",
        "volatile",
        "while",
        "_Bool",
        "_Complex",
        "_Imaginary",
    ]
    .contains(&name)
}

fn is_type_name(name: &str) -> bool {
    [
        "uint8_t", "uint16_t", "int16_t", "byte", "word", "sword", "unsigned", "signed", "int",
        "short",
    ]
    .contains(&name)
}
fn literal(text: &str, span: Span) -> Result<(Type, u16), Diagnostic> {
    let unsigned = text.ends_with('u') || text.ends_with('U');
    let digits = if unsigned {
        &text[..text.len() - 1]
    } else {
        text
    };
    if digits.ends_with('l') || digits.ends_with('L') {
        return Err(Diagnostic::new(
            "long integer types and suffixes are not implemented",
            span,
        ));
    }
    let (radix, body) = if digits.starts_with("0x") || digits.starts_with("0X") {
        (16, &digits[2..])
    } else if digits.len() > 1 && digits.starts_with('0') {
        (8, &digits[1..])
    } else {
        (10, digits)
    };
    let value = u32::from_str_radix(body, radix)
        .map_err(|_| Diagnostic::new("invalid integer literal or unsupported suffix", span))?;
    if value > 65535 {
        return Err(Diagnostic::new(
            "integer literal needs an unsupported type wider than 16 bits",
            span,
        ));
    }
    if !unsigned && radix == 10 && value > 32767 {
        return Err(Diagnostic::new(
            "decimal literal needs long; use a U suffix for a 16-bit unsigned constant",
            span,
        ));
    }
    Ok((
        if unsigned || value > 32767 {
            Type::U16
        } else {
            Type::I16
        },
        value as u16,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(source: &str, function: &str, args: &[u16]) -> cfg::Execution {
        let program = parse(source).unwrap();
        cfg::execute_program(&program, function, args).unwrap()
    }
    fn check_both(source: &str, function: &str, args: &[u16], expected: u16) {
        assert_eq!(run(source, function, args).return_value, expected);
        for optimize in [false, true] {
            let compiled = crate::compile(source, optimize).unwrap();
            assert_eq!(
                cfg::execute_program(&compiled, function, args)
                    .unwrap()
                    .return_value,
                expected
            );
        }
    }
    #[test]
    fn preserves_byte_promotions_before_return_conversion() {
        let source = "byte average(byte a, byte b) { return (a+b)>>1; }";
        check_both(source, "average", &[200, 200], 200);
        let p = crate::compile(source, false).unwrap();
        assert!(p.functions[0].instructions.iter().any(
            |i| i.ty == Type::I16 && matches!(i.kind, InstKind::Binary { op: BinOp::Add, .. })
        ));
    }
    #[test]
    fn stdint_header_keeps_fixed_width_types_and_original_diagnostic_lines() {
        let source = "#include <stdint.h>\r\nuint16_t f(uint8_t x,int16_t y){return x+y;}";
        check_both(source, "f", &[255, 65535], 254);
        let source = "  #include \"stdint.h\" // integer types\r\n\r\nuint8_t f(void){\r\n  return missing;\r\n}";
        let error = parse(source).unwrap_err();
        assert_eq!(&source[error.span.start..error.span.end], "missing");
        assert!(
            error.render(source).starts_with("4:10:"),
            "{}",
            error.render(source)
        );
        // Recognizing stdint.h does not silently lower unimplemented widths.
        for ty in ["int8_t", "uint32_t", "int32_t", "uint64_t", "int64_t"] {
            assert!(parse(&format!("#include <stdint.h>\n{ty} f(void){{return 1;}}")).is_err());
        }
    }
    #[test]
    fn stdio_header_allows_the_existing_literal_printf_contract() {
        let source =
            "#include <stdint.h>\n#include <stdio.h>\nint main(void){printf(\"%u\",7u);return 0;}";
        assert_eq!(run(source, "main", &[]).output, b"7");
        for optimize in [false, true] {
            let program = crate::compile(source, optimize).unwrap();
            let result = cfg::execute_program(&program, "main", &[]).unwrap();
            assert_eq!((result.return_value, result.output), (0, b"7".to_vec()));
        }
        let error = parse("#include <stdio.h>\nint main(void){return getchar();}").unwrap_err();
        assert!(error.message.contains("unknown function 'getchar'"));
    }
    #[test]
    fn memory_primitives_have_explicit_address_value_and_result_types() {
        let source = "#include <stdint.h>\n#include <eightbit.h>\nuint16_t f(int16_t address,uint16_t value){poke(address,value);pokew(address,-1);pokeh(address,value);pokel(address,value);peek(address);peekh(address);peekl(address);return peekw(address);}";
        let program = parse(source).unwrap();
        let body = program.functions[0].cfg.as_ref().unwrap();
        let mut reads = 0;
        let mut writes = 0;
        for instruction in body.blocks.iter().flat_map(|block| &block.instructions) {
            match instruction {
                cfg::Inst::Peek {
                    dest,
                    address,
                    kind,
                    ..
                } => {
                    reads += 1;
                    assert_eq!(body.value_types[*address], Type::U16);
                    assert_eq!(
                        body.value_types[*dest],
                        if *kind == cfg::MemoryKind::Word {
                            Type::U16
                        } else {
                            Type::U8
                        }
                    );
                }
                cfg::Inst::Poke {
                    address,
                    value,
                    kind,
                    ..
                } => {
                    writes += 1;
                    assert_eq!(body.value_types[*address], Type::U16);
                    assert_eq!(
                        body.value_types[*value],
                        if *kind == cfg::MemoryKind::Word {
                            Type::U16
                        } else {
                            Type::U8
                        }
                    );
                }
                cfg::Inst::Call { .. } => {
                    panic!("memory primitives must not become opaque scalar calls")
                }
                _ => {}
            }
        }
        assert_eq!((reads, writes), (4, 4));
    }
    #[test]
    fn unused_memory_reads_are_distinct_effects_after_optimization() {
        let source = "#include <stdint.h>\n#include \"eightbit.h\"\nuint16_t f(void){peek(4000);peek(4000);peekw(4001);peekh(4001);peekl(4001);return 0;}";
        for optimize in [false, true] {
            let program = crate::compile(source, optimize).unwrap();
            let body = program.functions[0]
                .cfg
                .as_ref()
                .expect("memory reads keep the effectful CFG");
            let reads = body
                .blocks
                .iter()
                .flat_map(|block| &block.instructions)
                .filter(|instruction| matches!(instruction, cfg::Inst::Peek { .. }))
                .count();
            assert_eq!(
                reads, 5,
                "unused volatile reads cannot be combined or deleted"
            );
        }
    }
    #[test]
    fn memory_builtin_arity_shadowing_and_void_value_errors_are_explicit() {
        for source in [
            "uint16_t f(void){return peek();}",
            "uint16_t f(void){return peekw(1,2);}",
            "uint16_t f(void){return peekh();}",
            "uint16_t f(void){return peekl(1,2);}",
            "uint16_t f(void){poke(1);return 0;}",
            "uint16_t f(void){pokew(1,2,3);return 0;}",
            "uint16_t f(void){return poke(1,2);}",
            "uint16_t f(void){uint16_t x=pokew(1,2);return x;}",
            "uint16_t f(void){return pokeh(1,2);}",
            "uint16_t f(void){return pokel(1,2);}",
            "uint16_t f(void){uint16_t peek=1;return peek(2);}",
            "uint16_t f(void){uint16_t poke=1;poke(2,3);return 0;}",
            "uint8_t peek(uint16_t address){return 0;}",
            "uint16_t peekw(uint16_t address){return 0;}",
            "uint16_t poke(uint16_t address,uint8_t value){return 0;}",
            "uint16_t pokew(uint16_t address,uint16_t value){return 0;}",
            "uint8_t peekh(uint16_t address){return 0;}",
            "uint8_t peekl(uint16_t address){return 0;}",
            "uint16_t pokeh(uint16_t address,uint8_t value){return 0;}",
            "uint16_t pokel(uint16_t address,uint8_t value){return 0;}",
        ] {
            assert!(parse(source).is_err(), "unexpectedly accepted: {source}");
        }
        let source =
            "#include <stdint.h>\n#include <eightbit.h>\nuint16_t f(void){return pokew(1,2);}";
        let error = parse(source).unwrap_err();
        assert!(error.message.contains("no return value"));
        assert_eq!(&source[error.span.start..error.span.end], "pokew");
        assert!(error.render(source).starts_with("3:"));
        // A local may shadow a function name; ordinary assignments still work.
        check_both(
            "uint16_t f(void){uint16_t poke=1;poke=2;return poke;}",
            "f",
            &[],
            2,
        );
    }
    #[test]
    fn word_base_high_low_accesses_follow_target_order_and_wrap_at_ffff() {
        let source = "#include <stdint.h>\n#include <eightbit.h>\nuint16_t f(int16_t base,uint16_t value){pokew(base,value);uint8_t high=peekh(base);uint8_t low=peekl(base);pokeh(base,high+1);pokel(base,low+2);return peekw(base);}";
        let programs = [
            parse(source).unwrap(),
            crate::compile(source, false).unwrap(),
            crate::compile(source, true).unwrap(),
        ];
        for program in programs {
            for order in [cfg::ByteOrder::Little, cfg::ByteOrder::Big] {
                for base in [0u16, 1, 255, 65535] {
                    for value in [0u16, 1, 255, 256, 32767, 32768, 65535] {
                        let mut memory = [0xa5; 65536];
                        let result = cfg::execute_program_with_memory_order(
                            &program,
                            "f",
                            &[base, value],
                            &mut memory,
                            order,
                        )
                        .unwrap();
                        let high = ((value >> 8) as u8).wrapping_add(1);
                        let low = (value as u8).wrapping_add(2);
                        assert_eq!(result.return_value, (u16::from(high) << 8) | u16::from(low));
                        let second = base.wrapping_add(1);
                        let (high_address, low_address) = match order {
                            cfg::ByteOrder::Little => (second, base),
                            cfg::ByteOrder::Big => (base, second),
                        };
                        assert_eq!(memory[usize::from(high_address)], high);
                        assert_eq!(memory[usize::from(low_address)], low);
                        assert_eq!(memory[usize::from(base.wrapping_add(2))], 0xa5);
                    }
                }
            }
        }
    }
    #[test]
    fn byte_memory_values_truncate_on_write_then_promote_normally_on_read() {
        let source = "#include <stdint.h>\n#include <eightbit.h>\nuint16_t f(int16_t base,uint16_t value){poke(base,value);return peek(base)+1;}";
        for program in [
            parse(source).unwrap(),
            crate::compile(source, false).unwrap(),
            crate::compile(source, true).unwrap(),
        ] {
            let mut memory = [0u8; 65536];
            let result =
                cfg::execute_program_with_memory(&program, "f", &[65535, 511], &mut memory)
                    .unwrap();
            assert_eq!(memory[65535], 255);
            assert_eq!(memory[0], 0);
            assert_eq!(result.return_value, 256); // read is uint8_t, addition is promoted int
        }
    }
    #[test]
    fn memory_arguments_are_evaluated_once_left_to_right_before_the_write() {
        let source = "#include <stdint.h>\n#include <eightbit.h>\n\
            uint16_t f(void){pokew(12544,0x4000u);pokew(address(),value());return peekw(0x4000u);}\
            uint16_t address(void){poke(12288,peek(12288)+1);return peekw(12544);}\
            uint16_t value(void){poke(12289,peek(12289)+1);poke(12290,peek(12288));pokew(12544,0x5678u);return 0xabcdu;}";
        for program in [
            parse(source).unwrap(),
            crate::compile(source, false).unwrap(),
            crate::compile(source, true).unwrap(),
        ] {
            for order in [cfg::ByteOrder::Little, cfg::ByteOrder::Big] {
                let mut memory = [0u8; 65536];
                let result =
                    cfg::execute_program_with_memory_order(&program, "f", &[], &mut memory, order)
                        .unwrap();
                assert_eq!(result.return_value, 0xabcd);
                assert_eq!(&memory[12288..12291], &[1, 1, 1]);
                let expected = match order {
                    cfg::ByteOrder::Little => [0xcd, 0xab],
                    cfg::ByteOrder::Big => [0xab, 0xcd],
                };
                assert_eq!(&memory[0x4000..0x4002], &expected);
                assert_eq!(&memory[0x5678..0x567a], &[0, 0]); // address was evaluated before value changed the pointer word
            }
        }
    }
    #[test]
    fn pointer_types_remain_distinct_and_explicit_roundtrips_preserve_offsets() {
        let source = "#include <stdint.h>\n#include <eightbit.h>\n\
            uint16_t f(uint16_t address){volatile uint8_t *p=toptr(address);volatile uint8_t *q=p;return addrof(identity(q));}\
            volatile uint8_t *identity(volatile uint8_t *p){return p;}";
        let original = parse(source).unwrap();
        let identity = &original.functions[1];
        assert_eq!(identity.params[0].ty, Type::BytePtr);
        assert_eq!(identity.return_type, Type::BytePtr);
        assert!(original.functions[0]
            .cfg
            .as_ref()
            .unwrap()
            .value_types
            .contains(&Type::BytePtr));
        for address in [0, 1, 255, 256, 32767, 32768, 65535] {
            check_both(source, "f", &[address], address);
        }
        check_both("#include <stdint.h>\n#include <eightbit.h>\nuint16_t f(void){volatile uint8_t *p=toptr(-1);p=toptr(addrof(p)+1u);return addrof(p);}","f",&[],0);
    }
    #[test]
    fn pointer_conversions_evaluate_effectful_operands_once() {
        let source = "#include <stdint.h>\n#include <eightbit.h>\n\
            uint16_t f(void){return addrof(toptr(next()));}\
            uint16_t next(void){poke(0x4000,peek(0x4000)+1);return 65535u;}";
        for program in [
            parse(source).unwrap(),
            crate::compile(source, false).unwrap(),
            crate::compile(source, true).unwrap(),
        ] {
            let mut memory = [0u8; 65536];
            let result = cfg::execute_program_with_memory(&program, "f", &[], &mut memory).unwrap();
            assert_eq!(result.return_value, 65535);
            assert_eq!(memory[0x4000], 1);
        }
    }
    #[test]
    fn unsupported_pointer_uses_and_implicit_conversions_never_coerce_silently() {
        let prefix="#include <stdint.h>\n#include <stdio.h>\n#include <eightbit.h>\nuint16_t f(void){volatile uint8_t *p=toptr(0);";
        for body in [
            "return p;",
            "p=1;return 0;",
            "p=0;return 0;",
            "p++;return 0;",
            "--p;return 0;",
            "return p+1;",
            "return p-p;",
            "return p&1;",
            "return p<<1;",
            "return p==p;",
            "return p!=0;",
            "return !p;",
            "return +p;",
            "return ~p;",
            "return p&&1;",
            "return 1||p;",
            "if(p)return 1;return 0;",
            "while(p){return 1;}return 0;",
            "do{}while(p);return 0;",
            "for(;p;){return 1;}return 0;",
            "printf(\"%u\",p);return 0;",
            "return peek(p);",
            "poke(p,1);return 0;",
            "pokew(1,p);return 0;",
            "return (uint16_t)p;",
            "p=(volatile uint8_t *)1;return 0;",
            "p=(volatile uint8_t *)p;return 0;",
            "return *p;",
            "return &p;",
            "return p[0];",
            "return addrof(1);",
            "return toptr(p);",
            "return addrw(p);",
            "return addrof();",
            "return addrof(p,p);",
            "p=toptr();return 0;",
            "p=toptr(1,2);return 0;",
        ] {
            let source = format!("{prefix}{body}}}");
            assert!(parse(&source).is_err(), "unexpectedly accepted: {source}");
        }
        for source in [
            "uint8_t *f(void){return toptr(0);}",
            "const volatile uint8_t *f(void){return toptr(0);}",
            "volatile uint16_t *f(void){return toptr(0);}",
            "volatile uint8_t **f(void){return toptr(0);}",
            "volatile uint8_t *f(void){return 0;}",
            "uint16_t f(void){volatile uint8_t *p=0;return addrof(p);}",
            "uint16_t f(void){volatile uint8_t *p;return addrof(p);}",
            "uint16_t f(void){return sink(toptr(1));}uint16_t sink(uint16_t x){return x;}",
            "uint16_t f(void){return addrof(sink(1));}volatile uint8_t *sink(volatile uint8_t *p){return p;}",
            "uint16_t addrof(uint16_t x){return x;}",
            "volatile uint8_t *toptr(uint16_t x){return toptr(x);}",
        ] { assert!(parse(source).is_err(),"unexpectedly accepted: {source}"); }
        let error = parse("uint16_t f(void){return addrw(toptr(1));}").unwrap_err();
        assert!(error.message.contains("unknown function 'addrw'"));
    }
    #[test]
    fn narrowing_is_explicit_and_assignments_keep_declared_type() {
        let source = "word f(byte a) { byte b=a+100; b=b+1; return b; }";
        check_both(source, "f", &[200], 45);
        let p = crate::compile(source, false).unwrap();
        assert_eq!(
            p.functions[0].value_type(p.functions[0].return_value),
            Type::U16
        );
    }
    #[test]
    fn precedence_signed_shift_and_unsigned_conversion() {
        check_both(
            "int f(int a) { return a >> 2 + 1; }",
            "f",
            &[(-16i16) as u16],
            (-2i16) as u16,
        );
        check_both("word f(word a) { return a + -1; }", "f", &[0], 65535);
        check_both(
            "int f(int a,int b,int c){return a || b && c;}",
            "f",
            &[1, 0, 0],
            1,
        );
        check_both("int f(int a,int b){return a & b == 2;}", "f", &[2, 2], 0);
    }
    #[test]
    fn integer_literal_boundaries_and_standard_type_spellings() {
        for source in [
            "word f(){return 65535u;}",
            "int f(){return (int)0xFFFF;}",
            "word f(){return 0177777;}",
            "short unsigned int f(){return 65535u;}",
            "unsigned int short f(){return 65535u;}",
        ] {
            check_both(source, "f", &[], 65535);
        }
        check_both(
            "unsigned char f(unsigned char a){return a+1;}",
            "f",
            &[255],
            0,
        );
    }
    #[test]
    fn malformed_or_unsupported_source_has_an_original_span() {
        for source in [
            "",
            "byte f(){}",
            "byte f(){return;}",
            "byte f(){switch(1){return 1;}}",
            "byte f(){goto label;return 1;}",
            "byte f(){return g();}",
            "byte f(){return 65536u;}",
            "word f(){return 32768;}",
            "byte f(byte a,byte a){return a;}",
            "byte f(){return 09;}",
            "byte f(){return 0x;}",
            "byte f(){return 1LU;}",
            "byte long(){return 1;}",
            "byte goto(){return 1;}",
            "byte f(){byte char;return 1;}",
            "byte f(){return 1<<16;}",
            "int f(){return 32767+1;}",
            "word f(word a){return a<<-1;}",
            "long f(){return 1;}",
            "float f(){return 1;}",
            "int f(){signed char x;return 1;}",
            "int f(){if(1) int x=2; return 1;}",
            "int f(){while(0) int x=2; return 1;}",
            "int f(){for(;;) int x=2;}",
            "int f(){int x=0;return x++;}",
            "int f(){int x=0;return (x=1);}",
            "int f(){break;return 0;}",
            "int f(){continue;return 0;}",
            "int f(){printf(1);return 0;}",
            "int f(){return printf(\"x\");}",
            "int f(){printf(\"%s\",1);return 0;}",
            "int f(){printf(\"%u\");return 0;}",
            "int f(){printf(\"%256u\",1);return 0;}",
        ] {
            assert!(parse(source).is_err(), "unexpectedly accepted: {source}");
        }
        let source = "byte f(){\n return missing; }";
        let error = parse(source).unwrap_err();
        assert_eq!(&source[error.span.start..error.span.end], "missing");
        assert!(error.render(source).starts_with("2:9:"));
    }
    #[test]
    fn branches_merge_only_definitely_initialized_continuing_paths() {
        for source in [
            "int f(int a){int x;if(a)x=1;return x;}",
            "int f(int a){int x;while(a){x=1;break;}return x;}",
            "int f(int a){int x;for(;a;){x=1;break;}return x;}",
            "int f(int a){int x;do{if(a)break;x=1;}while(0);return x;}",
            "int f(int a){int x;do{if(a)continue;x=1;}while(0);return x;}",
            "int f(int a){int x;for(int i=0;i<a;x++){if(a)continue;x=1;}return 0;}",
            "int f(){int x=x;return x;}",
            "int f(){int x=1;{int x=x;}return x;}",
            "int f(){int x;return x;}",
        ] {
            let error = parse(source).unwrap_err();
            assert!(error.message.contains("uninitialized"), "{source}: {error}");
        }
        let source = "int f(int a){int x;if(a){x=3;}else{return 7;}return x;}";
        check_both(source, "f", &[0], 7);
        check_both(source, "f", &[1], 3);
        let source = "int f(int a){int x;while(1){if(a)x=3;else x=7;break;}return x;}";
        check_both(source, "f", &[0], 7);
        check_both(source, "f", &[1], 3);
        let source = "int f(int a){int x;do{if(a){x=3;continue;}x=7;}while(0);return x;}";
        check_both(source, "f", &[0], 7);
        check_both(source, "f", &[1], 3);
        check_both("int f(){int x;if(1)x=9;return x;}", "f", &[], 9);
        check_both("int f(){int x;if(1&&1)x=9;return x;}", "f", &[], 9);
        check_both("int f(int a){int x;if(a||1)x=9;return x;}", "f", &[0], 9);
    }
    #[test]
    fn for_continue_targets_step_and_break_exits_only_nearest_loop() {
        let source="word f(byte n){word sum=0;for(byte i=0;i<n;i++){if(i==2)continue;if(i==7)break;sum=sum+i;}return sum;}";
        for n in [0u16, 1, 2, 3, 5, 7, 8, 255] {
            let expected = (0..n.min(7)).filter(|i| *i != 2).sum();
            check_both(source, "f", &[n], expected);
        }
        check_both("int f(){int n=0;for(int i=0;i<3;++i){for(int j=0;j<4;j++){if(j==2)break;n++;}}return n;}","f", &[],6);
        check_both(
            "int f(){int n=3;int s=0;while(n){n--;if(n==1)continue;s=s+2;}return s;}",
            "f",
            &[],
            4,
        );
        check_both("int f(){int n=0;do{n++;}while(n<3);return n;}", "f", &[], 3);
    }
    #[test]
    fn lexical_scope_and_return_path_validation_follow_control_flow() {
        check_both("int f(){int x=1;{int x=2;x++;}return x;}", "f", &[], 1);
        check_both("int f(int a){if(a)return 1;else return 2;}", "f", &[0], 2);
        check_both("int f(){for(;;){return 5;}}", "f", &[], 5);
        check_both("int f(){return 5;int x;return x;}", "f", &[], 5);
        for source in [
            "int f(int a){if(a)return 1;}",
            "int f(int a){while(a)return 1;}",
            "int f(int a){for(;a;)return 1;}",
            "int f(){for(int i=0;i<1;i++){}return i;}",
            "int f(int x){int x=2;return x;}",
            "int f(){int x=1;int x=2;return x;}",
            "int f(){return 5;return missing;}",
        ] {
            assert!(parse(source).is_err(), "{source}");
        }
    }
    #[test]
    fn comparisons_use_usual_conversions_and_return_int_boolean() {
        check_both("int f(word a,int b){return a<b;}", "f", &[32768, 65535], 1);
        check_both("int f(word a,int b){return a==b;}", "f", &[65535, 65535], 1);
        check_both("int f(int a,int b){return a<b;}", "f", &[65535, 0], 1);
        check_both("int f(int a,int b){return a>=b;}", "f", &[65535, 0], 0);
        check_both("int f(int a,int b){return a!=b;}", "f", &[1, 2], 1);
        check_both("int f(int a){return !a;}", "f", &[65535], 0);
        let p = parse("int f(byte a,byte b){return a<=b;}").unwrap();
        let body = p.functions[0].cfg.as_ref().unwrap();
        for instruction in body.blocks.iter().flat_map(|b| &b.instructions) {
            if let cfg::Inst::Compare {
                dest, operand_type, ..
            } = instruction
            {
                assert_eq!(body.value_types[*dest], Type::I16);
                assert_eq!(*operand_type, Type::I16);
            }
        }
    }
    #[test]
    fn forward_calls_evaluate_each_argument_once_left_to_right() {
        let source = r#"int main(){int x=add(mark(1),mark(2));printf("=%d\n",x);return x;}
            int add(int a,int b){return a+b;}
            int mark(int n){printf("%d",n);return n;}"#;
        let result = run(source, "main", &[]);
        assert_eq!(result.return_value, 3);
        assert_eq!(result.output, b"12=3\n");
        for optimize in [false, true] {
            let p = crate::compile(source, optimize).unwrap();
            let compiled = cfg::execute_program(&p, "main", &[]).unwrap();
            assert_eq!(
                (compiled.return_value, compiled.output),
                (3, b"12=3\n".to_vec())
            );
        }
        for source in [
            "int f(){return g(1);}int g(int x,int y){return x+y;}",
            "int f(){return g(1);}int g(){return 1;}",
            "int f(){int g=1;return g();}int g(){return 2;}",
            "int f(){int printf=1;printf(\"x\");return 0;}",
        ] {
            assert!(parse(source).is_err(), "{source}");
        }
    }
    #[test]
    fn logical_operators_short_circuit_calls_and_unreachable_undefined_operations() {
        let source = r#"int f(int a,int b){return (mark(a)&&mark(b))||mark(3);}
            int mark(int n){printf("%d",n);return n;}"#;
        for (args, output) in [([0, 2], "03"), ([1, 0], "103"), ([1, 2], "12")] {
            let result = run(source, "f", &args);
            assert_eq!(result.return_value, 1);
            assert_eq!(result.output, output.as_bytes());
        }
        for (source, expected) in [
            ("int f(){return 0&&(1<<16);}", 0),
            ("int f(){return 1||(32767+1);}", 1),
            ("int f(){int x;return 0&&x;}", 0),
            ("int f(){int x;if(0)return x;return 7;}", 7),
        ] {
            check_both(source, "f", &[], expected);
        }
        assert!(parse("int f(){return 0&&missing;}").is_err());
        assert!(parse("int f(int a){return a&&(1<<16);}").is_err());
    }
    #[test]
    fn printf_literals_concatenate_decode_escapes_and_preserve_extra_argument_effects() {
        let source = r#"int f(){printf("A\x42" "\101\n%%:%04x:%d\0ignored",10,-2,mark(7));return 0;}
            int mark(int x){printf("%d",x);return x;}"#;
        let result = run(source, "f", &[]);
        assert_eq!(result.output, b"7ABA\n%:000a:-2");
    }
}
