//! A bounded, in-process C preprocessor for native, single-file programs.
//!
//! Tokens, rather than textual replacement, keep literals intact and give
//! recursive macros the usual C rescan rules. Includes are deliberately limited
//! to the target headers below; host headers would describe the wrong ABI.

use std::collections::{BTreeSet, HashMap};

const MAX_TOKENS: usize = 1_000_000;
const MAX_EXPANSIONS: usize = 100_000;
const MAX_DEPTH: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Token {
    text: String,
    space: bool,
    // A token remembers macros that have already replaced it. A global
    // recursion guard would incorrectly suppress independent nested calls.
    hidden: BTreeSet<String>,
}

impl Token {
    fn new(text: impl Into<String>, space: bool) -> Self {
        Self {
            text: text.into(),
            space,
            hidden: BTreeSet::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Macro {
    parameters: Option<Vec<String>>,
    variadic: bool,
    replacement: Vec<Token>,
}

struct Conditional {
    parent: bool,
    active: bool,
    matched: bool,
    saw_else: bool,
}

struct Processor {
    macros: HashMap<String, Macro>,
    expansions: usize,
}

/// Preprocess C using the native 8-bit target headers and caller definitions.
/// Values in `defines` are replacement text; use `"1"` for a bare command-line
/// `-DNAME`, and `""` for an explicitly empty `-DNAME=`. Unknown headers and
/// unsupported directives are errors, including their source line number.
pub fn preprocess(source: &str, defines: &[(String, String)]) -> Result<String, String> {
    let mut processor = Processor {
        macros: HashMap::new(),
        expansions: 0,
    };
    for (name, value) in [
        ("__STDC__", "1"),
        ("__STDC_VERSION__", "199901L"),
        ("__STDC_HOSTED__", "0"),
        ("__EIGHTBIT__", "1"),
    ] {
        processor.define(&format!("{name} {value}"))?;
    }
    for (name, replacement) in defines {
        if !identifier(name) {
            return Err(format!("invalid predefined macro name '{name}'"));
        }
        processor.define(&format!("{name} {replacement}"))?;
    }
    processor.source(source, "<input>", 0)
}

impl Processor {
    fn source(&mut self, source: &str, file: &str, depth: usize) -> Result<String, String> {
        if depth >= MAX_DEPTH {
            return Err("preprocessor include nesting limit exceeded".into());
        }
        let (spliced, line_numbers) = splice_lines(source);
        let clean = remove_comments(&spliced).map_err(|e| format!("{file}: {e}"))?;
        let mut conditionals: Vec<Conditional> = Vec::new();
        let mut pending = Vec::new();
        let mut output = String::new();
        for (index, line) in clean.split('\n').enumerate() {
            let number = line_numbers.get(index).copied().unwrap_or(index + 1);
            let result = (|| -> Result<(), String> {
                let active = conditionals.last().is_none_or(|c| c.active);
                let text = line.trim_start();
                if let Some(directive) = text.strip_prefix('#') {
                    self.flush(&mut pending, &mut output)?;
                    let directive = directive.trim_start();
                    let end = directive
                        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .unwrap_or(directive.len());
                    let command = &directive[..end];
                    let rest = directive[end..].trim_start();
                    match command {
                        "if" | "ifdef" | "ifndef" => {
                            let selected = if !active {
                                false
                            } else if command == "if" {
                                self.condition(rest)?
                            } else {
                                let name = single_identifier(rest)?;
                                self.macros.contains_key(name) == (command == "ifdef")
                            };
                            conditionals.push(Conditional {
                                parent: active,
                                active: active && selected,
                                matched: selected,
                                saw_else: false,
                            });
                        }
                        "elif" => {
                            let last = conditionals.last_mut().ok_or("#elif without #if")?;
                            if last.saw_else {
                                return Err("#elif after #else".into());
                            }
                            let selected = last.parent && !last.matched && self.condition(rest)?;
                            last.active = selected;
                            last.matched |= selected;
                        }
                        "else" => {
                            require_empty(rest, "#else")?;
                            let last = conditionals.last_mut().ok_or("#else without #if")?;
                            if last.saw_else {
                                return Err("duplicate #else".into());
                            }
                            last.active = last.parent && !last.matched;
                            last.matched = true;
                            last.saw_else = true;
                        }
                        "endif" => {
                            require_empty(rest, "#endif")?;
                            conditionals.pop().ok_or("#endif without #if")?;
                        }
                        _ if !active => {}
                        "define" => self.define(rest)?,
                        "undef" => {
                            self.macros.remove(single_identifier(rest)?);
                        }
                        "include" => {
                            let tokens = self.expand(tokenize(rest)?, 0)?;
                            let name = include_name(&tokens)?;
                            let header = header(&name).ok_or_else(|| format!(
                                "unsupported include '{name}'; only native target headers are available"
                            ))?;
                            output.push_str(&self.source(header, &name, depth + 1)?);
                        }
                        "error" => return Err(format!("#error {rest}")),
                        "" => require_empty(rest, "#")?,
                        _ => return Err(format!("unsupported preprocessing directive #{command}")),
                    }
                } else if active {
                    let mut tokens = tokenize(line)?;
                    if let Some(first) = tokens.first_mut() {
                        first.space = true;
                    }
                    pending.extend(tokens);
                    if pending.len() > MAX_TOKENS {
                        return Err("preprocessor token limit exceeded".into());
                    }
                }
                Ok(())
            })();
            result.map_err(|e| format!("{file}:{number}: {e}"))?;
        }
        if !conditionals.is_empty() {
            return Err(format!("{file}: unterminated #if conditional"));
        }
        self.flush(&mut pending, &mut output)
            .map_err(|e| format!("{file}: {e}"))?;
        Ok(output)
    }

    fn flush(&mut self, pending: &mut Vec<Token>, output: &mut String) -> Result<(), String> {
        if pending.is_empty() {
            return Ok(());
        }
        for token in self.expand(std::mem::take(pending), 0)? {
            if !token.text.is_empty() {
                output.push_str(&token.text);
                output.push(' ');
            }
        }
        output.push('\n');
        Ok(())
    }

    fn define(&mut self, text: &str) -> Result<(), String> {
        let tokens = tokenize(text)?;
        let name = tokens
            .first()
            .filter(|t| identifier(&t.text))
            .ok_or("#define requires a macro name")?
            .text
            .clone();
        if name == "defined" {
            return Err("'defined' cannot be a macro name".into());
        }
        let mut at = 1;
        let mut parameters = None;
        let mut variadic = false;
        if tokens.get(at).is_some_and(|t| t.text == "(" && !t.space) {
            at += 1;
            let mut names = Vec::new();
            if tokens.get(at).is_some_and(|t| t.text == ")") {
                at += 1;
            } else {
                loop {
                    let next = tokens.get(at).ok_or("unterminated macro parameter list")?;
                    if next.text == "..." {
                        variadic = true;
                        at += 1;
                        if tokens.get(at).is_none_or(|t| t.text != ")") {
                            return Err("variadic marker must end a macro parameter list".into());
                        }
                        at += 1;
                        break;
                    }
                    if !identifier(&next.text) || next.text == "__VA_ARGS__" {
                        return Err("invalid macro parameter".into());
                    }
                    if names.contains(&next.text) {
                        return Err("duplicate macro parameter".into());
                    }
                    names.push(next.text.clone());
                    at += 1;
                    match tokens.get(at).map(|t| t.text.as_str()) {
                        Some(")") => {
                            at += 1;
                            break;
                        }
                        Some(",") => {
                            at += 1;
                        }
                        _ => return Err("expected ',' or ')' in macro parameter list".into()),
                    }
                }
            }
            parameters = Some(names);
        }
        let replacement = tokens[at..].to_vec();
        if replacement.first().is_some_and(|t| t.text == "##")
            || replacement.last().is_some_and(|t| t.text == "##")
        {
            return Err("## cannot begin or end a macro replacement".into());
        }
        for (index, token) in replacement.iter().enumerate() {
            if token.text == "__VA_ARGS__" && !variadic {
                return Err("__VA_ARGS__ requires a variadic macro".into());
            }
            if token.text == "#" && parameters.is_some() {
                let next = replacement.get(index + 1).map(|t| t.text.as_str());
                if !next.is_some_and(|name| {
                    parameters.as_ref().unwrap().iter().any(|p| p == name)
                        || variadic && name == "__VA_ARGS__"
                }) {
                    return Err("# must stringify a macro parameter".into());
                }
            }
        }
        let definition = Macro {
            parameters,
            variadic,
            replacement,
        };
        if let Some(previous) = self.macros.get(&name) {
            // Leading whitespace is immaterial to the replacement itself.
            let same = previous.parameters == definition.parameters
                && previous.variadic == variadic
                && previous.replacement.len() == definition.replacement.len()
                && previous
                    .replacement
                    .iter()
                    .zip(&definition.replacement)
                    .enumerate()
                    .all(|(index, (old, new))| {
                        old.text == new.text && (index == 0 || old.space == new.space)
                    });
            if !same {
                return Err(format!("conflicting redefinition of macro '{name}'"));
            }
        }
        self.macros.insert(name, definition);
        Ok(())
    }

    fn expand(&mut self, mut tokens: Vec<Token>, depth: usize) -> Result<Vec<Token>, String> {
        if depth >= MAX_DEPTH {
            return Err("macro argument nesting limit exceeded".into());
        }
        let mut at = 0;
        while at < tokens.len() {
            if tokens.len() > MAX_TOKENS {
                return Err("macro expansion token limit exceeded".into());
            }
            let name = tokens[at].text.clone();
            let Some(definition) = self.macros.get(&name).cloned() else {
                at += 1;
                continue;
            };
            if tokens[at].hidden.contains(&name) {
                at += 1;
                continue;
            }
            let mut end = at + 1;
            let mut hidden = tokens[at].hidden.clone();
            let replacement = if let Some(parameters) = &definition.parameters {
                if tokens.get(end).is_none_or(|t| t.text != "(") {
                    at += 1;
                    continue;
                }
                let (mut arguments, close) = macro_arguments(&tokens, end)?;
                end = close + 1;
                hidden = hidden
                    .intersection(&tokens[close].hidden)
                    .cloned()
                    .collect();
                if parameters.is_empty() && arguments.len() == 1 && arguments[0].is_empty() {
                    arguments.clear();
                }
                if arguments.len() < parameters.len()
                    || !definition.variadic && arguments.len() != parameters.len()
                {
                    return Err(format!(
                        "macro '{name}' expects {}{} arguments, got {}",
                        parameters.len(),
                        if definition.variadic { " or more" } else { "" },
                        arguments.len()
                    ));
                }
                let mut raw: HashMap<String, Vec<Token>> = parameters
                    .iter()
                    .cloned()
                    .zip(arguments.iter().cloned())
                    .collect();
                if definition.variadic {
                    let mut tail = Vec::new();
                    for (index, argument) in
                        arguments.into_iter().skip(parameters.len()).enumerate()
                    {
                        if index != 0 {
                            tail.push(Token::new(",", false));
                        }
                        tail.extend(argument);
                    }
                    raw.insert("__VA_ARGS__".into(), tail);
                }
                self.substitute(&definition.replacement, &raw, depth + 1)?
            } else {
                paste(definition.replacement.clone())?
            };
            self.expansions += 1;
            if self.expansions > MAX_EXPANSIONS {
                return Err("macro expansion budget exceeded".into());
            }
            hidden.insert(name);
            let leading = tokens[at].space;
            let mut replacement = replacement;
            for token in &mut replacement {
                token.hidden.extend(hidden.iter().cloned());
            }
            if let Some(first) = replacement.first_mut() {
                first.space = leading;
            }
            let empty = replacement.is_empty();
            tokens.splice(at..end, replacement);
            if empty {
                // Removing an empty macro must not erase an existing token
                // boundary when an enclosing macro later stringifies it.
                if let Some(next) = tokens.get_mut(at) {
                    next.space |= leading;
                }
            }
            // Rescan at the same position, including following source tokens.
            // Thus an object macro expanding to a function name can call it.
        }
        Ok(tokens)
    }

    fn substitute(
        &mut self,
        replacement: &[Token],
        raw: &HashMap<String, Vec<Token>>,
        depth: usize,
    ) -> Result<Vec<Token>, String> {
        let mut expanded = HashMap::new();
        let mut result = Vec::new();
        let mut at = 0;
        while at < replacement.len() {
            let token = &replacement[at];
            if token.text == "#" {
                let name = &replacement[at + 1].text;
                result.push(Token::new(stringify(&raw[name]), token.space));
                at += 2;
                continue;
            }
            if let Some(argument) = raw.get(&token.text) {
                let adjacent_paste = at > 0 && replacement[at - 1].text == "##"
                    || replacement.get(at + 1).is_some_and(|t| t.text == "##");
                let mut values = if adjacent_paste {
                    argument.clone()
                } else {
                    if !expanded.contains_key(&token.text) {
                        expanded.insert(token.text.clone(), self.expand(argument.clone(), depth)?);
                    }
                    expanded[&token.text].clone()
                };
                if values.is_empty() && adjacent_paste {
                    values.push(Token::new("", token.space));
                }
                if let Some(first) = values.first_mut() {
                    first.space = token.space;
                }
                result.extend(values);
            } else {
                result.push(token.clone());
            }
            at += 1;
        }
        paste(result)
    }

    fn condition(&mut self, text: &str) -> Result<bool, String> {
        let input = tokenize(text)?;
        let mut tokens = Vec::new();
        let mut at = 0;
        while at < input.len() {
            if input[at].text != "defined" {
                tokens.push(input[at].clone());
                at += 1;
                continue;
            }
            at += 1;
            let parenthesized = input.get(at).is_some_and(|t| t.text == "(");
            if parenthesized {
                at += 1;
            }
            let name = input
                .get(at)
                .filter(|t| identifier(&t.text))
                .ok_or("defined requires an identifier")?;
            tokens.push(Token::new(
                if self.macros.contains_key(&name.text) {
                    "1"
                } else {
                    "0"
                },
                true,
            ));
            at += 1;
            if parenthesized {
                if input.get(at).is_none_or(|t| t.text != ")") {
                    return Err("expected ')' after defined".into());
                }
                at += 1;
            }
        }
        let mut tokens = self.expand(tokens, 0)?;
        for token in &mut tokens {
            if identifier(&token.text) {
                token.text = "0".into();
            }
        }
        let mut expression = Expression {
            tokens: &tokens,
            at: 0,
            depth: 0,
        };
        let value = expression.conditional(true)?;
        if expression.at != tokens.len() {
            return Err(format!(
                "unexpected '{}' in #if",
                tokens[expression.at].text
            ));
        }
        Ok(value.bits != 0)
    }
}

fn identifier(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn single_identifier(text: &str) -> Result<&str, String> {
    let text = text.trim();
    if identifier(text) {
        Ok(text)
    } else {
        Err("expected one identifier".into())
    }
}

fn require_empty(text: &str, directive: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        Ok(())
    } else {
        Err(format!("unexpected tokens after {directive}"))
    }
}

fn splice_lines(source: &str) -> (String, Vec<usize>) {
    let bytes = source.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut lines = vec![1];
    let mut line = 1;
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'\\' && bytes.get(at + 1) == Some(&b'\n') {
            at += 2;
            line += 1;
        } else if bytes[at] == b'\\' && bytes.get(at + 1..at + 3) == Some(b"\r\n") {
            at += 3;
            line += 1;
        } else {
            output.push(bytes[at]);
            if bytes[at] == b'\n' {
                line += 1;
                lines.push(line);
            }
            at += 1;
        }
    }
    (
        String::from_utf8(output).expect("removing ASCII line splices preserves UTF-8"),
        lines,
    )
}

fn remove_comments(source: &str) -> Result<String, String> {
    scan_comments(source, |_| {})
}

/// Visit file-level metadata before preprocessing, using the same handling
/// of literals, line splices and ordinary comments as the C frontend.
pub(crate) fn profile_comments(source: &str) -> Result<Vec<String>, String> {
    let (spliced, _) = splice_lines(source);
    let mut profiles = Vec::new();
    scan_comments(&spliced, |body| {
        if let Some((marker, data)) = body.trim().split_once('\n') {
            if marker.trim() == "cc8b-profile" {
                profiles.push(data.to_owned());
            }
        }
    })?;
    Ok(profiles)
}

fn scan_comments(source: &str, mut visit: impl FnMut(&str)) -> Result<String, String> {
    let bytes = source.as_bytes();
    let mut result = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'\'' || bytes[at] == b'"' {
            let end = literal_end(bytes, at)?;
            result.extend_from_slice(&bytes[at..end]);
            at = end;
        } else if bytes.get(at..at + 2) == Some(b"//") {
            result.push(b' ');
            at += 2;
            while at < bytes.len() && bytes[at] != b'\n' {
                at += 1;
            }
        } else if bytes.get(at..at + 2) == Some(b"/*") {
            let annotation = bytes.get(at + 2) == Some(&b'@');
            at += 2;
            let start = at;
            while at < bytes.len() && bytes.get(at..at + 2) != Some(b"*/") {
                at += 1;
            }
            if at == bytes.len() {
                return Err("unterminated block comment".into());
            }
            visit(&source[start..at]);
            if annotation {
                let body = &source[start + 1..at];
                if let Some(body) = body.strip_suffix('@') {
                    result.extend_from_slice(annotation_text(body).as_bytes());
                } else {
                    // Keep the error token conditional on preprocessing. An
                    // inactive #if arm must not introduce a live contract.
                    result.extend_from_slice(b" __eightbit_invalid_annotation ");
                }
            } else {
                result.push(b' ');
            }
            result.extend(bytes[start..at].iter().filter(|&&b| b == b'\n'));
            at += 2;
        } else {
            result.push(bytes[at]);
            at += 1;
        }
    }
    Ok(String::from_utf8(result).expect("comment removal preserves UTF-8"))
}

// Convert only marked comments into statements before conditional selection.
// Body newlines become spaces, so a '#' inside an annotation cannot become a
// preprocessing directive. The caller restores the original newline count.
// Statement keywords get reserved names before macro expansion (assert.h must
// not rewrite an annotation's `assert`). Predicates still expand C macros.
fn annotation_text(body: &str) -> String {
    let bytes = body.as_bytes();
    let mut output = String::from(" __eightbit_annotation_begin ");
    let mut at = 0;
    let mut first = true;
    let mut depth = 0usize;
    while at < bytes.len() {
        if bytes[at] == b'\'' || bytes[at] == b'"' {
            let end = literal_end(bytes, at).unwrap_or(bytes.len());
            output.push_str(&body[at..end].replace('\n', " "));
            at = end;
            first = false;
        } else if bytes[at].is_ascii_alphabetic() || bytes[at] == b'_' {
            let start = at;
            at += 1;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                at += 1;
            }
            let name = &body[start..at];
            if first && matches!(name, "assume" | "prove" | "assert") {
                output.push_str("__eightbit_");
            }
            output.push_str(name);
            first = false;
        } else {
            match bytes[at] {
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b';' if depth == 0 => first = true,
                _ => {}
            }
            output.push(if bytes[at] == b'\n' {
                ' '
            } else {
                bytes[at] as char
            });
            at += 1;
        }
    }
    output.push_str(" __eightbit_annotation_end ");
    output
}

