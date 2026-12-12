//! Build the measurement-only input after the original source compiled.
//! Never weaken a failed proof or edit the user's source. The kernel lexer
//! identifies annotation spans. Whole-program C uses expanded tokens so
//! header macros, comments, and local aliases have identical semantics.
use super::{c99, lexer, Target};

#[derive(Default)]
pub(super) struct Comparison {
    pub source: String,
    pub assumptions: usize,
    pub proofs: usize,
    pub assertions: usize,
}

impl Comparison {
    pub fn for_source(target: Target, input: &str) -> Result<Option<Self>, String> {
        let mut comparison = Self::default();
        match target {
            Target::Mos6502 if input.contains("/*@") => comparison.kernel(input)?,
            Target::Z80 if input.contains("__eightbit_") => comparison.whole_program(input)?,
            _ => return Ok(None),
        }
        Ok(
            (comparison.assumptions + comparison.proofs + comparison.assertions > 0)
                .then_some(comparison),
        )
    }

    fn record(&mut self, kind: &str) -> Result<(), String> {
        match kind {
            "assume" => self.assumptions += 1,
            "prove" => self.proofs += 1,
            "assert" => self.assertions += 1,
            _ => return Err(format!("Unknown contract kind {kind}")),
        }
        Ok(())
    }

    fn kernel(&mut self, input: &str) -> Result<(), String> {
        let mut start = 0;
        for token in lexer::lex(input).map_err(|error| error.message)? {
            if let lexer::TokenKind::Annotation(body) = token.kind {
                let tokens = lexer::lex(&body).map_err(|error| error.message)?;
                let lexer::TokenKind::Ident(kind) = &tokens[0].kind else {
                    return Err("Missing contract name".into());
                };
                self.record(kind)?;
                self.source.push_str(&input[start..token.span.start]);
                self.source.push(' ');
                start = token.span.end;
            }
        }
        self.source.push_str(&input[start..]);
        Ok(())
    }

    fn whole_program(&mut self, input: &str) -> Result<(), String> {
        let mut tokens = c99::preprocess::token_texts(input)?.peekable();
        while let Some(token) = tokens.next() {
            match token.as_str() {
                "__eightbit_annotation_begin" | "__eightbit_annotation_end" => continue,
                "__eightbit_assert" | "__eightbit_assume" | "__eightbit_prove"
                    if tokens.peek().is_some_and(|next| next == "(") =>
                {
                    self.record(&token["__eightbit_".len()..])?;
                    // Predicates are pure expressions. A quoted semicolon
                    // is a literal token. Keep an empty statement so an
                    // unbraced if/else still has its original control flow.
                    if !tokens.any(|t| t == ";") {
                        return Err("Missing contract terminator".into());
                    }
                    self.source.push_str("; ");
                }
                _ => {
                    self.source.push_str(&token);
                    self.source.push(' ');
                }
            }
        }
        Ok(())
    }
}
