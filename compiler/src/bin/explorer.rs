//! A small, local compiler workbench. It invokes this crate directly: source
//! never becomes a shell command, and generated programs are not executed.
use eightbit_c::{c99, compile_with_options, lexer, mos6502, z80, CompileOptions, Diagnostic};
use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::io::{self, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::ExitCode;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "explorer/comparison.rs"]
mod comparison;

const MAX_HEADER: usize = 16 * 1024;
const MAX_SOURCE: usize = 64 * 1024;
const MAX_TOKENS: usize = 8192;
const MAX_NESTING: usize = 128;
const HTML: &str = include_str!("../../explorer/index.html");
const CSS: &str = include_str!("../../explorer/style.css");
const JS: &str = include_str!("../../explorer/app.js");
const EXAMPLES: &[(&str, &str, &str)] = &[
    (
        "byte",
        "Byte arithmetic",
        include_str!("../../examples/byte_kernels.c"),
    ),
    (
        "effects",
        "Contract effects",
        include_str!("../../examples/contract_effects.c"),
    ),
    (
        "cfg",
        "Arithmetic inside branches",
        include_str!("../../examples/cfg_expressions.c"),
    ),
    (
        "loops",
        "Counted loops",
        include_str!("../../examples/loop_kernels.c"),
    ),
    (
        "carry",
        "Carry across branches",
        include_str!("../../examples/carry_kernels.c"),
    ),
    (
        "contracts",
        "Assumptions & proofs",
        include_str!("../../examples/contracts.c"),
    ),
    (
        "arrays",
        "Tables & voice state",
        include_str!("../../examples/array_kernels.c"),
    ),
    (
        "ranges",
        "Byte range narrowing",
        include_str!("../../examples/range_kernels.c"),
    ),
    (
        "control",
        "Branches & helpers",
        include_str!("../../examples/control_flow.c"),
    ),
    (
        "search",
        "Expression scheduling",
        include_str!("../../examples/search_kernels.c"),
    ),
];
const Z80_EXAMPLES: &[(&str, &str, &str)] = &[(
    "digits",
    "Checked division · Z80",
    include_str!("../../examples/z80_digits.c"),
)];
const HELP: &str = "eightbit-explorer: local C → NMOS 6502 or Z80 compiler workbench

Usage: eightbit-explorer [--port PORT]

  --port PORT  Loopback TCP port, 0..65535 (default 8765; 0 chooses a free port)
  -h, --help   Show this help

Open the printed URL in a browser. Ctrl+C stops the server.
The server binds only 127.0.0.1, embeds all assets, and invokes the compiler
library directly. It does not assemble or execute generated programs.
This is a local development tool, not a sandbox for untrusted network users.
";

#[derive(Debug)]
struct Request {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

struct Response {
    status: u16,
    content_type: &'static str,
    body: String,
}

impl Response {
    fn text(status: u16, content_type: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type,
            body: body.into(),
        }
    }

    fn error(status: u16, message: &str) -> Self {
        Self::text(
            status,
            "application/json; charset=utf-8",
            format!(
                "{{\"ok\":false,\"diagnostic\":{{\"message\":{}}}}}",
                json_string(message)
            ),
        )
    }

    fn send(&self, stream: &mut impl Write) -> io::Result<()> {
        let reason = match self.status {
            200 => "OK",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            408 => "Request Timeout",
            413 => "Content Too Large",
            415 => "Unsupported Media Type",
            422 => "Unprocessable Content",
            431 => "Request Header Fields Too Large",
            503 => "Service Unavailable",
            _ => "Internal Server Error",
        };
        write!(stream, "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'\r\n\r\n",
            self.status, reason, self.content_type, self.body.len())?;
        stream.write_all(self.body.as_bytes())
    }
}

/// Read one request with explicit framing. Connections are closed after one
/// response; transfer encoding and ambiguous duplicate headers are rejected.
fn read_request(reader: &mut impl Read) -> Result<Request, Response> {
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        if header.len() == MAX_HEADER {
            return Err(Response::error(431, "Request headers exceed 16 KiB."));
        }
        let mut byte = [0];
        reader.read_exact(&mut byte).map_err(|error| {
            Response::error(
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) {
                    408
                } else {
                    400
                },
                "Incomplete HTTP request headers.",
            )
        })?;
        header.push(byte[0]);
    }
    if !header.is_ascii() {
        return Err(Response::error(400, "HTTP headers must be ASCII."));
    }
    let header = std::str::from_utf8(&header).expect("ASCII header");
    let mut lines = header.split("\r\n");
    let words: Vec<_> = lines.next().unwrap_or("").split_whitespace().collect();
    if words.len() != 3
        || !matches!(words[2], "HTTP/1.0" | "HTTP/1.1")
        || !words[1].starts_with('/')
        || words[1].starts_with("//")
    {
        return Err(Response::error(
            400,
            "Expected an origin-form HTTP request.",
        ));
    }
    let mut request = Request {
        method: words[0].to_owned(),
        target: words[1].to_owned(),
        headers: BTreeMap::new(),
        body: Vec::new(),
    };
    for line in lines.take_while(|line| !line.is_empty()) {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| Response::error(400, "Malformed HTTP header."))?;
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(Response::error(400, "Invalid HTTP header name."));
        }
        if request
            .headers
            .insert(name.to_ascii_lowercase(), value.trim().to_owned())
            .is_some()
        {
            return Err(Response::error(
                400,
                "Duplicate HTTP headers are not supported.",
            ));
        }
    }
    if request.headers.contains_key("transfer-encoding") {
        return Err(Response::error(
            400,
            "Use Content-Length; chunked requests are not supported.",
        ));
    }
    let length = match request.headers.get("content-length") {
        Some(value) if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => value
            .parse::<usize>()
            .map_err(|_| Response::error(413, "Source exceeds 64 KiB."))?,
        Some(_) => return Err(Response::error(400, "Invalid Content-Length.")),
        None if request.method == "POST" => {
            return Err(Response::error(400, "POST needs Content-Length."))
        }
        None => 0,
    };
    if length > MAX_SOURCE {
        return Err(Response::error(
            413,
            "Source exceeds the explorer's 64 KiB limit.",
        ));
    }
    if request.method == "GET" && length != 0 {
        return Err(Response::error(400, "GET requests cannot have a body."));
    }
    request.body.resize(length, 0);
    reader
        .read_exact(&mut request.body)
        .map_err(|_| Response::error(400, "Incomplete request body."))?;
    Ok(request)
}