fn literal_end(bytes: &[u8], start: usize) -> Result<usize, String> {
    let delimiter = bytes[start];
    let mut at = start + 1;
    while at < bytes.len() {
        if bytes[at] == delimiter {
            return Ok(at + 1);
        }
        if bytes[at] == b'\n' || bytes[at] == b'\r' {
            break;
        }
        if bytes[at] == b'\\' {
            at += 1;
        }
        at += 1;
    }
    Err(if delimiter == b'"' {
        "unterminated string literal"
    } else {
        "unterminated character literal"
    }
    .into())
}

/// Inspect expanded C tokens without exposing macro state. Quotes and escaped
/// characters stay in a single token, even when they contain whitespace.
pub fn token_texts(source: &str) -> Result<impl Iterator<Item = String>, String> {
    Ok(tokenize(source)?.into_iter().map(|token| token.text))
}

fn tokenize(source: &str) -> Result<Vec<Token>, String> {
    let bytes = source.as_bytes();
    let mut result = Vec::new();
    let mut at = 0;
    let mut space = false;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte.is_ascii_whitespace() {
            space = true;
            at += 1;
            continue;
        }
        let start = at;
        if byte == b'\'' || byte == b'"' {
            at = literal_end(bytes, at)?;
        } else if byte.is_ascii_alphabetic() || byte == b'_' {
            at += 1;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                at += 1;
            }
            // Preserve wide/UTF literal prefixes as part of the literal token.
            if matches!(&source[start..at], "L" | "u" | "U" | "u8")
                && matches!(bytes.get(at), Some(b'\'' | b'"'))
            {
                at = literal_end(bytes, at)?;
            }
        } else if byte.is_ascii_digit()
            || byte == b'.' && bytes.get(at + 1).is_some_and(u8::is_ascii_digit)
        {
            at += 1;
            while at < bytes.len() {
                if bytes[at].is_ascii_alphanumeric()
                    || matches!(bytes[at], b'_' | b'.')
                    || matches!(bytes[at], b'+' | b'-')
                        && matches!(bytes[at - 1], b'e' | b'E' | b'p' | b'P')
                {
                    at += 1;
                } else {
                    break;
                }
            }
        } else if byte.is_ascii_punctuation() {
            let tail = &source[at..];
            let punctuation = [
                "<<=", ">>=", "...", "##", "->", "++", "--", "<<", ">>", "<=", ">=", "==", "!=",
                "&&", "||", "*=", "/=", "%=", "+=", "-=", "&=", "^=", "|=",
            ]
            .iter()
            .find(|p| tail.starts_with(**p));
            at += punctuation.map_or(1, |p| p.len());
        } else {
            return Err(format!(
                "unsupported character in preprocessing token at byte {at}"
            ));
        }
        result.push(Token::new(&source[start..at], space));
        space = false;
        if result.len() > MAX_TOKENS {
            return Err("preprocessor token limit exceeded".into());
        }
    }
    Ok(result)
}

