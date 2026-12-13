//! A deliberately bounded C frontend. The target data model has 8-bit char and
//! 16-bit int. Unsupported language features are errors, never silently ignored.
pub mod c99;
pub mod cfg;
pub mod contracts;
mod dispatch;
pub mod ir;
pub mod lexer;
pub mod opt;
mod outline;
pub mod parser;
pub mod pipeline;
pub mod profile;
pub mod targets;

// Keep the established library entry points available to adapters.
pub use targets::mos6502::{machine, search};
pub use targets::{mos6502, w65816, z80};

use std::fmt;

/// Half-open byte offsets in the original UTF-8 source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}
impl Span {
    pub fn join(self, other: Self) -> Self {
        Self {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub message: String,
    pub span: Span,
}
impl Diagnostic {
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span,
        }
    }
    /// Line and column are one-based; offsets remain useful to editor clients.
    pub fn render(&self, source: &str) -> String {
        let offset = self.span.start.min(source.len());
        let prefix = &source[..offset];
        let line = prefix.bytes().filter(|b| *b == b'\n').count() + 1;
        let column = prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        format!("{line}:{column}: {}", self.message)
    }
}
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at bytes {}..{}",
            self.message, self.span.start, self.span.end
        )
    }
}
impl std::error::Error for Diagnostic {}

pub fn compile(source: &str, optimize: bool) -> Result<ir::Program, Diagnostic> {
    compile_with_options(
        source,
        &CompileOptions {
            optimize,
            roots: None,
            debug_contracts: false,
        },
    )
}

#[derive(Clone, Debug)]
pub struct CompileOptions {
    pub optimize: bool,
    pub debug_contracts: bool,
    /// None chooses main when present, otherwise all functions. Some(empty)
    /// preserves all definitions; nonempty names are exported entry points.
    pub roots: Option<Vec<String>>,
}

pub fn compile_with_options(
    source: &str,
    options: &CompileOptions,
) -> Result<ir::Program, Diagnostic> {
    let mut program = parser::parse(source)?;
    cfg::verify_program(&program)?;
    pipeline::prepare(&mut program, options.optimize, options.roots.as_deref())?;
    contracts::resolve(&mut program, options.debug_contracts)?;
    if options.optimize {
        opt::optimize(&mut program);
    }
    pipeline::shake_arrays(&mut program);
    cfg::verify_program(&program)?;
    Ok(program)
}