fn json_string(value: &str) -> String {
    let mut output = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            ch if ch < ' ' => {
                write!(output, "\\u{:04x}", ch as u32).unwrap();
            }
            ch => output.push(ch),
        }
    }
    output.push('"');
    output
}

fn decode_query(value: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    let mut input = value.bytes();
    while let Some(byte) = input.next() {
        bytes.push(match byte {
            b'+' => b' ',
            b'%' => {
                let high = input.next().and_then(|b| (b as char).to_digit(16));
                let low = input.next().and_then(|b| (b as char).to_digit(16));
                ((high.ok_or("Malformed query escape.")? << 4)
                    | low.ok_or("Malformed query escape.")?) as u8
            }
            _ => byte,
        });
    }
    String::from_utf8(bytes).map_err(|_| "Query must be UTF-8.".into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Mos6502,
    Z80,
}

impl Target {
    fn name(self) -> &'static str {
        match self {
            Self::Mos6502 => "6502",
            Self::Z80 => "z80",
        }
    }
}

struct Options {
    target: Target,
    optimize: bool,
    debug: bool,
    policy: mos6502::SelectionPolicy,
    roots: Option<Vec<String>>,
    baseline: bool,
    profile: bool,
    contracts: bool,
}

fn compile_options(query: &str) -> Result<Options, String> {
    let mut options = Options {
        target: Target::Mos6502,
        optimize: true,
        debug: false,
        policy: mos6502::SelectionPolicy::Best,
        roots: None,
        baseline: false,
        profile: true,
        contracts: false,
    };
    let mut seen = BTreeMap::new();
    for part in query.split('&').filter(|part| !part.is_empty()) {
        let (name, value) = part.split_once('=').ok_or("Options need name=value.")?;
        let name = decode_query(name)?;
        let value = decode_query(value)?;
        if seen.insert(name.clone(), ()).is_some() {
            return Err(format!("Duplicate option: {name}"));
        }
        let boolean = || match value.as_str() {
            "0" => Ok(false),
            "1" => Ok(true),
            _ => Err(format!("{name} must be 0 or 1.")),
        };
        match name.as_str() {
            "target" => {
                options.target = match value.to_ascii_lowercase().as_str() {
                    "6502" | "mos6502" => Target::Mos6502,
                    "z80" => Target::Z80,
                    _ => return Err("Target must be 6502 or z80.".into()),
                };
            }
            "opt" => options.optimize = boolean()?,
            "debug" => options.debug = boolean()?,
            "baseline" => options.baseline = boolean()?,
            "profile" => options.profile = boolean()?,
            "contracts" => options.contracts = boolean()?,
            "policy" => {
                options.policy = match value.as_str() {
                    "best" => mos6502::SelectionPolicy::Best,
                    "fastest" => mos6502::SelectionPolicy::Fastest,
                    "generic" => mos6502::SelectionPolicy::Generic,
                    _ if value.starts_with("candidate:") => mos6502::SelectionPolicy::Candidate(
                        value[10..]
                            .parse()
                            .map_err(|_| "Candidate needs a nonnegative integer.")?,
                    ),
                    _ => {
                        return Err("Policy must be best, fastest, generic, or candidate:N.".into())
                    }
                }
            }
            "entry" => {
                if !value.is_empty() {
                    let roots: Vec<_> = value.split(',').map(str::trim).collect();
                    if roots.len() > 32
                        || roots.iter().any(|root| {
                            root.is_empty()
                                || !root.bytes().enumerate().all(|(i, b)| {
                                    b == b'_'
                                        || b.is_ascii_alphabetic()
                                        || (i > 0 && b.is_ascii_digit())
                                })
                        })
                    {
                        return Err(
                            "Entry points must be comma-separated C function names (at most 32)."
                                .into(),
                        );
                    }
                    options.roots = Some(roots.into_iter().map(str::to_owned).collect());
                }
            }
            _ => return Err(format!("Unknown option: {name}")),
        }
    }
    if options.target == Target::Z80 && seen.contains_key("policy") {
        return Err("Instruction selection policies are only available for 6502.".into());
    }
    Ok(options)
}

/// These are workbench limits, not additions to the language contract. The
/// compiler remains responsible for all syntax, types, and optimization proofs.
fn preflight(source: &str) -> Result<(), Diagnostic> {
    let tokens = lexer::lex(source)?;
    let mut count = 0;
    check_tokens(&tokens, 0, &mut count)
}

fn check_tokens(
    tokens: &[lexer::Token],
    offset: usize,
    count: &mut usize,
) -> Result<(), Diagnostic> {
    let mut depth = 0usize;
    let mut unary = 0usize;
    for token in tokens {
        use lexer::TokenKind::*;
        let span = eightbit_c::Span {
            start: token.span.start + offset,
            end: token.span.end + offset,
        };
        *count += 1;
        if *count > MAX_TOKENS {
            return Err(Diagnostic::new(
                "Explorer limit: at most 8,192 tokens per compilation.",
                span,
            ));
        }
        if let Annotation(contents) = &token.kind {
            // Recognized contract comments have their own expression parser;
            // include their tokens and nesting in the same workbench limits.
            let annotation_offset = span.start + 3;
            let annotation = lexer::lex(contents).map_err(|mut error| {
                error.span.start += annotation_offset;
                error.span.end += annotation_offset;
                error
            })?;
            check_tokens(&annotation, annotation_offset, count)?;
        }
        match token.kind {
            LParen | LBrace | LBracket => depth += 1,
            RParen | RBrace | RBracket => depth = depth.saturating_sub(1),
            _ => {}
        }
        unary = if matches!(token.kind, Plus | Minus | Tilde | Bang | Amp | Star) {
            unary + 1
        } else {
            0
        };
        if depth > MAX_NESTING || unary > MAX_NESTING {
            return Err(Diagnostic::new(
                "Explorer limit: expression nesting exceeds 128 levels.",
                span,
            ));
        }
    }
    Ok(())
}

