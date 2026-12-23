use super::*;

#[derive(Clone, Debug)]
struct Token {
    text: String,
    line: usize,
}
fn tokens(source: &str) -> Result<Vec<Token>, String> {
    let b = source.as_bytes();
    let mut i = 0;
    let mut line = 1;
    let mut out = Vec::new();
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            if b[i] == b'\n' {
                line += 1;
            }
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i..].starts_with(b"/*") {
            i += 2;
            while i + 1 < b.len() && !b[i..].starts_with(b"*/") {
                if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            if i + 1 == b.len() {
                return Err("unterminated comment".into());
            }
            i += 2;
            continue;
        }
        let start = i;
        let token_line = line;
        if b[i] == b'"' || b[i] == b'\'' {
            let quote = b[i];
            i += 1;
            while i < b.len() && b[i] != quote {
                if b[i] == b'\\' {
                    i += 1;
                }
                if i >= b.len() {
                    break;
                }
                if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            if i == b.len() {
                return Err(format!("line {line}: unterminated literal"));
            }
            i += 1;
        } else if b[i].is_ascii_alphanumeric() || b[i] == b'_' {
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
        } else {
            let rest = &source[i..];
            if let Some(op) = [
                "<<=", ">>=", "...", "++", "--", "->", "<<", ">>", "<=", ">=", "==", "!=", "&&",
                "||", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
            ]
            .iter()
            .find(|op| rest.starts_with(**op))
            {
                i += op.len();
            } else {
                i += 1;
            }
        }
        out.push(Token {
            text: source[start..i].into(),
            line: token_line,
        });
    }
    out.push(Token {
        text: String::new(),
        line,
    });
    Ok(out)
}
fn literal(text: &str) -> Result<Vec<u8>, String> {
    let b = text.as_bytes();
    let mut i = 1;
    let mut out = Vec::new();
    while i + 1 < b.len() {
        let mut v = b[i];
        i += 1;
        if v == b'\\' {
            if i + 1 > b.len() {
                return Err("invalid escape".into());
            }
            v = b[i];
            i += 1;
            v = match v {
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'a' => 7,
                b'b' => 8,
                b'f' => 12,
                b'v' => 11,
                b'x' => {
                    let mut n = 0u16;
                    let start = i;
                    while i + 1 < b.len() && b[i].is_ascii_hexdigit() {
                        n = n
                            .wrapping_mul(16)
                            .wrapping_add((b[i] as char).to_digit(16).unwrap() as u16);
                        i += 1;
                    }
                    if i == start {
                        return Err("empty hex escape".into());
                    }
                    n as u8
                }
                b'0'..=b'7' => {
                    let mut n = (v - b'0') as u16;
                    let mut count = 1;
                    while count < 3 && i + 1 < b.len() && (b'0'..=b'7').contains(&b[i]) {
                        n = n * 8 + (b[i] - b'0') as u16;
                        i += 1;
                        count += 1;
                    }
                    n as u8
                }
                other => other,
            };
        }
        out.push(v);
    }
    Ok(out)
}
fn number(text: &str) -> Result<(u32, Ty), String> {
    let stripped = text.trim_end_matches(['u', 'U', 'l', 'L']);
    let suffix = &text[stripped.len()..];
    let unsigned = suffix.contains(['u', 'U']);
    let long = suffix.contains(['l', 'L']);
    let hex = stripped.starts_with("0x") || stripped.starts_with("0X");
    let octal = !hex && stripped.len() > 1 && stripped.starts_with('0');
    let (digits, radix) = if hex {
        (&stripped[2..], 16)
    } else if octal {
        (&stripped[1..], 8)
    } else {
        (stripped, 10)
    };
    let v = u32::from_str_radix(if digits.is_empty() { "0" } else { digits }, radix)
        .map_err(|_| format!("invalid 32-bit integer literal '{text}'"))?;
    let ty = if unsigned {
        if long || v > 65535 {
            U32
        } else {
            U16
        }
    } else if long {
        if v > i32::MAX as u32 {
            U32
        } else {
            I32
        }
    } else if v <= 32767 {
        I16
    } else if (hex || octal) && v <= 65535 {
        U16
    } else if v <= i32::MAX as u32 {
        I32
    } else {
        U32
    };
    Ok((v, ty))
}