fn macro_arguments(tokens: &[Token], open: usize) -> Result<(Vec<Vec<Token>>, usize), String> {
    let mut nesting = 0usize;
    let mut arguments = vec![Vec::new()];
    for (index, token) in tokens.iter().enumerate().skip(open + 1) {
        match token.text.as_str() {
            "(" => {
                nesting += 1;
            }
            ")" if nesting == 0 => return Ok((arguments, index)),
            ")" => {
                nesting -= 1;
            }
            "," if nesting == 0 => {
                arguments.push(Vec::new());
                continue;
            }
            _ => {}
        }
        arguments.last_mut().unwrap().push(token.clone());
    }
    Err("unterminated function macro invocation".into())
}

fn stringify(tokens: &[Token]) -> String {
    let mut value = String::new();
    for (index, token) in tokens.iter().enumerate() {
        if index != 0 && token.space {
            value.push(' ');
        }
        value.push_str(&token.text);
    }
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn paste(tokens: Vec<Token>) -> Result<Vec<Token>, String> {
    let mut result: Vec<Token> = Vec::new();
    let mut input = tokens.into_iter();
    while let Some(token) = input.next() {
        if token.text != "##" {
            result.push(token);
            continue;
        }
        let left = result.pop().ok_or("missing left operand of ##")?;
        let right = input.next().ok_or("missing right operand of ##")?;
        let text = format!("{}{}", left.text, right.text);
        if !text.is_empty() {
            let check = tokenize(&text)?;
            if check.len() != 1 || check[0].text != text {
                return Err(format!(
                    "token paste '{text}' does not form one preprocessing token"
                ));
            }
        }
        let hidden = left.hidden.intersection(&right.hidden).cloned().collect();
        result.push(Token {
            text,
            space: left.space,
            hidden,
        });
    }
    result.retain(|t| !t.text.is_empty());
    Ok(result)
}

fn include_name(tokens: &[Token]) -> Result<String, String> {
    if tokens.len() == 1 && tokens[0].text.starts_with('"') && tokens[0].text.ends_with('"') {
        return Ok(tokens[0].text[1..tokens[0].text.len() - 1].into());
    }
    if tokens.len() >= 3 && tokens[0].text == "<" && tokens.last().unwrap().text == ">" {
        return Ok(tokens[1..tokens.len() - 1]
            .iter()
            .map(|t| t.text.as_str())
            .collect());
    }
    Err("#include requires one quoted or angle-bracket header name".into())
}

#[derive(Clone, Copy)]
struct Integer {
    bits: u64,
    unsigned: bool,
}

impl Integer {
    fn boolean(value: bool) -> Self {
        Self {
            bits: u64::from(value),
            unsigned: false,
        }
    }
}

struct Expression<'a> {
    tokens: &'a [Token],
    at: usize,
    depth: usize,
}