fn diagnostic_response(source: &str, diagnostic: Diagnostic) -> Response {
    let offset = diagnostic.span.start.min(source.len());
    let offset = (0..=offset)
        .rev()
        .find(|offset| source.is_char_boundary(*offset))
        .unwrap_or(0);
    let prefix = &source[..offset];
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    Response::text(422, "application/json; charset=utf-8", format!(
        "{{\"ok\":false,\"diagnostic\":{{\"message\":{},\"line\":{line},\"column\":{column},\"start\":{},\"end\":{}}}}}",
        json_string(&diagnostic.message), diagnostic.span.start, diagnostic.span.end))
}

fn optional_number(value: Option<impl ToString>) -> String {
    value.map_or_else(|| "null".into(), |n| n.to_string())
}

fn output_json(output: &mos6502::Output, guards: usize) -> String {
    let functions = output.functions.iter().map(|f| format!(
        "{{\"name\":{},\"bytes\":{},\"selected_bytes\":{},\"instructions\":{},\"cycles\":{},\"scratch\":{},\"arguments\":{},\"removed\":{},\"candidate\":{},\"candidates\":{},\"selection\":{}}}",
        json_string(&f.name), f.code_bytes, f.selected_code_bytes, f.instructions,
        optional_number(f.cycles),
        f.scratch_bytes, f.argument_bytes, f.assembly_instructions_removed,
        f.selected_candidate, f.selection_candidates, json_string(&f.selection_name)
    )).collect::<Vec<_>>().join(",");
    format!(
        "{{\"assembly\":{},\"functions\":[{}],\"data_bytes\":{},\"guards\":{guards}}}",
        json_string(&output.assembly),
        functions,
        output.data_bytes
    )
}

/// Z80 accepts the whole-program C dialect. Its expanded tokens include
/// contract predicates, macro replacements and the bundled target headers.
fn prepare_z80(source: &str) -> Result<String, String> {
    let expanded = c99::preprocess::preprocess(source, &[])?;
    let mut depth = 0usize;
    let mut unary = 0usize;
    for (index, token) in c99::preprocess::token_texts(&expanded)?.enumerate() {
        if index >= MAX_TOKENS {
            return Err("Explorer limit: at most 8,192 expanded tokens per compilation.".into());
        }
        match token.as_str() {
            "(" | "{" | "[" => depth += 1,
            ")" | "}" | "]" => depth = depth.saturating_sub(1),
            _ => {}
        }
        unary = match token.as_str() {
            "+" | "-" | "~" | "!" | "&" | "*" | "++" | "--" | "sizeof" => unary + 1,
            _ => 0,
        };
        if depth > MAX_NESTING || unary > MAX_NESTING {
            return Err("Explorer limit: expression nesting exceeds 128 levels.".into());
        }
    }
    Ok(expanded)
}

fn z80_output_json(
    source: &str,
    expanded: &str,
    options: &Options,
    optimize: bool,
) -> Result<String, String> {
    let program =
        c99::compile_preprocessed(expanded, options.roots.as_deref(), optimize, options.debug)?;
    // Preprocessing removes the profile comment. Read the original text for
    // both listings, then match names against each build's reachable functions.
    let profile = if optimize && options.profile {
        eightbit_c::profile::Profile::discover(source, "z80", &program)?
    } else {
        None
    };
    let profile_applied = profile.is_some();
    let mut passes = z80::backend::EmitOptions::for_optimization(optimize);
    passes.outline = profile_applied;
    let output = z80::backend::emit_with_profile(&program, passes, &profile.unwrap_or_default())?;
    // Keep the listing usable if a new instruction has no size model yet.
    let costs = output.function_costs();
    let mut functions = String::new();
    for f in &program.functions {
        if !functions.is_empty() {
            functions.push(',');
        }
        let arguments: usize = f
            .params
            .iter()
            .map(|&i| usize::from(f.locals[i].size))
            .sum();
        let cost = costs.as_ref().and_then(|map| map.get(&f.name));
        write!(
            functions,
            "{{\"name\":{},\"bytes\":{},\"frame_bytes\":{},\"arguments\":{arguments},\"instructions\":{},\"t_states\":{}}}",
            json_string(&f.name),
            optional_number(cost.map(|v| v.bytes)),
            output.frames[&f.name],
            optional_number(cost.map(|v| v.instructions)),
            optional_number(cost.and_then(|v| v.t_states))
        )
        .unwrap();
    }
    let guards = program
        .functions
        .iter()
        .flat_map(|f| &f.instructions)
        .filter(|inst| {
            matches!(
                inst,
                c99::ir::Inst::Guard { .. } | c99::ir::Inst::Trap { .. }
            )
        })
        .count();
    let data_bytes: usize = program.objects.iter().map(|obj| obj.data.len()).sum();
    Ok(format!(
        "{{\"assembly\":{},\"functions\":[{functions}],\"code_bytes\":{},\"data_bytes\":{data_bytes},\"ram_bytes\":{},\"guards\":{guards},\"profile_applied\":{profile_applied}}}",
        json_string(&output.assembly), optional_number(output.code_bytes()), output.ram_bytes
    ))
}