pub(super) fn parse(source: &str) -> Result<Unit, String> {
    let mut p = Parser {
        tokens: tokens(source)?,
        at: 0,
        types: Types::new(),
        aliases: HashMap::new(),
        tags: HashMap::new(),
        constants: HashMap::new(),
        globals: Vec::new(),
        functions: Vec::new(),
        contract_sites: 0,
    };
    for (name, ty) in [
        ("uint8_t", U8),
        ("int8_t", I8),
        ("uint16_t", U16),
        ("int16_t", I16),
        ("uint32_t", U32),
        ("int32_t", I32),
        ("_Bool", BOOL),
    ] {
        p.aliases.insert(name.into(), ty);
    }
    while !p.peek().is_empty() {
        p.external()?;
    }
    Ok(Unit {
        types: p.types,
        globals: p.globals,
        functions: p.functions,
        constants: p.constants,
    })
}
struct Parser {
    tokens: Vec<Token>,
    at: usize,
    types: Types,
    aliases: HashMap<String, Ty>,
    tags: HashMap<String, Ty>,
    constants: HashMap<String, (u32, Ty)>,
    globals: Vec<Decl>,
    functions: Vec<Function>,
    contract_sites: u32,
}
impl Parser {
    fn peek(&self) -> &str {
        &self.tokens[self.at].text
    }
    fn bump(&mut self) -> String {
        let s = self.peek().to_string();
        if !s.is_empty() {
            self.at += 1;
        }
        s
    }
    fn eat(&mut self, s: &str) -> bool {
        if self.peek() == s {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn err(&self, s: impl Into<String>) -> String {
        format!(
            "line {}: {} (at '{}')",
            self.tokens[self.at].line,
            s.into(),
            self.peek()
        )
    }
    fn expect(&mut self, s: &str) -> Result<(), String> {
        if self.eat(s) {
            Ok(())
        } else {
            Err(self.err(format!("expected '{s}'")))
        }
    }
    fn ident(&mut self) -> Result<String, String> {
        let s = self.peek();
        if s.as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            Ok(self.bump())
        } else {
            Err(self.err("expected identifier"))
        }
    }
    fn type_start(&self) -> bool {
        matches!(
            self.peek(),
            "const"
                | "volatile"
                | "unsigned"
                | "signed"
                | "int"
                | "char"
                | "short"
                | "long"
                | "void"
                | "struct"
                | "enum"
                | "_Bool"
                | "static"
                | "extern"
                | "typedef"
                | "inline"
                | "register"
                | "auto"
                | "__cc8b_zp"
                | "__cc8b_bss"
        ) || self.aliases.contains_key(self.peek())
    }
    fn spec(&mut self) -> Result<(Ty, bool, bool), String> {
        let (ty, static_, typedef, _) = self.decl_spec(false)?;
        Ok((ty, static_, typedef))
    }
    fn decl_spec(
        &mut self,
        file_scope: bool,
    ) -> Result<(Ty, bool, bool, ir::ObjectPlacement), String> {
        let mut constant = false;
        let mut volatile = false;
        let mut static_ = false;
        let mut typedef = false;
        let mut placement = ir::ObjectPlacement::Default;
        loop {
            match self.peek() {
                "const" => constant = true,
                "volatile" => volatile = true,
                "static" => static_ = true,
                "typedef" => typedef = true,
                prefix @ ("__cc8b_zp" | "__cc8b_bss") => {
                    if !file_scope {
                        return Err(
                            self.err("CC8B_HOT, CC8B_ZP and CC8B_BSS require a file-scope object")
                        );
                    }
                    if placement != ir::ObjectPlacement::Default {
                        return Err(
                            self.err("duplicate or conflicting CC8B_HOT/CC8B_ZP/CC8B_BSS prefixes")
                        );
                    }
                    placement = if prefix == "__cc8b_zp" {
                        ir::ObjectPlacement::ZeroPage
                    } else {
                        ir::ObjectPlacement::Bss
                    };
                }
                "extern" | "inline" | "register" | "auto" => {}
                _ => break,
            }
            self.bump();
        }
        let ty = match self.peek() {
            "struct" => self.structure()?,
            "enum" => self.enumeration()?,
            "void" => {
                self.bump();
                VOID
            }
            "unsigned" | "signed" | "char" | "short" | "int" | "long" => {
                let mut signed = true;
                let mut byte = false;
                let mut longs = 0u8;
                let mut seen = false;
                loop {
                    match self.peek() {
                        "unsigned" => signed = false,
                        "signed" => signed = true,
                        "char" => byte = true,
                        "long" => longs += 1,
                        "short" | "int" => {}
                        _ => break,
                    }
                    seen = true;
                    self.bump();
                }
                if !seen {
                    return Err(self.err("expected integer type"));
                }
                if longs >= 2 {
                    self.types.add(
                        Kind::Integer {
                            signed,
                            boolean: false,
                        },
                        8,
                    )
                } else {
                    match (byte, longs != 0, signed) {
                        (true, _, true) => I8,
                        (true, _, false) => U8,
                        (_, true, true) => I32,
                        (_, true, false) => U32,
                        (_, _, true) => I16,
                        _ => U16,
                    }
                }
            }
            _ => {
                let name = self.bump();
                *self
                    .aliases
                    .get(&name)
                    .ok_or_else(|| self.err(format!("unknown type '{name}'")))?
            }
        };
        loop {
            match self.peek() {
                "const" => constant = true,
                "volatile" => volatile = true,
                _ => break,
            }
            self.bump();
        }
        Ok((
            self.types.qualified(ty, constant, volatile),
            static_,
            typedef,
            placement,
        ))
    }
    fn structure(&mut self) -> Result<Ty, String> {
        self.expect("struct")?;
        let tag = if self.peek() != "{" {
            Some(self.ident()?)
        } else {
            None
        };
        if !self.eat("{") {
            return tag
                .and_then(|t| self.tags.get(&t).copied())
                .ok_or_else(|| self.err("unknown struct tag"));
        }
        let id = self.types.add(Kind::Struct(Vec::new()), 0);
        if let Some(tag) = tag {
            self.tags.insert(tag, id);
        }
        let mut fields = Vec::new();
        let mut size = 0u16;
        let mut bit_unit = 0u16;
        let mut used = 8u8;
        while !self.eat("}") {
            let (base, _, _) = self.spec()?;
            loop {
                let (name, ty, params) = self.declarator(base, true)?;
                if params.is_some() {
                    return Err(self.err("function members are unsupported"));
                }
                if self.eat(":") {
                    let expr = self.expr(2)?;
                    let width = self.constant(&expr)?.0;
                    if self.types.0[ty].size != 1
                        || width > 8
                        || (self.types.boolean(ty) && width > 1)
                    {
                        return Err(self.err("bitfields require byte/bool base types and widths within the base type"));
                    }
                    if width == 0 {
                        if !name.is_empty() {
                            return Err(self.err("named zero-width bitfield"));
                        }
                        used = 8;
                    } else {
                        let width = width as u8;
                        if used + width > 8 {
                            bit_unit = size;
                            size = size.checked_add(1).ok_or("struct too large")?;
                            used = 0;
                        }
                        fields.push(Field {
                            name,
                            ty,
                            offset: bit_unit,
                            bits: Some((used, width)),
                        });
                        used += width;
                    }
                } else {
                    used = 8;
                    if name.is_empty() {
                        return Err(self.err("anonymous members are unsupported"));
                    }
                    // An incomplete record cannot contain itself by value.
                    // Pointer members stop here, including self-referential links.
                    let mut member = ty;
                    while let Kind::Array { element, .. } = self.types.0[member].kind {
                        member = element;
                    }
                    if member == id {
                        return Err(self.err("incomplete struct member"));
                    }
                    fields.push(Field {
                        name,
                        ty,
                        offset: size,
                        bits: None,
                    });
                    size = size
                        .checked_add(self.types.0[ty].size)
                        .ok_or("struct too large")?;
                }
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(";")?;
        }
        self.types.0[id].kind = Kind::Struct(fields);
        self.types.0[id].size = size;
        Ok(id)
    }
    fn enumeration(&mut self) -> Result<Ty, String> {
        self.expect("enum")?;
        if self.peek() != "{" {
            self.ident()?;
        }
        if self.eat("{") {
            let mut next = 0u32;
            while !self.eat("}") {
                let name = self.ident()?;
                if self.eat("=") {
                    let e = self.expr(2)?;
                    next = self.constant(&e)?.0;
                }
                self.constants.insert(name, (next, I16));
                next = next.wrapping_add(1);
                if !self.eat(",") {
                    self.expect("}")?;
                    break;
                }
            }
        }
        Ok(I16)
    }
    fn declarator(
        &mut self,
        base: Ty,
        abstract_: bool,
    ) -> Result<(String, Ty, Option<Vec<Decl>>), String> {
        let mut ty = base;
        while self.eat("*") {
            ty = self.types.pointer(ty);
            let mut c = false;
            let mut v = false;
            loop {
                match self.peek() {
                    "const" => c = true,
                    "volatile" => v = true,
                    "restrict" => {}
                    _ => break,
                }
                self.bump();
            }
            ty = self.types.qualified(ty, c, v);
        }
        let name = if self
            .peek()
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            self.ident()?
        } else if abstract_ {
            String::new()
        } else {
            return Err(self.err("expected declarator name"));
        };
        let mut params = None;
        if self.eat("(") {
            let mut list = Vec::new();
            if self.peek() == "void" && self.tokens[self.at + 1].text == ")" {
                self.bump();
                self.bump();
            } else if !self.eat(")") {
                loop {
                    let (base, _, _) = self.spec()?;
                    let (name, mut pty, fp) = self.declarator(base, true)?;
                    if fp.is_some() {
                        return Err(self.err("function-pointer parameters are unsupported"));
                    }
                    if let Kind::Array { element, .. } = self.types.0[pty].kind {
                        pty = self.types.pointer(element);
                    }
                    list.push(Decl {
                        placement: ir::ObjectPlacement::Default,
                        name,
                        ty: pty,
                        init: None,
                        static_: false,
                    });
                    if self.eat(")") {
                        break;
                    }
                    self.expect(",")?;
                }
            }
            params = Some(list);
        }
        let mut dims = Vec::new();
        while self.eat("[") {
            let count = if self.eat("]") {
                0
            } else {
                let e = self.expr(2)?;
                let n = self.constant(&e)?.0;
                self.expect("]")?;
                u16::try_from(n).map_err(|_| self.err("array extent out of range"))?
            };
            dims.push(count);
        }
        for count in dims.into_iter().rev() {
            ty = self.types.array(ty, count)?;
        }
        Ok((name, ty, params))
    }
    fn typename(&mut self) -> Result<Ty, String> {
        let (base, _, _) = self.spec()?;
        let (_, ty, params) = self.declarator(base, true)?;
        if params.is_some() {
            return Err(self.err("function type is unsupported here"));
        }
        Ok(ty)
    }
    fn complete(&mut self, ty: Ty, init: Option<&Initializer>) -> Result<Ty, String> {
        if let Some(init) = init {
            if let Some((element, count)) = initializer::inferred_array(
                &mut initializer::Static::new(&self.types, &self.globals),
                ty,
                init,
            )? {
                return self.types.array(element, count);
            }
        }
        Ok(ty)
    }
    fn external(&mut self) -> Result<(), String> {
        let (base, static_, typedef, placement) = self.decl_spec(true)?;
        let placed = placement != ir::ObjectPlacement::Default;
        if placed && (typedef || self.peek() == ";") {
            return Err(self.err("CC8B_HOT, CC8B_ZP and CC8B_BSS require a file-scope object"));
        }
        if self.eat(";") {
            return Ok(());
        }
        loop {
            let (name, mut ty, params) = self.declarator(base, false)?;
            // Validate each prototype before declarations with the same
            // name are merged. A later declaration cannot change the ABI.
            if matches!(name.as_str(), PEEK_FAR | POKE_FAR) {
                let int = |t: Ty, expected: Ty| {
                    matches!(self.types.0[t].kind, Kind::Integer { boolean: false, .. })
                        && self.types.value(t) == self.types.value(expected)
                };
                let valid = match (name.as_str(), params.as_deref()) {
                    (PEEK_FAR, Some([bank, offset])) => {
                        int(ty, U8) && int(bank.ty, U8) && int(offset.ty, U16)
                    }
                    (POKE_FAR, Some([bank, offset, value])) => {
                        ty == VOID && int(bank.ty, U8) && int(offset.ty, U16) && int(value.ty, U8)
                    }
                    _ => false,
                };
                if !valid || typedef || self.peek() != ";" {
                    return Err(self.err(format!(
                        "'{name}' is a reserved far-memory intrinsic with a fixed signature"
                    )));
                }
            }
            if let Some(params) = params {
                if placed {
                    return Err(
                        self.err("CC8B_HOT, CC8B_ZP and CC8B_BSS cannot be applied to functions")
                    );
                }
                let body = if self.peek() == "{" {
                    Some(self.statement()?)
                } else {
                    None
                };
                let defined = body.is_some();
                if let Some(old) = self.functions.iter_mut().find(|f| f.name == name) {
                    if defined {
                        if old.body.is_some() {
                            return Err(self.err("duplicate function body"));
                        }
                        *old = Function {
                            name,
                            result: ty,
                            params,
                            body,
                        };
                    }
                } else {
                    self.functions.push(Function {
                        name,
                        result: ty,
                        params,
                        body,
                    });
                }
                if defined {
                    return Ok(());
                }
                self.expect(";")?;
                return Ok(());
            }
            let init = if self.eat("=") {
                Some(self.initializer()?)
            } else {
                None
            };
            ty = self.complete(ty, init.as_ref())?;
            if typedef {
                if init.is_some() {
                    return Err(self.err("typedef initializer"));
                }
                self.aliases.insert(name, ty);
            } else if let Some(old) = self.globals.iter_mut().find(|g| g.name == name) {
                // A later plain declaration must not erase a previous request.
                if placed || old.placement != ir::ObjectPlacement::Default {
                    if placed
                        && old.placement != ir::ObjectPlacement::Default
                        && placement != old.placement
                    {
                        return Err(self.err(format!(
                            "conflicting CC8B_HOT/CC8B_ZP/CC8B_BSS declarations for '{name}'"
                        )));
                    }
                    if self.types.readonly(ty) || self.types.readonly(old.ty) {
                        return Err(self.err(format!(
                            "CC8B_HOT, CC8B_ZP and CC8B_BSS require a mutable object '{name}'"
                        )));
                    }
                    if old.init.is_some() && init.is_some() {
                        return Err(self.err(format!("duplicate initializer for '{name}'")));
                    }
                    if placed {
                        old.placement = placement;
                    }
                }
                if init.is_some() {
                    old.ty = ty;
                    old.init = init;
                }
            } else {
                self.globals.push(Decl {
                    placement,
                    name,
                    ty,
                    init,
                    static_,
                });
            }
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")
    }
    fn declaration(&mut self) -> Result<Stmt, String> {
        let (base, static_, typedef) = self.spec()?;
        let mut decls = Vec::new();
        loop {
            let (name, mut ty, params) = self.declarator(base, false)?;
            if params.is_some() {
                return Err(self.err("local function declaration unsupported"));
            }
            let init = if self.eat("=") {
                Some(self.initializer()?)
            } else {
                None
            };
            // Automatic initializers may contain record-valued expressions.
            // Resolve them with the local bindings available during lowering.
            if static_ {
                ty = self.complete(ty, init.as_ref())?;
            }
            if typedef {
                self.aliases.insert(name, ty);
            } else {
                decls.push(Decl {
                    placement: ir::ObjectPlacement::Default,
                    name,
                    ty,
                    init,
                    static_,
                });
            }
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")?;
        Ok(Stmt::Decls(decls))
    }
    fn initializer(&mut self) -> Result<Initializer, String> {
        if !self.eat("{") {
            return Ok(Initializer::Expr(Box::new(self.expr(2)?)));
        }
        let mut items = Vec::new();
        while !self.eat("}") {
            let mut path = Vec::new();
            loop {
                if self.eat(".") {
                    path.push(Designator::Field(self.ident()?));
                } else if self.eat("[") {
                    let e = self.expr(2)?;
                    let i = self.constant(&e)?.0;
                    self.expect("]")?;
                    path.push(Designator::Index(
                        u16::try_from(i).map_err(|_| "initializer index too large")?,
                    ));
                } else {
                    break;
                }
            }
            if !path.is_empty() {
                self.expect("=")?;
            }
            let init = self.initializer()?;
            items.push((path, init));
            if !self.eat(",") {
                self.expect("}")?;
                break;
            }
        }
        Ok(Initializer::List(items))
    }
    fn statement(&mut self) -> Result<Stmt, String> {
        if self.eat("__eightbit_annotation_begin") {
            let mut contracts = Vec::new();
            while !self.eat("__eightbit_annotation_end") {
                let kind = self.contract_kind().ok_or_else(|| {
                    self.err("expected assume(predicate);, prove(predicate); or assert(predicate); in contract annotation")
                })?;
                contracts.push(self.contract_statement(kind)?);
            }
            if contracts.is_empty() {
                return Err(self.err("empty contract annotation"));
            }
            return Ok(Stmt::Block(contracts));
        }
        if let Some(kind) = self.contract_kind() {
            return self.contract_statement(kind);
        }
        if self.eat("{") {
            let mut list = Vec::new();
            while !self.eat("}") {
                if self.peek().is_empty() {
                    return Err(self.err("unterminated block"));
                }
                list.push(self.statement()?);
            }
            return Ok(Stmt::Block(list));
        }
        if self.eat(";") {
            return Ok(Stmt::Empty);
        }
        if self.eat("if") {
            self.expect("(")?;
            let e = self.expr(1)?;
            self.expect(")")?;
            let yes = Box::new(self.controlled_statement()?);
            let no = if self.eat("else") {
                Some(Box::new(self.controlled_statement()?))
            } else {
                None
            };
            return Ok(Stmt::If(e, yes, no));
        }
        if self.eat("while") {
            self.expect("(")?;
            let e = self.expr(1)?;
            self.expect(")")?;
            return Ok(Stmt::While(e, Box::new(self.controlled_statement()?)));
        }
        if self.eat("do") {
            let s = Box::new(self.controlled_statement()?);
            self.expect("while")?;
            self.expect("(")?;
            let e = self.expr(1)?;
            self.expect(")")?;
            self.expect(";")?;
            return Ok(Stmt::Do(s, e));
        }
        if self.eat("for") {
            self.expect("(")?;
            let init = if self.type_start() {
                self.declaration()?
            } else if self.eat(";") {
                Stmt::Empty
            } else {
                let e = self.expr(1)?;
                self.expect(";")?;
                Stmt::Expr(e)
            };
            let cond = if self.eat(";") {
                None
            } else {
                let e = self.expr(1)?;
                self.expect(";")?;
                Some(e)
            };
            let step = if self.eat(")") {
                None
            } else {
                let e = self.expr(1)?;
                self.expect(")")?;
                Some(e)
            };
            let body = self.controlled_statement()?;
            return Ok(Stmt::For(Box::new(init), cond, step, Box::new(body)));
        }
        if self.eat("switch") {
            self.expect("(")?;
            let e = self.expr(1)?;
            self.expect(")")?;
            return Ok(Stmt::Switch(e, Box::new(self.controlled_statement()?)));
        }
        if self.eat("case") {
            let e = self.expr(2)?;
            self.expect(":")?;
            return Ok(Stmt::Case(Some(e)));
        }
        if self.eat("default") {
            self.expect(":")?;
            return Ok(Stmt::Case(None));
        }
        if self.eat("return") {
            let e = if self.eat(";") {
                None
            } else {
                let e = self.expr(1)?;
                self.expect(";")?;
                Some(e)
            };
            return Ok(Stmt::Return(e));
        }
        if self.eat("break") {
            self.expect(";")?;
            return Ok(Stmt::Break);
        }
        if self.eat("continue") {
            self.expect(";")?;
            return Ok(Stmt::Continue);
        }
        if self.type_start() {
            return self.declaration();
        }
        let e = self.expr(1)?;
        self.expect(";")?;
        Ok(Stmt::Expr(e))
    }
    fn controlled_statement(&mut self) -> Result<Stmt, String> {
        // Hosts ignore the annotation comment. Letting it replace an unbraced
        // control body would accidentally make the following C statement run
        // unconditionally in native builds. Braces make its placement explicit.
        if self.peek() == "__eightbit_annotation_begin" {
            return Err(self.err("contract annotations in control bodies require braces"));
        }
        self.statement()
    }
    fn contract_kind(&self) -> Option<ir::ContractKind> {
        match self.peek() {
            "__eightbit_assume" => Some(ir::ContractKind::Assume),
            "__eightbit_prove" => Some(ir::ContractKind::Prove),
            "__eightbit_assert" => Some(ir::ContractKind::Assert),
            _ => None,
        }
    }
    fn contract_statement(&mut self, kind: ir::ContractKind) -> Result<Stmt, String> {
        self.bump();
        self.expect("(")?;
        let predicate = self.expr(1)?;
        self.expect(")")?;
        self.expect(";")?;
        self.contract_sites = self
            .contract_sites
            .checked_add(1)
            .ok_or_else(|| self.err("too many contract sites"))?;
        Ok(Stmt::Contract {
            kind,
            predicate,
            site: self.contract_sites,
        })
    }
    fn expr(&mut self, min: u8) -> Result<Expr, String> {
        let mut lhs = self.prefix()?;
        loop {
            let op = self.peek();
            if op == "?" && min <= 3 {
                self.bump();
                let yes = self.expr(1)?;
                self.expect(":")?;
                let no = self.expr(3)?;
                lhs = Expr::Conditional(Box::new(lhs), Box::new(yes), Box::new(no));
                continue;
            }
            let (prec, right) = match op {
                "," => (1, false),
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>=" => {
                    (2, true)
                }
                "||" => (4, false),
                "&&" => (5, false),
                "|" => (6, false),
                "^" => (7, false),
                "&" => (8, false),
                "==" | "!=" => (9, false),
                "<" | "<=" | ">" | ">=" => (10, false),
                "<<" | ">>" => (11, false),
                "+" | "-" => (12, false),
                "*" | "/" | "%" => (13, false),
                _ => (0, false),
            };
            if prec == 0 || prec < min {
                break;
            }
            let op = self.bump();
            let rhs = self.expr(if right { prec } else { prec + 1 })?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }
    fn prefix(&mut self) -> Result<Expr, String> {
        let mut e = if self.eat("sizeof") {
            if self.peek() == "(" && {
                self.at += 1;
                let t = self.type_start();
                self.at -= 1;
                t
            } {
                self.bump();
                let ty = self.typename()?;
                self.expect(")")?;
                Expr::SizeType(ty)
            } else {
                Expr::SizeValue(Box::new(self.prefix()?))
            }
        } else if matches!(self.peek(), "+" | "-" | "!" | "~" | "*" | "&" | "++" | "--") {
            let op = self.bump();
            Expr::Unary(op, Box::new(self.prefix()?))
        } else if self.eat("(") {
            if self.type_start() {
                let ty = self.typename()?;
                self.expect(")")?;
                if self.peek() == "{" {
                    Expr::Init(ty, self.initializer()?)
                } else {
                    Expr::Cast(ty, Box::new(self.prefix()?))
                }
            } else {
                let e = self.expr(1)?;
                self.expect(")")?;
                e
            }
        } else if self.peek().starts_with('"') {
            let mut bytes = Vec::new();
            while self.peek().starts_with('"') {
                bytes.extend(literal(&self.bump())?);
            }
            bytes.push(0);
            Expr::String(bytes)
        } else if self.peek().starts_with('\'') {
            let bytes = literal(&self.bump())?;
            if bytes.len() != 1 {
                return Err(self.err("multi-character constants unsupported"));
            }
            Expr::Number(u32::from(bytes[0]), I16)
        } else if self
            .peek()
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_digit)
        {
            let (v, t) = number(&self.bump())?;
            Expr::Number(v, t)
        } else {
            Expr::Name(self.ident()?)
        };
        loop {
            if self.eat("(") {
                let mut args = Vec::new();
                if !self.eat(")") {
                    loop {
                        args.push(self.expr(2)?);
                        if self.eat(")") {
                            break;
                        }
                        self.expect(",")?;
                    }
                }
                e = Expr::Call(Box::new(e), args);
            } else if self.eat("[") {
                let index = self.expr(1)?;
                self.expect("]")?;
                e = Expr::Index(Box::new(e), Box::new(index));
            } else if self.peek() == "." || self.peek() == "->" {
                let arrow = self.bump() == "->";
                e = Expr::Member(Box::new(e), self.ident()?, arrow);
            } else if self.peek() == "++" || self.peek() == "--" {
                let op = self.bump();
                e = Expr::Post(op, Box::new(e));
            } else {
                break;
            }
        }
        Ok(e)
    }
    fn constant(&self, e: &Expr) -> Result<(u32, Ty), String> {
        constant(e, &self.types, &self.constants, &self.globals)
    }
}

pub(super) fn constant(
    e: &Expr,
    types: &Types,
    names: &HashMap<String, (u32, Ty)>,
    globals: &[Decl],
) -> Result<(u32, Ty), String> {
    let truncate = |v: u32, t: Ty| {
        if types.boolean(t) {
            u32::from(v != 0)
        } else {
            match types.0[t].size {
                1 => v & 255,
                2 => v & 65535,
                _ => v,
            }
        }
    };
    Ok(match e {
        Expr::Number(v, t) => (*v, *t),
        Expr::Name(n) => *names
            .get(n)
            .ok_or_else(|| format!("'{n}' is not an integer constant"))?,
        Expr::SizeType(t) => (u32::from(types.0[*t].size), U16),
        Expr::SizeValue(x) => {
            let ty = match &**x {
                Expr::Name(n) => globals
                    .iter()
                    .find(|g| g.name == *n)
                    .map(|g| g.ty)
                    .ok_or_else(|| format!("unknown sizeof object '{n}'"))?,
                Expr::Cast(t, _) => *t,
                Expr::Init(t, init) => {
                    if let Some((element, count)) = initializer::inferred_array(
                        &mut initializer::Static::new(types, globals),
                        *t,
                        init,
                    )? {
                        let size = types.0[element]
                            .size
                            .checked_mul(count)
                            .ok_or("object exceeds the 16-bit address space")?;
                        return Ok((u32::from(size), U16));
                    }
                    *t
                }
                _ => return Err("sizeof expression is not a constant here".into()),
            };
            (u32::from(types.0[ty].size), U16)
        }
        Expr::Cast(t, x) => {
            let (v, from) = constant(x, types, names, globals)?;
            let v = if types.signed(from) && types.0[from].size < types.0[*t].size {
                match types.0[from].size {
                    1 => (v as i8 as i32) as u32,
                    2 => (v as i16 as i32) as u32,
                    _ => v,
                }
            } else {
                v
            };
            (truncate(v, *t), *t)
        }
        Expr::Unary(op, x) => {
            let (mut v, from) = constant(x, types, names, globals)?;
            let t = types.promote(from);
            if types.signed(from) && types.0[from].size < types.0[t].size {
                v = match types.0[from].size {
                    1 => v as i8 as i32 as u32,
                    2 => v as i16 as i32 as u32,
                    _ => v,
                };
            }
            (
                truncate(
                    match op.as_str() {
                        "+" => v,
                        "-" => v.wrapping_neg(),
                        "~" => !v,
                        "!" => u32::from(v == 0),
                        _ => return Err("not a constant unary operation".into()),
                    },
                    t,
                ),
                if op == "!" { I16 } else { t },
            )
        }
        Expr::Conditional(c, a, b) => {
            let (v, _) = constant(c, types, names, globals)?;
            let ty = types.common(
                constant_type(a, types, names)?,
                constant_type(b, types, names)?,
            );
            let (value, from) = constant(if v != 0 { a } else { b }, types, names, globals)?;
            let converted = if types.signed(from) && types.0[from].size < types.0[ty].size {
                match types.0[from].size {
                    1 => value as i8 as i32 as u32,
                    2 => value as i16 as i32 as u32,
                    _ => value,
                }
            } else {
                value
            };
            (truncate(converted, ty), ty)
        }
        Expr::Binary(op, a, b) => {
            let (av, at) = constant(a, types, names, globals)?;
            if op == "&&" && av == 0 {
                return Ok((0, I16));
            }
            if op == "||" && av != 0 {
                return Ok((1, I16));
            }
            let (bv, bt) = constant(b, types, names, globals)?;
            let t = if op == "<<" || op == ">>" {
                types.promote(at)
            } else {
                types.common(at, bt)
            };
            let extend = |v: u32, from: Ty| {
                let v = if types.signed(from) && types.0[from].size < types.0[t].size {
                    match types.0[from].size {
                        1 => v as i8 as i32 as u32,
                        2 => v as i16 as i32 as u32,
                        _ => v,
                    }
                } else {
                    v
                };
                truncate(v, t)
            };
            let av = extend(av, at);
            let bv = extend(bv, bt);
            let signed = types.signed(t);
            let sign = |v: u32| {
                if types.0[t].size == 2 {
                    i64::from(v as i16)
                } else {
                    i64::from(v as i32)
                }
            };
            let v = match op.as_str() {
                "+" => av.wrapping_add(bv),
                "-" => av.wrapping_sub(bv),
                "*" => av.wrapping_mul(bv),
                "/" if bv != 0 => {
                    if signed {
                        (sign(av) / sign(bv)) as u32
                    } else {
                        av / bv
                    }
                }
                "%" if bv != 0 => {
                    if signed {
                        (sign(av) % sign(bv)) as u32
                    } else {
                        av % bv
                    }
                }
                "&" => av & bv,
                "|" => av | bv,
                "^" => av ^ bv,
                "<<" if bv < 32 => av << bv,
                ">>" if bv < 32 => {
                    if signed {
                        (sign(av) >> bv) as u32
                    } else {
                        av >> bv
                    }
                }
                "==" => u32::from(av == bv),
                "!=" => u32::from(av != bv),
                "<" => u32::from(if signed { sign(av) < sign(bv) } else { av < bv }),
                "<=" => u32::from(if signed {
                    sign(av) <= sign(bv)
                } else {
                    av <= bv
                }),
                ">" => u32::from(if signed { sign(av) > sign(bv) } else { av > bv }),
                ">=" => u32::from(if signed {
                    sign(av) >= sign(bv)
                } else {
                    av >= bv
                }),
                "&&" => u32::from(av != 0 && bv != 0),
                "||" => u32::from(av != 0 || bv != 0),
                "," => bv,
                _ => return Err(format!("not a supported constant operation '{op}'")),
            };
            let result = if matches!(
                op.as_str(),
                "==" | "!=" | "<" | "<=" | ">" | ">=" | "&&" | "||"
            ) {
                I16
            } else {
                t
            };
            (truncate(v, result), result)
        }
        _ => return Err("initializer/extent requires a constant expression".into()),
    })
}

fn constant_type(
    e: &Expr,
    types: &Types,
    names: &HashMap<String, (u32, Ty)>,
) -> Result<Ty, String> {
    Ok(match e {
        Expr::Number(_, ty) | Expr::Cast(ty, _) | Expr::Init(ty, _) => *ty,
        Expr::Name(name) => {
            names
                .get(name)
                .ok_or_else(|| format!("unknown constant '{name}'"))?
                .1
        }
        Expr::SizeType(_) | Expr::SizeValue(_) => U16,
        Expr::Unary(op, value) => {
            if op == "!" {
                I16
            } else {
                types.promote(constant_type(value, types, names)?)
            }
        }
        Expr::Conditional(_, a, b) => types.common(
            constant_type(a, types, names)?,
            constant_type(b, types, names)?,
        ),
        Expr::Binary(op, a, b) => match op.as_str() {
            "==" | "!=" | "<" | "<=" | ">" | ">=" | "&&" | "||" => I16,
            "<<" | ">>" => types.promote(constant_type(a, types, names)?),
            "," => constant_type(b, types, names)?,
            _ => types.common(
                constant_type(a, types, names)?,
                constant_type(b, types, names)?,
            ),
        },
        _ => return Err("cannot determine constant expression type".into()),
    })
}