impl Expression<'_> {
    fn take(&mut self, text: &str) -> bool {
        if self.tokens.get(self.at).is_some_and(|t| t.text == text) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn conditional(&mut self, evaluate: bool) -> Result<Integer, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("#if expression nesting limit exceeded".into());
        }
        let condition = self.binary(1, evaluate)?;
        let result = if self.take("?") {
            let yes = self.conditional(evaluate && condition.bits != 0)?;
            if !self.take(":") {
                return Err("expected ':' in #if conditional".into());
            }
            let no = self.conditional(evaluate && condition.bits == 0)?;
            Integer {
                bits: if condition.bits != 0 {
                    yes.bits
                } else {
                    no.bits
                },
                unsigned: yes.unsigned || no.unsigned,
            }
        } else {
            condition
        };
        self.depth -= 1;
        Ok(result)
    }

    fn binary(&mut self, minimum: u8, evaluate: bool) -> Result<Integer, String> {
        let mut left = self.unary(evaluate)?;
        loop {
            let Some(operator) = self.tokens.get(self.at).map(|t| t.text.as_str()) else {
                break;
            };
            let precedence = match operator {
                "||" => 1,
                "&&" => 2,
                "|" => 3,
                "^" => 4,
                "&" => 5,
                "==" | "!=" => 6,
                "<" | "<=" | ">" | ">=" => 7,
                "<<" | ">>" => 8,
                "+" | "-" => 9,
                "*" | "/" | "%" => 10,
                _ => 0,
            };
            if precedence < minimum {
                break;
            }
            self.at += 1;
            let evaluate_right = evaluate
                && match operator {
                    "&&" => left.bits != 0,
                    "||" => left.bits == 0,
                    _ => true,
                };
            let right = self.binary(precedence + 1, evaluate_right)?;
            left = apply_binary(operator, left, right, evaluate)?;
        }
        Ok(left)
    }

    fn unary(&mut self, evaluate: bool) -> Result<Integer, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("#if expression nesting limit exceeded".into());
        }
        let token = self
            .tokens
            .get(self.at)
            .ok_or("expected expression in #if")?
            .text
            .as_str();
        self.at += 1;
        let result = match token {
            "+" | "-" | "!" | "~" => {
                let value = self.unary(evaluate)?;
                match token {
                    "+" => value,
                    "!" => Integer::boolean(value.bits == 0),
                    "~" => Integer {
                        bits: !value.bits,
                        ..value
                    },
                    "-" if !evaluate || value.unsigned => Integer {
                        bits: value.bits.wrapping_neg(),
                        ..value
                    },
                    "-" => Integer {
                        bits: (value.bits as i64)
                            .checked_neg()
                            .ok_or("signed overflow in #if negation")?
                            as u64,
                        ..value
                    },
                    _ => unreachable!(),
                }
            }
            "(" => {
                let value = self.conditional(evaluate)?;
                if !self.take(")") {
                    return Err("expected ')' in #if".into());
                }
                value
            }
            _ => integer(token)?,
        };
        self.depth -= 1;
        Ok(result)
    }
}