fn compile_response(source: &str, options: Options) -> Response {
    let started = Instant::now();
    let expanded;
    let input = match options.target {
        Target::Mos6502 => {
            if let Err(diagnostic) = preflight(source) {
                return diagnostic_response(source, diagnostic);
            }
            source
        }
        Target::Z80 => {
            expanded = match prepare_z80(source) {
                Ok(text) => text,
                Err(error) => return Response::error(422, &error),
            };
            &expanded
        }
    };
    let build = |input: &str, optimize| {
        if options.target == Target::Z80 {
            // Whole-program diagnostics refer to expanded C. Do not turn those
            // line numbers into misleading jumps in the original source.
            return z80_output_json(source, input, &options, optimize)
                .map_err(|error| Response::error(422, &format!("Z80 compilation: {error}")));
        }
        let program = compile_with_options(
            input,
            &CompileOptions {
                optimize,
                debug_contracts: options.debug,
                roots: options.roots.clone(),
            },
        )
        .map_err(|diagnostic| diagnostic_response(source, diagnostic))?;
        let guards = program
            .functions
            .iter()
            .filter_map(|f| f.cfg.as_ref())
            .flat_map(|body| &body.blocks)
            .flat_map(|block| &block.instructions)
            .filter(|inst| matches!(inst, eightbit_c::cfg::Inst::Assert { .. }))
            .count();
        mos6502::emit_program_with_selection(
            &program,
            optimize,
            if optimize {
                options.policy
            } else {
                mos6502::SelectionPolicy::Generic
            },
        )
        .map(|output| output_json(&output, guards))
        .map_err(|error| Response::error(422, &format!("6502 lowering: {error}")))
    };
    let output = match build(input, options.optimize) {
        Ok(output) => output,
        Err(response) => return response,
    };
    let baseline = if options.baseline && options.optimize {
        // Baseline failure should not hide a valid optimized result (for
        // example, an unoptimized function may exceed the scratch budget).
        match build(input, false) {
            Ok(output) => output,
            Err(response) => format!("{{\"error\":{}}}", json_string(&response.body)),
        }
    } else {
        "null".into()
    };
    // Never return a contract-free listing as the primary result. A failed
    // comparison (e.g. an unavailable candidate) leaves the real build intact.
    let contracts = if options.contracts {
        match comparison::Comparison::for_source(options.target, input) {
            Ok(Some(c)) => {
                let without = match build(&c.source, options.optimize) {
                    Ok(json) => json,
                    Err(error) => format!("{{\"error\":{}}}", json_string(&error.body)),
                };
                format!(
                    "{{\"assume\":{},\"prove\":{},\"assert\":{},\"without\":{without}}}",
                    c.assumptions, c.proofs, c.assertions
                )
            }
            Ok(None) => "null".into(),
            Err(message) => format!("{{\"error\":{}}}", json_string(&message)),
        }
    } else {
        "null".into()
    };
    Response::text(
        200,
        "application/json; charset=utf-8",
        format!(
            "{{\"ok\":true,\"target\":{},\"output\":{output},\"baseline\":{baseline},\"contracts\":{contracts},\"elapsed_ms\":{},\"version\":{}}}",
            json_string(options.target.name()),
            started.elapsed().as_millis(),
            json_string(env!("CARGO_PKG_VERSION"))
        ),
    )
}

fn route(request: Request, port: u16) -> Response {
    let mut valid_hosts = vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    if port == 80 {
        valid_hosts.extend(["127.0.0.1".into(), "localhost".into()]);
    }
    let Some(host) = request
        .headers
        .get("host")
        .filter(|host| valid_hosts.contains(host))
    else {
        return Response::error(403, "Use the printed localhost URL.");
    };
    if request
        .headers
        .get("origin")
        .is_some_and(|origin| origin != &format!("http://{host}"))
        || request
            .headers
            .get("sec-fetch-site")
            .is_some_and(|site| site == "cross-site")
    {
        return Response::error(403, "Cross-origin requests are not accepted.");
    }
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((&request.target, ""));
    match (request.method.as_str(), path) {
        ("GET", "/" | "/index.html") => Response::text(200, "text/html; charset=utf-8", HTML),
        ("GET", "/style.css") => Response::text(200, "text/css; charset=utf-8", CSS),
        ("GET", "/app.js") => Response::text(200, "text/javascript; charset=utf-8", JS),
        ("GET", "/api/examples") => {
            let examples = EXAMPLES
                .iter()
                .map(|example| (example, "null"))
                .chain(Z80_EXAMPLES.iter().map(|example| (example, "\"z80\"")))
                .map(|((id, name, source), target)| {
                    format!(
                        "{{\"id\":{},\"name\":{},\"source\":{},\"target\":{target}}}",
                        json_string(id),
                        json_string(name),
                        json_string(source)
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            Response::text(
                200,
                "application/json; charset=utf-8",
                format!("{{\"examples\":[{examples}]}}"),
            )
        }
        ("POST", "/api/compile") => {
            if !request.headers.get("content-type").is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/plain"))
            }) {
                return Response::error(415, "Send C source as text/plain; charset=utf-8.");
            }
            let source = match std::str::from_utf8(&request.body) {
                Ok(source) => source,
                Err(_) => return Response::error(400, "Source must be UTF-8."),
            };
            let options = match compile_options(query) {
                Ok(options) => options,
                Err(error) => return Response::error(400, &error),
            };
            match std::panic::catch_unwind(|| compile_response(source, options)) {
                Ok(response) => response,
                Err(_) => Response::error(500, "The compiler panicked. Source is preserved; please save it as a regression case."),
            }
        }
        (_, "/api/compile") => Response::error(405, "Compile with POST."),
        _ => Response::error(404, "No such explorer route."),
    }
}

fn serve(mut stream: TcpStream, port: u16) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let response = match read_request(&mut BufReader::new(&mut stream)) {
        Ok(request) => route(request, port),
        Err(response) => response,
    };
    let _ = response.send(&mut stream);
}

