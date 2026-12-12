//! A source-span-preserving lexer for the implemented C subset.
use crate::{Diagnostic, Span};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Ident(String),
    Number(String),
    StringLiteral(String),
    /// A recognized statement annotation, without its /*@ and @*/ delimiters.
    Annotation(String),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semicolon,
    Comma,
    Assign,
    Plus,
    Minus,
    Star,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Bang,
    LogicalAnd,
    LogicalOr,
    Increment,
    Decrement,
    Eof,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

pub fn lex(source: &str) -> Result<Vec<Token>, Diagnostic> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut pos = 0;
    let mut line_has_token = false;
    while pos < bytes.len() {
        let start = pos;
        let ch = bytes[pos];
        if ch.is_ascii_whitespace() {
            if matches!(ch, b'\r' | b'\n') {
                line_has_token = false;
            }
            pos += 1;
            continue;
        }
        if ch == b'/' && bytes.get(pos + 1) == Some(&b'/') {
            pos += 2;
            while pos < bytes.len() && !matches!(bytes[pos], b'\r' | b'\n') {
                pos += 1;
            }
            continue;
        }
        if ch == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            let annotation = bytes.get(pos + 2) == Some(&b'@');
            pos += 2;
            while pos + 1 < bytes.len() && &bytes[pos..pos + 2] != b"*/" {
                pos += 1;
            }
            if pos + 1 >= bytes.len() {
                return Err(Diagnostic::new(
                    "unterminated block comment",
                    Span {
                        start,
                        end: bytes.len(),
                    },
                ));
            }
            if annotation {
                if pos < start + 4 || bytes.get(pos - 1) != Some(&b'@') {
                    return Err(Diagnostic::new(
                        "recognized annotations must end with @*/",
                        Span {
                            start,
                            end: pos + 2,
                        },
                    ));
                }
                tokens.push(Token {
                    kind: TokenKind::Annotation(source[start + 3..pos - 1].to_owned()),
                    span: Span {
                        start,
                        end: pos + 2,
                    },
                });
                pos += 2;
                line_has_token = true;
                continue;
            }
            pos += 2;
            if bytes[start..pos]
                .iter()
                .any(|byte| matches!(byte, b'\r' | b'\n'))
            {
                line_has_token = false;
            }
            continue;
        }
        if ch == b'#' {
            if line_has_token {
                return Err(Diagnostic::new(
                    "a preprocessing directive must start a line before any C tokens",
                    Span {
                        start,
                        end: start + 1,
                    },
                ));
            }
            known_header_include(source, &mut pos)?;
            continue;
        }
        let kind = if ch == b'"' {
            TokenKind::StringLiteral(string_literal(source, &mut pos)?)
        } else if ch.is_ascii_alphabetic() || ch == b'_' {
            pos += 1;
            while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                pos += 1;
            }
            TokenKind::Ident(source[start..pos].to_string())
        } else if ch.is_ascii_digit() {
            pos += 1;
            while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                pos += 1;
            }
            TokenKind::Number(source[start..pos].to_string())
        } else {
            pos += 1;
            // Longest match keeps logical, comparison, and increment tokens
            // distinct from their one-character arithmetic relatives.
            if pos < bytes.len() {
                let pair = &bytes[start..=pos];
                let compound = match pair {
                    b"++" => Some(TokenKind::Increment),
                    b"--" => Some(TokenKind::Decrement),
                    b"==" => Some(TokenKind::Eq),
                    b"!=" => Some(TokenKind::Ne),
                    b"<=" => Some(TokenKind::Le),
                    b">=" => Some(TokenKind::Ge),
                    b"&&" => Some(TokenKind::LogicalAnd),
                    b"||" => Some(TokenKind::LogicalOr),
                    _ => None,
                };
                if let Some(kind) = compound {
                    pos += 1;
                    line_has_token = true;
                    tokens.push(Token {
                        kind,
                        span: Span { start, end: pos },
                    });
                    continue;
                }
                if [b"+=".as_slice(), b"-=", b"*=", b"&=", b"|=", b"^=", b"->"].contains(&pair) {
                    return Err(Diagnostic::new(
                        format!("unsupported operator '{}'", &source[start..=pos]),
                        Span {
                            start,
                            end: pos + 1,
                        },
                    ));
                }
            }
            match ch {
                b'(' => TokenKind::LParen,
                b')' => TokenKind::RParen,
                b'{' => TokenKind::LBrace,
                b'}' => TokenKind::RBrace,
                b'[' => TokenKind::LBracket,
                b']' => TokenKind::RBracket,
                b';' => TokenKind::Semicolon,
                b',' => TokenKind::Comma,
                b'=' => TokenKind::Assign,
                b'+' => TokenKind::Plus,
                b'-' => TokenKind::Minus,
                b'*' => TokenKind::Star,
                b'&' => TokenKind::Amp,
                b'|' => TokenKind::Pipe,
                b'^' => TokenKind::Caret,
                b'~' => TokenKind::Tilde,
                b'!' => TokenKind::Bang,
                b'<' if bytes.get(pos) == Some(&b'<') => {
                    pos += 1;
                    TokenKind::Shl
                }
                b'>' if bytes.get(pos) == Some(&b'>') => {
                    pos += 1;
                    TokenKind::Shr
                }
                b'<' => TokenKind::Lt,
                b'>' => TokenKind::Gt,
                _ => {
                    let character = source[start..].chars().next().unwrap();
                    let message = format!("unsupported character or operator '{character}'");
                    return Err(Diagnostic::new(
                        message,
                        Span {
                            start,
                            end: start + character.len_utf8(),
                        },
                    ));
                }
            }
        };
        line_has_token = true;
        tokens.push(Token {
            kind,
            span: Span { start, end: pos },
        });
    }
    tokens.push(Token {
        kind: TokenKind::Eof,
        span: Span {
            start: pos,
            end: pos,
        },
    });
    Ok(tokens)
}