fn apply_binary(
    operator: &str,
    left: Integer,
    right: Integer,
    evaluate: bool,
) -> Result<Integer, String> {
    let unsigned = left.unsigned || right.unsigned;
    if matches!(operator, "&&" | "||") {
        return Ok(Integer::boolean(if operator == "&&" {
            left.bits != 0 && right.bits != 0
        } else {
            left.bits != 0 || right.bits != 0
        }));
    }
    if matches!(operator, "==" | "!=" | "<" | "<=" | ">" | ">=") {
        let order = if unsigned {
            left.bits.cmp(&right.bits)
        } else {
            (left.bits as i64).cmp(&(right.bits as i64))
        };
        return Ok(Integer::boolean(match operator {
            "==" => order.is_eq(),
            "!=" => !order.is_eq(),
            "<" => order.is_lt(),
            "<=" => !order.is_gt(),
            ">" => order.is_gt(),
            ">=" => !order.is_lt(),
            _ => unreachable!(),
        }));
    }
    let result_unsigned = if matches!(operator, "<<" | ">>") {
        left.unsigned
    } else {
        unsigned
    };
    if !evaluate {
        return Ok(Integer {
            bits: 0,
            unsigned: result_unsigned,
        });
    }
    let (a, b) = (left.bits, right.bits);
    let bits = match operator {
        "|" => a | b,
        "^" => a ^ b,
        "&" => a & b,
        "<<" | ">>" => {
            if b >= 64 {
                return Err("#if shift count must be in 0..63".into());
            }
            if operator == "<<" {
                a << b
            } else if left.unsigned {
                a >> b
            } else {
                ((a as i64) >> b) as u64
            }
        }
        "+" | "-" | "*" if unsigned => match operator {
            "+" => a.wrapping_add(b),
            "-" => a.wrapping_sub(b),
            _ => a.wrapping_mul(b),
        },
        "+" | "-" | "*" => {
            let (a, b) = (a as i64, b as i64);
            match operator {
                "+" => a.checked_add(b),
                "-" => a.checked_sub(b),
                _ => a.checked_mul(b),
            }
            .ok_or("signed overflow in #if arithmetic")? as u64
        }
        "/" | "%" => {
            if b == 0 {
                return Err("division by zero in #if".into());
            }
            if unsigned {
                if operator == "/" {
                    a / b
                } else {
                    a % b
                }
            } else {
                let (a, b) = (a as i64, b as i64);
                if operator == "/" {
                    a.checked_div(b)
                } else {
                    a.checked_rem(b)
                }
                .ok_or("signed overflow in #if division")? as u64
            }
        }
        _ => return Err(format!("unsupported #if operator '{operator}'")),
    };
    Ok(Integer {
        bits,
        unsigned: result_unsigned,
    })
}

fn integer(text: &str) -> Result<Integer, String> {
    if let Some(quote) = text.find('\'') {
        if !matches!(&text[..quote], "" | "L" | "u" | "U") || !text.ends_with('\'') {
            return Err(format!("invalid #if character constant '{text}'"));
        }
        let body = &text[quote + 1..text.len() - 1];
        let value = if let Some(escape) = body.strip_prefix('\\') {
            match escape {
                "a" => 7,
                "b" => 8,
                "f" => 12,
                "n" => 10,
                "r" => 13,
                "t" => 9,
                "v" => 11,
                "\\" => 92,
                "'" => 39,
                "\"" => 34,
                "?" => 63,
                _ if escape.starts_with('x') => u64::from_str_radix(&escape[1..], 16)
                    .map_err(|_| "invalid hexadecimal character escape")?,
                _ if escape.len() <= 3
                    && escape.bytes().all(|b| matches!(b, b'0'..=b'7'))
                    && !escape.is_empty() =>
                {
                    u64::from_str_radix(escape, 8).map_err(|_| "invalid octal character escape")?
                }
                _ => return Err("unsupported #if character escape".into()),
            }
        } else if body.len() == 1 && body.is_ascii() {
            body.as_bytes()[0] as u64
        } else {
            return Err("multi-character/non-ASCII #if character constants are unsupported".into());
        };
        return Ok(Integer {
            bits: value,
            unsigned: false,
        });
    }
    let end = text.trim_end_matches(['u', 'U', 'l', 'L']).len();
    let suffix = text[end..].to_ascii_lowercase();
    if !matches!(
        suffix.as_str(),
        "" | "u" | "l" | "ul" | "lu" | "ll" | "ull" | "llu"
    ) {
        return Err(format!("invalid integer suffix in #if: '{text}'"));
    }
    let digits = &text[..end];
    let (radix, digits) = if let Some(hex) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        (16, hex)
    } else if digits.len() > 1 && digits.starts_with('0') {
        (8, &digits[1..])
    } else {
        (10, digits)
    };
    let bits = u64::from_str_radix(digits, radix)
        .map_err(|_| format!("invalid integer in #if: '{text}'"))?;
    Ok(Integer {
        bits,
        unsigned: suffix.contains('u') || bits > i64::MAX as u64,
    })
}

fn header(name: &str) -> Option<&'static str> {
    match name {
        "stdint.h" | "ctypes.h" => Some(STDINT),
        "stdbool.h" => Some(STDBOOL),
        "stddef.h" => Some(STDDEF),
        "assert.h" => Some(ASSERT),
        "eightbit_contracts.h" => Some(include_str!("../../include/eightbit_contracts.h")),
        "cc8b.h" => Some(include_str!("../../include/cc8b.h")),
        "cc8b_hw.h" => Some(include_str!("../../include/cc8b_hw.h")),
        "cc8b_hw_audio.h" => Some(include_str!("../../include/cc8b_hw_audio.h")),
        "cc8b_hw_display.h" => Some(include_str!("../../include/cc8b_hw_display.h")),
        "cc8b_hw_output.h" => Some(include_str!("../../include/cc8b_hw_output.h")),
        "cc8b_video.h" => Some(include_str!("../../include/cc8b_video.h")),
        "limits.h" => Some(LIMITS),
        _ => None,
    }
}