fn port_argument(args: impl Iterator<Item = String>) -> Result<Option<u16>, String> {
    let mut args = args;
    let mut port = 8765;
    let mut seen = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--port" if !seen => {
                let value = args
                    .next()
                    .ok_or("--port needs an integer from 0 through 65535")?;
                port = value
                    .parse()
                    .map_err(|_| "--port needs an integer from 0 through 65535")?;
                seen = true;
            }
            _ => return Err(format!("Unknown or repeated option: {arg}")),
        }
    }
    Ok(Some(port))
}

fn run(port: u16) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let port = listener.local_addr()?.port();
    // A fixed worker pool bounds memory and concurrency. No files are written
    // by requests; only the page's localStorage retains editor contents.
    let (sender, receiver) = mpsc::sync_channel::<TcpStream>(4);
    let receiver = Arc::new(Mutex::new(receiver));
    for worker in 0..4 {
        let receiver = Arc::clone(&receiver);
        std::thread::Builder::new()
            .name(format!("explorer-{worker}"))
            .stack_size(16 * 1024 * 1024)
            .spawn(move || loop {
                let connection = receiver.lock().expect("connection queue").recv();
                match connection {
                    Ok(stream) => serve(stream, port),
                    Err(_) => break,
                }
            })?;
    }
    println!("cc8b explorer → http://127.0.0.1:{port}");
    println!("NMOS 6502 / Z80 · local compilation only · Ctrl+C to stop");
    for stream in listener.incoming() {
        match stream {
            Ok(mut stream) => match sender.try_send(stream) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(returned)) => {
                    stream = returned;
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                    let _ = Response::error(503, "Compiler workers are busy. Try again shortly.")
                        .send(&mut stream);
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err(io::Error::other("compiler workers stopped"))
                }
            },
            Err(error) => eprintln!("Connection error: {error}"),
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match port_argument(env::args().skip(1)) {
        Ok(None) => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Ok(Some(port)) => match run(port) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("explorer: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("{error}\n\n{HELP}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(method: &str, target: &str, body: &str) -> Request {
        read_request(&mut io::Cursor::new(format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:8765\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}", body.len()))).unwrap_or_else(|r| panic!("{}", r.body))
    }
    #[test]
    fn compiles_real_c_and_returns_measured_statistics_and_baseline() {
        let response = route(
            request(
                "POST",
                "/api/compile?opt=1&baseline=1",
                "#include <stdint.h>\nuint8_t f(uint8_t x){return x*3;}",
            ),
            8765,
        );
        assert_eq!(response.status, 200);
        assert!(response.body.contains("byte-coefficient-search"));
        assert!(response.body.contains("adc $20"));
        assert!(response.body.contains("\"baseline\":{\"assembly\""));
        assert!(response.body.contains("\"bytes\":7"));
        let (selected, baseline) = response.body.split_once(r#","baseline":"#).unwrap();
        // LDA, ASL, CLC, ADC and RTS take seven bytes in all.
        assert!(selected.contains(r#""instructions":5,"cycles":16"#));
        assert!(baseline.contains(r#""instructions":"#));
        assert!(!response.body.contains(r#""t_states":"#));
    }
    #[test]
    fn targets_default_to_6502_and_reject_conflicting_options_in_either_order() {
        let source = "uint8_t f(void){return 5;}";
        for query in ["", "?target=6502"] {
            let response = route(
                request("POST", &format!("/api/compile{query}"), source),
                8765,
            );
            assert_eq!(response.status, 200);
            assert!(response.body.contains(r#""target":"6502""#));
            assert!(response.body.contains("rts"));
        }
        for query in [
            "target=",
            "target=unknown",
            "target=6502&target=z80",
            "target=z80&policy=fastest",
            "policy=candidate:0&target=z80",
        ] {
            let response = route(
                request("POST", &format!("/api/compile?{query}"), source),
                8765,
            );
            assert_eq!(response.status, 400, "{query}");
        }
    }

    #[test]
    fn z80_returns_native_pasmo_and_measures_the_selected_and_baseline_listings() {
        let source = "uint8_t f(uint8_t x){return x+1;}";
        let response = route(
            request("POST", "/api/compile?target=z80&baseline=1", source),
            8765,
        );
        assert_eq!(response.status, 200, "{}", response.body);
        assert!(response.body.contains(r#""target":"z80""#));
        let (selected, baseline) = response.body.split_once(r#","baseline":"#).unwrap();
        // Two absolute LDs (3 each), INC A and RET (1 each).
        assert!(selected
            .contains(r#"ld a,(__eb_local_f_0)\n    inc a\n    ld (__eb_result_f),a\n    ret"#));
        assert!(selected.contains(r#""name":"f","bytes":8,"frame_bytes":4,"arguments":1"#));
        assert!(selected.contains(r#""code_bytes":8,"data_bytes":0,"ram_bytes":4"#));
        // LD from memory, INC A, LD to memory, RET take 13 + 4 + 13 + 10.
        assert!(selected.contains(r#""instructions":4,"t_states":40"#));
        assert!(baseline.contains(r#""instructions":"#));
        assert!(baseline.contains(r#""t_states":"#));
        assert!(!response.body.contains("\"scratch\""));
        assert!(!response.body.contains("\"cycles\""));
        let o0 = route(
            request("POST", "/api/compile?target=z80&opt=0&baseline=1", source),
            8765,
        );
        assert_eq!(o0.status, 200);
        let output = o0
            .body
            .split_once(r#""output":"#)
            .unwrap()
            .1
            .split_once(r#","baseline":null"#)
            .unwrap()
            .0;
        assert!(baseline.starts_with(output));
        assert!(!selected.contains(output));
    }

    #[test]
    fn branching_functions_still_report_static_instruction_counts() {
        let source = "uint8_t f(uint8_t x){if (x < 4u) return 9u; return x;}";
        for (cpu, timing) in [("6502", "cycles"), ("z80", "t_states")] {
            let path = format!("/api/compile?target={cpu}");
            let response = route(request("POST", &path, source), 8765);
            assert_eq!(response.status, 200, "{}", response.body);
            let json = &response.body;
            assert!(json.contains(&format!(r#""{timing}":null"#)), "{json}");
            // Count the actual opcodes in this simple listing. Its labels
            // and the Pasmo origin directive do not consume instructions.
            let assembly = json.split_once(r#""assembly":""#).unwrap().1;
            let assembly = assembly.split_once(r#"","functions":"#).unwrap().0;
            let count = assembly
                .split(r"\n")
                .filter(|s| s.starts_with("    ") && !s.starts_with("    org "))
                .count();
            assert!(count > 1);
            assert!(
                json.contains(&format!(r#""instructions":{count},"#)),
                "{json}"
            );
        }
    }

    #[test]
    fn z80_profile_survives_preprocessing_and_contract_comparison() {
        let mut source =
            String::from("/* cc8b-profile\nz80:\n  - output0\n*/\nvolatile uint8_t port[4];\n");
        for i in 0..5 {
            source.push_str(&format!(
                "uint8_t output{i}(void) {{
                    uint8_t v = port[0];
                    port[1] = v; port[2] = v; port[1] = v; port[3] = v;
                    return {i};
                }}\n"
            ));
        }
        source.push_str("uint8_t check(uint8_t n) { /*@ assert(n < 10); @*/ return n; }");
        for (setting, enabled) in [("", true), ("&profile=0", false)] {
            let url = format!("/api/compile?target=z80&contracts=1&baseline=1{setting}");
            let response = route(request("POST", &url, &source), 8765);
            assert_eq!(response.status, 200, "{}", response.body);
            let (selected, rest) = response.body.split_once(r#","baseline":"#).unwrap();
            let (baseline, without) = rest.split_once(r#""without":"#).unwrap();
            assert!(baseline.contains(r#""profile_applied":false"#));
            assert!(!baseline.contains("__eb_z80_outline_"));
            for listing in [selected, without] {
                assert_eq!(listing.contains(r#""profile_applied":true"#), enabled);
                assert_eq!(listing.contains("__eb_z80_outline_"), enabled);
            }
        }
    }

    #[test]
    fn z80_whole_program_accepts_macros_structs_and_debug_contracts() {
        let source = r#"#include <stdint.h>
#include <eightbit_contracts.h>
#define MASK 15u
typedef struct { uint8_t value; } Counter;
static Counter c;
uint8_t read(uint8_t index) {
    EIGHTBIT_ASSUME(index <= MASK);
    c.value = index;
    return c.value;
}
uint8_t unused(void) { return 42u; }"#;
        for debug in [false, true] {
            let query = format!(
                "/api/compile?entry=read&target=Z80&debug={}",
                u8::from(debug)
            );
            let response = route(request("POST", &query, source), 8765);
            assert_eq!(response.status, 200, "{}", response.body);
            assert!(response.body.contains("__eb_fn_read:"));
            assert!(!response.body.contains("__eb_fn_unused:"));
            assert!(response.body.contains(r#""data_bytes":1"#));
            assert_eq!(response.body.contains("__eb_contract_fail:"), debug);
        }
    }

    #[test]
    fn z80_reports_proof_failure_and_can_check_an_assertion_instead() {
        let source = "#include <eightbit_contracts.h>\nuint8_t f(uint8_t n){ EIGHTBIT_PROVE(n<16u); return n; }";
        let compile =
            |source: &str| route(request("POST", "/api/compile?target=z80", source), 8765);
        let failure = compile(source);
        assert_eq!(failure.status, 422);
        assert!(failure.body.contains("could not prove"));
        let checked = compile(&source.replace("EIGHTBIT_PROVE", "EIGHTBIT_ASSERT"));
        assert_eq!(checked.status, 200);
        assert!(checked.body.contains("__eb_contract_fail:"));
        assert_eq!(compile("#include <unknown.h>\n").status, 422);
        assert_eq!(compile("uint8_t broken(void){").status, 422);
    }

    #[test]
    fn z80_sizes_count_shared_helpers_only_in_the_total() {
        let program = c99::compile(
            "uint16_t q(uint16_t a,uint16_t b){return a/b;}",
            &[],
            &[],
            true,
        )
        .unwrap();
        let output = z80::backend::emit_with_layout(&program, Default::default()).unwrap();
        let sizes = output.function_code_sizes().unwrap();
        assert_eq!(sizes.len(), 1);
        assert!(output.code_bytes().unwrap() > sizes["q"]);
        let json = route(
            request(
                "POST",
                "/api/compile?target=z80",
                "uint16_t q(uint16_t a,uint16_t b){return a/b;}",
            ),
            8765,
        )
        .body;
        assert!(json.contains(&format!(
            r#""code_bytes":{},"#,
            output.code_bytes().unwrap()
        )));
        assert!(json.contains(&format!(r#""bytes":{},"#, sizes["q"])));
    }

    #[test]
    fn z80_checks_limits_after_macro_expansion_and_skips_literals() {
        let deep = format!(
            "#define FLIP {}\nuint8_t f(void){{return FLIP 0;}}",
            "!".repeat(MAX_NESTING + 1)
        );
        assert!(prepare_z80(&deep).unwrap_err().contains("nesting"));
        let huge = format!(
            "#define TERMS {}\nuint8_t f(void){{return TERMS TERMS 0;}}",
            "1+".repeat(2100)
        );
        assert!(prepare_z80(&huge).unwrap_err().contains("8,192"));
        let string = format!("char text[]=\"{}\";", "(".repeat(200));
        assert!(prepare_z80(&string).is_ok());
        let annotation = format!(
            "void f(void){{/*@ assume({}1); @*/}}",
            "!".repeat(MAX_NESTING + 1)
        );
        assert!(prepare_z80(&annotation).unwrap_err().contains("nesting"));
    }

    #[test]
    fn every_z80_example_and_baseline_match_the_compiler_library() {
        for (name, _, source) in EXAMPLES.iter().chain(Z80_EXAMPLES) {
            let response = route(
                request("POST", "/api/compile?target=z80&baseline=1", source),
                8765,
            );
            assert_eq!(response.status, 200, "{name}: {}", response.body);
            let (selected, baseline) = response.body.split_once(r#","baseline":"#).unwrap();
            for (optimize, json) in [(true, selected), (false, baseline)] {
                let program =
                    c99::compile_with_options(source, &[], None, optimize, false).unwrap();
                let asm = z80::backend::emit_with_options(
                    &program,
                    z80::backend::EmitOptions::for_optimization(optimize),
                )
                .unwrap();
                assert!(
                    json.contains(&json_string(&asm)),
                    "{name} O{}",
                    u8::from(optimize)
                );
                assert!(!json.contains(r#""bytes":null"#));
                assert!(!json.contains(r#""code_bytes":null"#));
                assert!(!json.contains(r#""instructions":null"#));
                assert_eq!(
                    json.matches(r#""instructions":"#).count(),
                    program.functions.len()
                );
                assert_eq!(
                    json.matches(r#""t_states":"#).count(),
                    program.functions.len()
                );
            }
        }
    }

    #[test]
    fn contract_comparison_keeps_the_same_cpu_roots_and_optimization_level() {
        let source = include_str!("../../examples/contract_effects.c");
        let stripped = source
            .lines()
            .filter(|line| !line.contains("/*@"))
            .collect::<Vec<_>>()
            .join("\n");
        for cpu in ["6502", "z80"] {
            for opt in [0, 1] {
                let query = format!("/api/compile?target={cpu}&entry=tile_column&opt={opt}");
                let original = route(
                    request("POST", &format!("{query}&contracts=1"), source),
                    8765,
                );
                let manual = route(request("POST", &query, &stripped), 8765);
                assert_eq!(original.status, 200, "{}", original.body);
                assert_eq!(manual.status, 200, "{}", manual.body);
                let (selected, comparison) = original.body.split_once(r#","contracts":{"#).unwrap();
                assert!(comparison.starts_with(r#""assume":1,"prove":3,"assert":1,"without":{"#));
                let expected = manual
                    .body
                    .split_once(r#""output":"#)
                    .unwrap()
                    .1
                    .split_once(r#","baseline":"#)
                    .unwrap()
                    .0;
                assert!(comparison.contains(expected));
                if opt == 1 {
                    assert!(!selected.contains(expected));
                    assert!(selected.contains(r#""guards":0"#));
                }
            }
        }
    }

    #[test]
    fn asserts_keep_real_guards_and_failed_proofs_never_fall_back_silently() {
        for cpu in ["6502", "z80"] {
            let query = format!("/api/compile?target={cpu}&contracts=1");
            let source =
                "uint8_t f(uint8_t n){ /*@ assert(n < 10); @*/ /*@ prove(n < 10); @*/ return n; }";
            let response = route(request("POST", &query, source), 8765);
            assert_eq!(response.status, 200, "{}", response.body);
            let (original, without) = response.body.split_once(r#""without":"#).unwrap();
            assert!(original.contains(r#""guards":1"#));
            assert!(without.contains(r#""guards":0"#));
            let failed = route(
                request(
                    "POST",
                    &query,
                    &source.replace("/*@ assert(n < 10); @*/", ""),
                ),
                8765,
            );
            assert_eq!(failed.status, 422);
            assert!(failed.body.contains("could not prove"));
            assert!(!failed.body.contains("assembly"));
        }
    }

    #[test]
    fn z80_macro_comparison_counts_helpers_and_does_not_touch_quoted_text() {
        let response = route(
            request(
                "POST",
                "/api/compile?target=z80&contracts=1",
                Z80_EXAMPLES[0].2,
            ),
            8765,
        );
        assert_eq!(response.status, 200, "{}", response.body);
        let (selected, without) = response.body.split_once(r#""without":"#).unwrap();
        assert!(selected.contains(r#""prove":1,"assert":1"#));
        assert!(selected.contains("__eb_contract_fail:"));
        assert!(!without.contains("__eb_contract_fail:"));
        let bytes = |json: &str| {
            json.split_once(r#""code_bytes":"#)
                .unwrap()
                .1
                .split(',')
                .next()
                .unwrap()
                .parse::<usize>()
                .unwrap()
        };
        assert!(bytes(selected) < bytes(without));
        let c = r#"#include <eightbit_contracts.h>
#define VALID(x) EIGHTBIT_ASSERT((x) != ';')
uint8_t f(uint8_t n){if(n) VALID(n); else n = 1; return n;}
const char note[] = "__eightbit_assert(a);";"#;
        let expanded = prepare_z80(c).unwrap();
        let other = comparison::Comparison::for_source(Target::Z80, &expanded)
            .unwrap()
            .unwrap();
        assert_eq!(other.assertions, 1);
        assert!(other.source.contains(r#""__eightbit_assert(a);""#));
        assert!(other.source.contains("if ( n ) ; else"));
        assert!(
            comparison::Comparison::for_source(Target::Z80, &other.source)
                .unwrap()
                .is_none()
        );
        let disabled = prepare_z80(&format!("#define NDEBUG\n{c}")).unwrap();
        assert!(comparison::Comparison::for_source(Target::Z80, &disabled)
            .unwrap()
            .is_none());
    }

    #[test]
    fn reports_source_diagnostics_and_unavailable_candidates() {
        let invalid = route(
            request(
                "POST",
                "/api/compile",
                "#include <stdint.h>\nuint32_t bad(void){return 1;}",
            ),
            8765,
        );
        assert_eq!(invalid.status, 422);
        assert!(invalid.body.contains("\"line\":2"));
        let invalid = route(
            request(
                "POST",
                "/api/compile?policy=candidate%3A9999",
                "uint8_t f(uint8_t x){return x;}",
            ),
            8765,
        );
        assert_eq!(invalid.status, 422);
        assert!(invalid.body.contains("unavailable"));
    }
    #[test]
    fn debug_checks_and_explicit_roots_reach_the_compiler() {
        let source =
            "uint8_t f(uint8_t x){/*@ assume(x<16); @*/return x*3;}uint8_t unused(void){return 7;}";
        let response = route(
            request("POST", "/api/compile?debug=1&entry=f", source),
            8765,
        );
        assert_eq!(response.status, 200);
        assert!(response.body.contains("__eightbit_assert_fail"));
        assert!(!response.body.contains("\"name\":\"unused\""));
        for policy in ["best", "fastest", "generic", "candidate:0"] {
            assert_eq!(
                route(
                    request("POST", &format!("/api/compile?policy={policy}"), source),
                    8765
                )
                .status,
                200
            );
        }
    }
    #[test]
    fn serves_only_embedded_assets_and_curated_examples() {
        for path in ["/", "/style.css", "/app.js", "/api/examples"] {
            assert_eq!(route(request("GET", path, ""), 8765).status, 200);
        }
        for path in [
            "/../../Cargo.toml",
            "/%2e%2e/Cargo.toml",
            "/api/examples/unknown",
        ] {
            assert_eq!(route(request("GET", path, ""), 8765).status, 404);
        }
        assert_eq!(route(request("GET", "/api/compile", ""), 8765).status, 405);
        for (_, _, source) in EXAMPLES {
            assert_eq!(
                compile_response(source, compile_options("").unwrap()).status,
                200
            );
        }
    }
    #[test]
    fn rejects_cross_origin_requests_and_foreign_hosts() {
        let mut req = request("POST", "/api/compile", "uint8_t f(void){return 1;}");
        req.headers
            .insert("origin".into(), "https://example.com".into());
        assert_eq!(route(req, 8765).status, 403);
        let mut req = request("GET", "/", "");
        req.headers.insert("host".into(), "example.com:8765".into());
        assert_eq!(route(req, 8765).status, 403);
        let mut req = request("GET", "/", "");
        req.headers
            .insert("origin".into(), "http://127.0.0.1:8765".into());
        assert_eq!(route(req, 8765).status, 200);
    }
    #[test]
    fn bounds_http_framing_and_rejects_ambiguous_requests() {
        for (raw, status) in [
            (
                format!(
                    "POST /api/compile HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                    MAX_SOURCE + 1
                ),
                413,
            ),
            (
                format!("GET / HTTP/1.1\r\nX-Huge: {}", "x".repeat(MAX_HEADER)),
                431,
            ),
            (
                "POST /api/compile HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nx"
                    .into(),
                400,
            ),
            (
                "POST /api/compile HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n".into(),
                400,
            ),
            (
                "POST /api/compile HTTP/1.1\r\nContent-Length: 20\r\n\r\nx".into(),
                400,
            ),
        ] {
            let Err(response) = read_request(&mut io::Cursor::new(raw)) else {
                panic!("invalid HTTP framing must be rejected");
            };
            assert_eq!(response.status, status);
        }
    }
    #[test]
    fn options_and_json_escaping_handle_edge_cases() {
        for query in [
            "opt=true",
            "contracts=bad",
            "profile=bad",
            "opt=1&opt=0",
            "entry=f%2Fbad",
            "entry=",
            "policy=unknown",
            "policy=candidate:-1",
            "debug=%GG",
            "unknown=1",
        ] {
            if query == "entry=" {
                assert!(compile_options(query).is_ok());
            } else {
                assert!(compile_options(query).is_err(), "{query}");
            }
        }
        assert_eq!(json_string("a\"\\\n\t\0 →"), "\"a\\\"\\\\\\n\\t\\u0000 →\"");
        assert_eq!(
            port_argument(["--port".into(), "0".into()].into_iter()).unwrap(),
            Some(0)
        );
        assert!(port_argument(["--port".into(), "65536".into()].into_iter()).is_err());
        assert!(port_argument(["--host".into(), "0.0.0.0".into()].into_iter()).is_err());
    }
    #[test]
    fn response_framing_counts_utf8_bytes_and_adds_browser_policy() {
        let mut bytes = Vec::new();
        Response::text(200, "text/plain", "é")
            .send(&mut bytes)
            .unwrap();
        let response = String::from_utf8(bytes).unwrap();
        assert!(response.contains("Content-Length: 2\r\n"));
        assert!(response.contains("frame-ancestors 'none'"));
        assert!(response.ends_with("\r\n\r\né"));
    }
    #[test]
    fn workbench_limits_do_not_mistake_comment_text_for_nesting() {
        assert!(preflight(&format!(
            "/* {} */ uint8_t f(void){{return 1;}}",
            "(".repeat(500)
        ))
        .is_ok());
        assert!(preflight(&format!(
            "uint8_t f(void){{return {}1{};}}",
            "(".repeat(129),
            ")".repeat(129)
        ))
        .is_err());
        assert!(preflight(&format!("uint8_t f(void){{return {}1;}}", "!".repeat(129))).is_err());
        assert!(preflight(&format!(
            "uint8_t f(uint8_t x){{/*@ assume({}x{}); @*/return x;}}",
            "(".repeat(129),
            ")".repeat(129)
        ))
        .is_err());
        assert!(preflight(&format!(
            "uint8_t f(uint8_t x){{/*@ assume({}x); @*/return x;}}",
            "!".repeat(129)
        ))
        .is_err());
        assert!(preflight(&format!(
            "uint8_t f(uint8_t x){{/*@ assume({}x); @*/return x;}}",
            "x<1&&".repeat(3000)
        ))
        .is_err());
    }
}