/// Recognize fixed-width integer, printf, and 16-bit memory header contracts without
/// filesystem preprocessing or parsing host typedefs/declarations. Leave
/// the original source untouched so diagnostics retain exact offsets and lines.
/// Unknown headers and every other directive remain explicit unsupported input.
fn known_header_include(source: &str, pos: &mut usize) -> Result<(), Diagnostic> {
    let bytes = source.as_bytes();
    let start = *pos;
    let end = bytes[start..]
        .iter()
        .position(|byte| matches!(byte, b'\r' | b'\n'))
        .map_or(bytes.len(), |offset| start + offset);
    *pos += 1;
    include_space(bytes, pos, end)?;
    let keyword_start = *pos;
    while *pos < end && (bytes[*pos].is_ascii_alphanumeric() || bytes[*pos] == b'_') {
        *pos += 1;
    }
    if &source[keyword_start..*pos] != "include" {
        return Err(Diagnostic::new(
            "preprocessing supports only quoted or angle includes of stdint.h, stdio.h, and eightbit.h",
            Span {
                start,
                end: (*pos).max(start + 1),
            },
        ));
    }
    include_space(bytes, pos, end)?;
    let header_start = *pos;
    let close = match bytes.get(*pos).filter(|_| *pos < end) {
        Some(b'"') => b'"',
        Some(b'<') => b'>',
        _ => return Err(Diagnostic::new(
                "include requires an exact quoted or angle-bracket header name (stdint.h, stdio.h, or eightbit.h)",
            Span { start: *pos, end },
        )),
    };
    *pos += 1;
    let name_start = *pos;
    while *pos < end && bytes[*pos] != close {
        *pos += 1;
    }
    if *pos == end {
        return Err(Diagnostic::new(
            "unterminated include header name",
            Span {
                start: header_start,
                end,
            },
        ));
    }
    let name = &source[name_start..*pos];
    *pos += 1;
    if !matches!(name, "stdint.h" | "stdio.h" | "eightbit.h") {
        return Err(Diagnostic::new(
            format!("unsupported include '{name}'; supported header contracts are stdint.h, stdio.h, and eightbit.h"),
            Span { start: header_start, end: *pos },
        ));
    }
    include_space(bytes, pos, end)?;
    if *pos != end {
        return Err(Diagnostic::new(
            "extra tokens after include directive",
            Span { start: *pos, end },
        ));
    }
    Ok(())
}

/// Whitespace and same-line comments around a recognized directive. Multiline
/// directive comments and backslash continuations are deliberately unsupported.
fn include_space(bytes: &[u8], pos: &mut usize, end: usize) -> Result<(), Diagnostic> {
    loop {
        while *pos < end && bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if *pos + 1 < end && &bytes[*pos..*pos + 2] == b"//" {
            *pos = end;
        } else if *pos + 1 < end && &bytes[*pos..*pos + 2] == b"/*" {
            let start = *pos;
            *pos += 2;
            while *pos + 1 < end && &bytes[*pos..*pos + 2] != b"*/" {
                *pos += 1;
            }
            if *pos + 1 >= end {
                return Err(Diagnostic::new(
                    "include comments must close on the same line; multiline directive comments are not implemented",
                    Span { start, end },
                ));
            }
            *pos += 2;
            continue;
        }
        return Ok(());
    }
}