const STDINT: &str = r#"
#ifndef __EIGHTBIT_STDINT_H
#define __EIGHTBIT_STDINT_H
typedef signed char int8_t;
typedef unsigned char uint8_t;
typedef signed short int16_t;
typedef unsigned short uint16_t;
typedef signed long int32_t;
typedef unsigned long uint32_t;
typedef signed long long int64_t;
typedef unsigned long long uint64_t;
typedef int8_t int_least8_t;
typedef uint8_t uint_least8_t;
typedef int16_t int_least16_t;
typedef uint16_t uint_least16_t;
typedef int32_t int_least32_t;
typedef uint32_t uint_least32_t;
typedef int64_t int_least64_t;
typedef uint64_t uint_least64_t;
typedef int8_t int_fast8_t;
typedef uint8_t uint_fast8_t;
typedef int16_t int_fast16_t;
typedef uint16_t uint_fast16_t;
typedef int32_t int_fast32_t;
typedef uint32_t uint_fast32_t;
typedef int64_t int_fast64_t;
typedef uint64_t uint_fast64_t;
typedef int16_t intptr_t;
typedef uint16_t uintptr_t;
typedef int64_t intmax_t;
typedef uint64_t uintmax_t;
#define INT8_MIN (-127 - 1)
#define INT8_MAX 127
#define UINT8_MAX 255U
#define INT16_MIN (-32767 - 1)
#define INT16_MAX 32767
#define UINT16_MAX 65535U
#define INT32_MIN (-2147483647L - 1)
#define INT32_MAX 2147483647L
#define UINT32_MAX 4294967295UL
#define INT64_MIN (-9223372036854775807LL - 1)
#define INT64_MAX 9223372036854775807LL
#define UINT64_MAX 18446744073709551615ULL
#define INT_LEAST8_MIN INT8_MIN
#define INT_LEAST8_MAX INT8_MAX
#define UINT_LEAST8_MAX UINT8_MAX
#define INT_LEAST16_MIN INT16_MIN
#define INT_LEAST16_MAX INT16_MAX
#define UINT_LEAST16_MAX UINT16_MAX
#define INT_LEAST32_MIN INT32_MIN
#define INT_LEAST32_MAX INT32_MAX
#define UINT_LEAST32_MAX UINT32_MAX
#define INT_LEAST64_MIN INT64_MIN
#define INT_LEAST64_MAX INT64_MAX
#define UINT_LEAST64_MAX UINT64_MAX
#define INT_FAST8_MIN INT8_MIN
#define INT_FAST8_MAX INT8_MAX
#define UINT_FAST8_MAX UINT8_MAX
#define INT_FAST16_MIN INT16_MIN
#define INT_FAST16_MAX INT16_MAX
#define UINT_FAST16_MAX UINT16_MAX
#define INT_FAST32_MIN INT32_MIN
#define INT_FAST32_MAX INT32_MAX
#define UINT_FAST32_MAX UINT32_MAX
#define INT_FAST64_MIN INT64_MIN
#define INT_FAST64_MAX INT64_MAX
#define UINT_FAST64_MAX UINT64_MAX
#define INTPTR_MIN INT16_MIN
#define INTPTR_MAX INT16_MAX
#define UINTPTR_MAX UINT16_MAX
#define INTMAX_MIN INT64_MIN
#define INTMAX_MAX INT64_MAX
#define UINTMAX_MAX UINT64_MAX
#define PTRDIFF_MIN INT16_MIN
#define PTRDIFF_MAX INT16_MAX
#define SIZE_MAX UINT16_MAX
#define SIG_ATOMIC_MIN INT16_MIN
#define SIG_ATOMIC_MAX INT16_MAX
#define WCHAR_MIN INT16_MIN
#define WCHAR_MAX INT16_MAX
#define INT8_C(value) value
#define UINT8_C(value) value
#define INT16_C(value) value
#define UINT16_C(value) value ## U
#define INT32_C(value) value ## L
#define UINT32_C(value) value ## UL
#define INT64_C(value) value ## LL
#define UINT64_C(value) value ## ULL
#define INTMAX_C(value) value ## LL
#define UINTMAX_C(value) value ## ULL
#endif
"#;

const STDBOOL: &str = r#"
#ifndef __EIGHTBIT_STDBOOL_H
#define __EIGHTBIT_STDBOOL_H
#define bool _Bool
#define true 1
#define false 0
#define __bool_true_false_are_defined 1
#endif
"#;

const LIMITS: &str = r#"
#ifndef __EIGHTBIT_LIMITS_H
#define __EIGHTBIT_LIMITS_H
#define CHAR_BIT 8
#define SCHAR_MIN (-127 - 1)
#define SCHAR_MAX 127
#define UCHAR_MAX 255U
#define CHAR_MIN SCHAR_MIN
#define CHAR_MAX SCHAR_MAX
#define SHRT_MIN (-32767 - 1)
#define SHRT_MAX 32767
#define USHRT_MAX 65535U
#define INT_MIN SHRT_MIN
#define INT_MAX SHRT_MAX
#define UINT_MAX USHRT_MAX
#define LONG_MIN (-2147483647L - 1)
#define LONG_MAX 2147483647L
#define ULONG_MAX 4294967295UL
#define LLONG_MIN (-9223372036854775807LL - 1)
#define LLONG_MAX 9223372036854775807LL
#define ULLONG_MAX 18446744073709551615ULL
#define MB_LEN_MAX 1
#endif
"#;

const STDDEF: &str = r#"
#ifndef __EIGHTBIT_STDDEF_H
#define __EIGHTBIT_STDDEF_H
typedef unsigned int size_t;
typedef signed int ptrdiff_t;
typedef signed int wchar_t;
#define NULL ((void *)0)
#define offsetof(type, member) ((size_t)&(((type *)0)->member))
#endif
"#;

// Unlike the typedef headers, assert.h deliberately re-evaluates NDEBUG on
// every inclusion, as required when a translation unit changes that macro.
const ASSERT: &str = r#"
#undef assert
#ifdef NDEBUG
#define assert(condition) ((void)0)
#else
#ifndef __EIGHTBIT_ASSERT_DECLARED
#define __EIGHTBIT_ASSERT_DECLARED
void __eightbit_assert_fail(void);
#endif
#define assert(condition) ((condition) ? (void)0 : __eightbit_assert_fail())
#endif
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn run(source: &str) -> String {
        preprocess(source, &[]).unwrap()
    }

    fn words(source: &str) -> String {
        run(source).split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn object_macros_expand_recursively_and_undef_takes_effect_in_order() {
        assert_eq!(
            words("#define A B\n#define B 17\nA A\n#undef B\nA\n#define B 20\nA"),
            "17 17 B 20"
        );
    }

    #[test]
    fn function_macro_arguments_expand_before_substitution_and_rescan() {
        assert_eq!(
            words("#define ADD(a,b) ((a)+(b))\n#define ONE 1\nADD(ONE, ADD(2,3))"),
            "( ( 1 ) + ( ( ( 2 ) + ( 3 ) ) ) )"
        );
        assert_eq!(
            words("#define ID(a) a\n#define NAME ID\nNAME(ID(17))"),
            "17"
        );
    }

    #[test]
    fn recursive_macros_stop_without_suppressing_other_invocations() {
        assert_eq!(words("#define A B\n#define B A\nA B A"), "A B A");
        assert_eq!(
            words("#define F(x) F(x) + x\nF(F(1)) F(2)"),
            "F ( F ( 1 ) + 1 ) + F ( 1 ) + 1 F ( 2 ) + 2"
        );
    }

    #[test]
    fn invocation_can_span_lines_and_contains_parenthesized_commas() {
        assert_eq!(words("#define F(a,b) a b\nF(\n(1,2),\n3)"), "( 1 , 2 ) 3");
    }

    #[test]
    fn whitespace_between_name_and_parenthesis_defines_an_object_macro() {
        assert_eq!(words("#define F (x)\n#define G/**/(y)\nF G"), "( x ) ( y )");
    }

    #[test]
    fn multiline_definitions_and_spliced_identifiers_follow_translation_order() {
        assert_eq!(words("#define LONG(a) a + \\\n 2\nLO\\\nNG(1)"), "1 + 2");
        assert_eq!(words("#define A 1\r\n#define B A + \\\r\n 2\r\nB"), "1 + 2");
        assert_eq!(words("// comment \\\n#define HIDDEN 1\nHIDDEN"), "HIDDEN");
    }

    #[test]
    fn comments_are_whitespace_but_literals_remain_exact() {
        let result = run(r#"
#define VALUE 23
one/**/two /* a
multiline comment */ VALUE
"VALUE // /* \"" '\'' '/' "é"
"#);
        assert!(result.contains("one two 23"));
        assert!(result.contains(r#""VALUE // /* \"" '\'' '/' "é""#));
    }

    #[test]
    fn stringification_uses_unexpanded_arguments_and_normalizes_whitespace() {
        let result = run(r#"
#define NAME 23
#define STR(x) #x
#define EXPAND_STR(x) STR(x)
STR(NAME) EXPAND_STR(NAME) STR( a +  b ) STR(a+b) STR("a\n")
"#);
        let tokens = tokenize(&result).unwrap();
        assert_eq!(
            tokens.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            vec![
                r#""NAME""#,
                r#""23""#,
                r#""a + b""#,
                r#""a+b""#,
                r#""\"a\\n\"""#
            ]
        );
    }

    #[test]
    fn empty_macros_keep_whitespace_for_later_stringification() {
        assert_eq!(words("#define EMPTY\n#define STR(x) #x\n#define EXPAND_STR(x) STR(x)\nEXPAND_STR(a EMPTY+b)"), "\"a +b\"");
    }

    #[test]
    fn redefinition_compares_token_boundaries_but_ignores_leading_space() {
        assert_eq!(words("#define A 1\n#define A    1\nA"), "1");
        assert!(preprocess("#define A a+b\n#define A a + b", &[])
            .unwrap_err()
            .contains("conflicting redefinition"));
    }

    #[test]
    fn token_pasting_handles_raw_arguments_empty_arguments_and_rescan() {
        assert_eq!(words("#define CAT(a,b) a ## b\n#define AB 19\n#define A ignored\nCAT(A,B) CAT(,x) CAT(x,) CAT(,)"), "19 x x");
        assert_eq!(words("#define CAT3(a,b,c) a ## b ## c\nCAT3(a,,b)"), "ab");
        assert!(preprocess("#define CAT(a,b) a ## b\nCAT(+,*)", &[])
            .unwrap_err()
            .contains("does not form one"));
    }

    #[test]
    fn variadic_macros_keep_nested_commas_and_empty_tails() {
        assert_eq!(
            words("#define CALL(f,...) f(__VA_ARGS__)\nCALL(g,1,(2,3),4) CALL(g)"),
            "g ( 1 , ( 2 , 3 ) , 4 ) g ( )"
        );
        assert_eq!(
            words("#define STR(...) #__VA_ARGS__\nSTR(1, 2) STR()"),
            "\"1, 2\" \"\""
        );
    }

    #[test]
    fn conditional_directives_track_nested_branches() {
        assert_eq!(words("#define A 1\n#if A\nyes\n#if 0\nno\n#else\nnested\n#endif\n#elif 1\nno\n#else\nno\n#endif\n#ifndef B\nmissing\n#endif"), "yes nested missing");
        assert_eq!(words("#if 0\n#include <not-real.h>\n#error hidden\n#if 1/0\nno\n#endif\n#elif 2\nyes\n#elif 1/0\nno\n#endif"), "yes");
    }

    #[test]
    fn defined_does_not_expand_its_operand_and_unknown_identifiers_are_zero() {
        assert_eq!(words("#define ALIAS UNKNOWN\n#if defined(ALIAS) && defined ALIAS && !defined(UNKNOWN) && UNKNOWN == 0\nyes\n#endif"), "yes");
    }

    #[test]
    fn if_expression_precedence_integer_bases_and_character_escapes() {
        assert_eq!(
            words(
                r#"
#if 1 + 2 * 3 == 7 && (010 + 0x10 == 24) && (8 >> 1 == 4) && ((1 << 5) | 3) == 35
arithmetic
#endif
#if '\n' == 10 && '\x41' == 'A' && '\101' == 65 && '\'' == 39 && '\\' == 92
characters
#endif
#if ~0 == -1 && (7 & 3) == 3 && (7 ^ 3) == 4 && 7 % 3 == 1 && 7 / 3 == 2
bits
#endif
"#
            ),
            "arithmetic characters bits"
        );
    }

    #[test]
    fn if_expression_short_circuit_and_conditional_avoid_unevaluated_faults() {
        assert_eq!(words("#if 1 || 1/0\na\n#endif\n#if 0 && (1 << 99)\nno\n#endif\n#if 1 ? 7 : 1/0\nb\n#endif\n#if 0 ? 1/0 : 1 ? 2 : 3\nc\n#endif"), "a b c");
        assert!(preprocess("#if 1/0\n#endif", &[])
            .unwrap_err()
            .contains("division by zero"));
        assert!(preprocess("#if 1 << -1\n#endif", &[])
            .unwrap_err()
            .contains("shift count"));
    }

    #[test]
    fn if_expression_obeys_signed_unsigned_common_types() {
        assert_eq!(words("#if -1 < 1\nsigned\n#endif\n#if -1 < 1U\nno\n#else\nunsigned\n#endif\n#if (1 ? -1 : 0U) < 0\nno\n#else\nconditional\n#endif\n#if 18446744073709551615ULL + 1U == 0\nwrap\n#endif"), "signed unsigned conditional wrap");
    }

    #[test]
    fn supplied_defines_select_profiles_and_empty_macros_stay_empty() {
        let result = preprocess(
            "#if MODE == 2\nATTR int selected;\n#endif",
            &[("MODE".into(), "2".into()), ("ATTR".into(), "".into())],
        )
        .unwrap();
        assert_eq!(result.trim(), "int selected ;");
    }

    #[test]
    fn native_headers_define_sizes_constants_and_header_guards() {
        let result = run("#include <stdint.h>\n#include \"ctypes.h\"\n#include <stddef.h>\n#include <stdbool.h>\nuint32_t x = UINT32_C(0x12345678); size_t n = SIZE_MAX; bool b = true; void *p = NULL;");
        assert_eq!(
            result.matches("typedef unsigned long uint32_t ;").count(),
            1
        );
        assert!(result.contains("typedef unsigned int size_t ;"));
        assert!(result.contains("uint32_t x = 0x12345678UL ;"));
        assert!(result.contains("size_t n = 65535U ; _Bool b = 1 ;"));
        assert!(result.contains("void * p = ( ( void * ) 0 ) ;"));
    }

    #[test]
    fn header_names_can_be_macro_expanded() {
        let result = run("#define HEADER <stdint.h>\n#include HEADER\nUINT16_MAX");
        assert!(result.trim_end().ends_with("65535U"));
    }

    #[test]
    fn target_limits_match_the_eight_bit_char_and_sixteen_bit_int_abi() {
        let result = run("#include <stdint.h>\n#include <limits.h>\n#if CHAR_BIT == 8 && INT_MAX == 32767 && UINT_MAX == 65535 && LONG_MAX == 2147483647L && SIZE_MAX == UINT16_MAX && INT_FAST8_MIN == -128 && UINT_LEAST32_MAX == 4294967295UL\nabi_ok\n#else\n#error wrong native ABI\n#endif");
        assert!(result.trim_end().ends_with("abi_ok"));
    }

    #[test]
    fn assert_reinclusion_rechecks_ndebug_and_release_does_not_expand_argument() {
        let result = run("#define NDEBUG 1\n#include <assert.h>\nassert(side_effect());\n#undef NDEBUG\n#include <assert.h>\nassert(condition);");
        assert!(!result.contains("side_effect"));
        assert!(result.contains("( ( void ) 0 ) ;"));
        assert!(result.contains("( ( condition ) ? ( void ) 0 : __eightbit_assert_fail ( ) ) ;"));
    }

    #[test]
    fn annotation_conversion_preserves_literals_and_ordinary_comments() {
        let result = run("#include <assert.h>\n#define LIMIT 8\n\
            const char *text = \"/*@ prove(0); @*/\";\n\
            /* ordinary assume(0); */\n\
            /*@ assume(x < LIMIT); assert(x != ';'); prove('a' == 'a'); @*/");
        assert!(result.contains("\"/*@ prove(0); @*/\""));
        assert!(!result.contains("ordinary"));
        assert!(result.contains("__eightbit_assume ( x < 8 ) ;"));
        assert!(result.contains("__eightbit_assert ( x != ';' ) ;"));
        assert!(result.contains("__eightbit_prove ( 'a' == 'a' ) ;"));
        assert_eq!(result.matches("__eightbit_annotation_begin").count(), 1);
        assert_eq!(result.matches("__eightbit_annotation_end").count(), 1);
    }

    #[test]
    fn inactive_annotations_do_not_emit_code_or_change_definitions() {
        let result = run("#define VALUE 7\n#if 0\n\
            /*@ prove(0); @*/\n/*@ malformed */\n#endif\n\
            /*@ assume(VALUE == 7);\n #define VALUE 9\n @*/\nVALUE");
        assert!(!result.contains("__eightbit_prove"));
        assert!(!result.contains("invalid_annotation"));
        // An apparent directive inside an annotation is ordinary invalid
        // annotation text, never a way to alter preprocessing state.
        assert!(result.contains("# define 7 9"));
        assert_eq!(result.split_whitespace().last(), Some("7"));
    }

    #[test]
    fn marked_multiline_comments_preserve_following_diagnostic_lines() {
        let error =
            preprocess("/*@ assume(1);\n prove(1); @*/\n#include <missing.h>", &[]).unwrap_err();
        assert!(error.starts_with("<input>:3:"), "{error}");
    }

    #[test]
    fn unknown_headers_and_directives_fail_explicitly() {
        assert!(preprocess("#include <stdio.h>", &[])
            .unwrap_err()
            .contains("unsupported include 'stdio.h'"));
        assert!(preprocess("#pragma something", &[])
            .unwrap_err()
            .contains("unsupported preprocessing directive #pragma"));
        assert!(preprocess("#error build refused", &[])
            .unwrap_err()
            .contains("#error build refused"));
    }

    #[test]
    fn malformed_conditionals_and_macros_are_diagnostics() {
        for source in [
            "#else",
            "#endif",
            "#if 1",
            "#if 0\n#else\n#else\n#endif",
            "#if 0\n#else\n#elif 1\n#endif",
            "#if defined()\n#endif",
            "#define F(a,a) a",
            "#define F(a) # no",
            "#define F(a) ## a",
            "#define F(a) a ##",
            "#define F(a) a\nF(1,2)",
            "#define F(a) a\nF(1",
            "/* unterminated",
            "\"unterminated",
            "#define A 1\n#define A 2",
        ] {
            assert!(
                preprocess(source, &[]).is_err(),
                "unexpectedly accepted {source:?}"
            );
        }
    }

    #[test]
    fn diagnostics_keep_physical_line_after_continuations() {
        let error = preprocess("#define A \\\n1\n#include <missing.h>", &[]).unwrap_err();
        assert!(error.starts_with("<input>:3:"), "{error}");
    }

    #[test]
    fn expansion_budget_bounds_exponential_macros() {
        let mut source = String::from("#define A0 token\n");
        for n in 1..=20 {
            source.push_str(&format!("#define A{n} A{} A{}\n", n - 1, n - 1));
        }
        source.push_str("A20\n");
        assert!(preprocess(&source, &[]).unwrap_err().contains("budget"));
    }
}