fn string_literal(source: &str, pos: &mut usize) -> Result<String, Diagnostic> {
    let bytes = source.as_bytes();
    let start = *pos;
    *pos += 1;
    let mut output = String::new();
    while *pos < bytes.len() {
        let at = *pos;
        let byte = bytes[*pos];
        *pos += 1;
        if byte == b'"' {
            return Ok(output);
        }
        if byte == b'\n' || byte == b'\r' {
            return Err(Diagnostic::new(
                "unescaped newline in string literal",
                Span {
                    start: at,
                    end: *pos,
                },
            ));
        }
        let value = if byte == b'\\' {
            let escape = *bytes.get(*pos).ok_or_else(|| {
                Diagnostic::new("unterminated string literal", Span { start, end: *pos })
            })?;
            *pos += 1;
            match escape {
                b'n' => 10,
                b'r' => 13,
                b't' => 9,
                b'a' => 7,
                b'b' => 8,
                b'f' => 12,
                b'v' => 11,
                b'\\' | b'"' | b'\'' | b'?' => u32::from(escape),
                b'0'..=b'7' => {
                    let mut value = u32::from(escape - b'0');
                    for _ in 0..2 {
                        if let Some(digit @ b'0'..=b'7') = bytes.get(*pos) {
                            value = value * 8 + u32::from(*digit - b'0');
                            *pos += 1;
                        } else {
                            break;
                        }
                    }
                    value
                }
                b'x' => {
                    let digits = *pos;
                    let mut value = 0u32;
                    while let Some(digit) =
                        bytes.get(*pos).and_then(|b| char::from(*b).to_digit(16))
                    {
                        value = value.saturating_mul(16).saturating_add(digit);
                        *pos += 1;
                    }
                    if digits == *pos {
                        return Err(Diagnostic::new(
                            "hexadecimal escape requires digits",
                            Span {
                                start: at,
                                end: *pos,
                            },
                        ));
                    }
                    value
                }
                _ => {
                    return Err(Diagnostic::new(
                        "unsupported string escape",
                        Span {
                            start: at,
                            end: *pos,
                        },
                    ))
                }
            }
        } else {
            u32::from(byte)
        };
        if value > 127 {
            let end = if byte >= 128 {
                at + source[at..].chars().next().unwrap().len_utf8()
            } else {
                *pos
            };
            return Err(Diagnostic::new(
                "string literals currently support ASCII bytes only",
                Span { start: at, end },
            ));
        }
        output.push(char::from(value as u8));
    }
    Err(Diagnostic::new(
        "unterminated string literal",
        Span { start, end: *pos },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognized_annotation_comments_keep_text_and_original_spans() {
        let source = "/* ordinary */\n/*@ assume(x < 8); @*/\n/* ignored @ token */";
        let tokens = lex(source).unwrap();
        assert_eq!(tokens.len(), 2);
        assert_eq!(
            tokens[0].kind,
            TokenKind::Annotation(" assume(x < 8); ".into())
        );
        assert_eq!(
            &source[tokens[0].span.start..tokens[0].span.end],
            "/*@ assume(x < 8); @*/"
        );
        for source in ["/*@ assume(1); */", "/*@*/", "/*@ assume(1); @"] {
            let error = lex(source).unwrap_err();
            assert!(error.span.end <= source.len());
        }
    }
    #[test]
    fn stdint_includes_accept_exact_quoted_and_angle_names_with_layout() {
        for directive in [
            "#include \"stdint.h\"\n",
            "#include <stdint.h>\n",
            "  # include \"stdint.h\"  // standard types\r\n",
            "\t# /* before */ include /* header */ <stdint.h> /* after */\r\n",
            "/* preceding comment */ #include\"stdint.h\"\n",
            "/* previous\nline */ #include <stdint.h>\n",
        ] {
            let source = format!("{directive}uint8_t f(void){{return 1;}}");
            let tokens = lex(&source).unwrap();
            assert_eq!(tokens[0].kind, TokenKind::Ident("uint8_t".into()));
            assert_eq!(tokens[0].span.start, directive.len());
            assert_eq!(&source[tokens[0].span.start..tokens[0].span.end], "uint8_t");
            assert_eq!(
                tokens
                    .iter()
                    .filter(|token| token.kind == TokenKind::Semicolon)
                    .count(),
                1
            );
        }
        assert_eq!(lex("#include <stdint.h>").unwrap().len(), 1); // EOF only
        let twice = lex("#include <stdint.h>\r\n#include \"stdint.h\"\nuint16_t").unwrap();
        assert_eq!(twice[0].kind, TokenKind::Ident("uint16_t".into()));
        for directive in [
            "#include <stdio.h>",
            "#include \"stdio.h\" /* printf */",
            "#include <eightbit.h>",
            "#include \"eightbit.h\" /* memory */",
        ] {
            assert_eq!(lex(directive).unwrap().len(), 1);
        }
    }
    #[test]
    fn unsupported_includes_and_directives_are_never_silently_ignored() {
        for source in [
            "#include \"ctypes.h\"",
            "#include \"inttypes.h\"",
            "#include \"foostdint.h\"",
            "#include \"stdint.h.extra\"",
            "#include \"./stdint.h\"",
            "#include \"fooeightbit.h\"",
            "#include \"eightbit.h.extra\"",
            "#include <stdint.h >",
            "#include \"STDINT.H\"",
            "#include \"missing.h\"",
            "#include <stdlib.h>",
            "#include \"\"",
            "#include HEADER",
            "#include",
            "#include <stdint.h",
            "#include \"stdint.h",
            "#include \"stdint.h\" int value;",
            "#include <stdint.h> /**/ extra",
            "#include <stdint.h> #include <stdint.h>",
            "#include <stdint.h> /* unfinished",
            "#include <stdint.h> /* multi\nline */",
            "#include \\\n<stdint.h>",
            "#define X 1",
            "#if 0",
            "#pragma once",
            "#include_next <stdint.h>",
            "#includefoo <stdint.h>",
        ] {
            let error = lex(source).unwrap_err();
            assert!(error.span.end <= source.len(), "{source}");
            assert!(!error.message.is_empty());
        }
    }
    #[test]
    fn includes_require_the_first_preprocessing_token_on_a_line() {
        for source in [
            "uint8_t #include <stdint.h>",
            "uint8_t f(){return #include <stdint.h>\n1;}",
            "1 /* comment */ #include <stdint.h>",
            "++ #include <stdint.h>",
        ] {
            let error = lex(source).unwrap_err();
            assert!(error.message.contains("must start a line"), "{error}");
            assert_eq!(&source[error.span.start..error.span.end], "#");
        }
        // A comment newline is a real new source line, even after an old token.
        let tokens = lex("1 /* comment\n*/ #include <stdint.h>\n2").unwrap();
        assert_eq!(tokens[0].kind, TokenKind::Number("1".into()));
        assert_eq!(tokens[1].kind, TokenKind::Number("2".into()));
        let tokens = lex("\"#include <missing.h>\"").unwrap();
        assert!(matches!(tokens[0].kind, TokenKind::StringLiteral(_)));
    }
    #[test]
    fn comments_preserve_original_offsets() {
        let src = "/* ignore */ byte f // line\n (void){}";
        let tokens = lex(src).unwrap();
        assert_eq!(&src[tokens[0].span.start..tokens[0].span.end], "byte");
        assert_eq!(tokens[2].kind, TokenKind::LParen);
    }
    #[test]
    fn rejects_unterminated_comments_and_utf8_at_valid_spans() {
        assert_eq!(lex("/* no").unwrap_err().span, Span { start: 0, end: 5 });
        let error = lex("byte é").unwrap_err();
        assert_eq!(error.span, Span { start: 5, end: 7 });
        assert_eq!(
            error.render("byte é"),
            "1:6: unsupported character or operator 'é'"
        );
    }
    #[test]
    fn compound_tokens_are_distinct_and_keep_spans() {
        let tokens = lex("a&&b || !c == d != e <= f >= g++; --h").unwrap();
        for kind in [
            TokenKind::LogicalAnd,
            TokenKind::LogicalOr,
            TokenKind::Bang,
            TokenKind::Eq,
            TokenKind::Ne,
            TokenKind::Le,
            TokenKind::Ge,
            TokenKind::Increment,
            TokenKind::Decrement,
        ] {
            assert!(tokens.iter().any(|token| token.kind == kind));
        }
        assert_eq!(tokens[1].span, Span { start: 1, end: 3 });
        assert!(lex("a+=b").is_err());
    }
    #[test]
    fn strings_decode_supported_escapes_and_reject_malformed_literals() {
        let tokens = lex(r#""A\n\t\"\\\101\x42""#).unwrap();
        assert_eq!(
            tokens[0].kind,
            TokenKind::StringLiteral("A\n\t\"\\AB".into())
        );
        for source in [
            "\"unfinished",
            "\"bad\nnewline\"",
            r#""\x""#,
            r#""\q""#,
            r#""\x100""#,
            "\"é\"",
        ] {
            assert!(lex(source).is_err(), "{source}");
        }
    }
}
