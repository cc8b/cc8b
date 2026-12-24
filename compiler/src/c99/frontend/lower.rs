use super::*;
use ir::{Address, Binary, Inst, Local, Unary, ValueId};

#[derive(Clone)]
struct Binding {
    ty: Ty,
    address: Address,
}
#[derive(Clone, Copy)]
struct Value {
    id: ValueId,
    ty: Ty,
}

fn predicate(expr: &Expr) -> bool {
    match expr {
        Expr::Unary(op, _) => op == "!",
        Expr::Binary(op, _, _) => matches!(
            op.as_str(),
            "==" | "!=" | "<" | "<=" | ">" | ">=" | "&&" | "||"
        ),
        _ => false,
    }
}

#[derive(Clone)]
struct Place {
    address: ValueId,
    ty: Ty,
    bits: Option<(u8, u8)>,
}
struct Environment {
    types: Types,
    constants: HashMap<String, (u32, Ty)>,
    declarations: Vec<Decl>,
    globals: HashMap<String, Binding>,
    signatures: HashMap<String, (Ty, Vec<Ty>)>,
    objects: Vec<ir::Object>,
    unique: usize,
}

fn video_intrinsic(name: &str) -> Option<bool> {
    match name {
        "__cc8b_vram_copy" => Some(false),
        "__cc8b_vram_fill" => Some(true),
        _ => None,
    }
}

fn bcd_intrinsic(name: &str) -> Option<(u8, Ty)> {
    match name {
        "__cc8b_bcd_add8" => Some((1, U8)),
        "__cc8b_bcd_add16" => Some((2, U16)),
        "__cc8b_bcd_add24" => Some((3, U32)),
        "__cc8b_bcd_add32" => Some((4, U32)),
        _ => None,
    }
}

pub(super) fn lower(unit: Unit, roots: &[String]) -> Result<ir::Program, String> {
    let mut env = Environment {
        types: unit.types,
        constants: unit.constants,
        declarations: unit.globals.clone(),
        globals: HashMap::new(),
        signatures: HashMap::new(),
        objects: Vec::new(),
        unique: 0,
    };
    for d in &unit.globals {
        env.globals.insert(
            d.name.clone(),
            Binding {
                ty: d.ty,
                address: Address::Global(d.name.clone()),
            },
        );
    }
    for f in &unit.functions {
        if let Some(fill) = video_intrinsic(&f.name) {
            let int = |ty: Ty, expected: Ty| {
                matches!(env.types.0[ty].kind, Kind::Integer { boolean: false, .. })
                    && env.types.value(ty) == env.types.value(expected)
            };
            let valid = match f.params.as_slice() {
                [bank, offset, src, count] => {
                    int(bank.ty, U8)
                        && int(offset.ty, U16)
                        && int(count.ty, U8)
                        && if fill {
                            int(src.ty, U8)
                        } else {
                            matches!(env.types.0[src.ty].kind, Kind::Pointer(t) if int(t, U8))
                        }
                }
                _ => false,
            };
            if f.body.is_some() || f.result != VOID || !valid {
                return Err(format!(
                    "'{}' is a reserved video intrinsic; use its cc8b_video.h declaration",
                    f.name
                ));
            }
        }
        if let Some((_, ty)) = bcd_intrinsic(&f.name) {
            let valid = |actual: Ty| {
                matches!(env.types.0[actual].kind, Kind::Integer { .. })
                    && env.types.value(actual) == env.types.value(ty)
            };
            if f.body.is_some()
                || !valid(f.result)
                || f.params.len() != 2
                || f.params.iter().any(|p| !valid(p.ty))
            {
                return Err(format!(
                    "'{}' is a reserved BCD intrinsic; use its cc8b.h declaration",
                    f.name
                ));
            }
        }
        env.signatures.insert(
            f.name.clone(),
            (f.result, f.params.iter().map(|p| p.ty).collect()),
        );
    }
    for d in &unit.globals {
        env.object(d.name.clone(), d)?;
    }
    let mut functions = Vec::new();
    for f in unit.functions.iter().filter(|f| f.body.is_some()) {
        let function = FunctionLower::new(&mut env, f)?
            .lower(f.body.as_ref().unwrap())
            .map_err(|e| format!("{}: {e}", f.name))?;
        functions.push(function);
    }
    let roots = if !roots.is_empty() {
        roots.to_vec()
    } else if functions.iter().any(|f| f.name == "main") {
        vec!["main".into()]
    } else {
        functions.iter().map(|f| f.name.clone()).collect()
    };
    Ok(ir::Program {
        objects: env.objects,
        functions,
        roots,
    })
}
impl Environment {
    fn supported(&self, ty: Ty) -> Result<(), String> {
        match &self.types.0[ty].kind {
            Kind::Integer { .. } if self.types.0[ty].size > 4 => {
                Err("64-bit integers are not enabled in the native compiler".into())
            }
            Kind::Array { element, .. } => self.supported(*element),
            Kind::Struct(fields) => {
                for f in fields {
                    self.supported(f.ty)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    fn constant(&self, e: &Expr) -> Result<(u32, Ty), String> {
        syntax::constant(e, &self.types, &self.constants, &self.declarations)
    }
    fn string(&mut self, bytes: &[u8]) -> String {
        if let Some(o) = self
            .objects
            .iter()
            .find(|o| o.name.starts_with("__c_string_") && o.data == bytes)
        {
            return o.name.clone();
        }
        let name = format!("__c_string_{}", self.unique);
        self.unique += 1;
        self.objects.push(ir::Object {
            placement: ir::ObjectPlacement::Default,
            name: name.clone(),
            data: bytes.to_vec(),
            relocations: Vec::new(),
            read_only: true,
            alignment: 1,
        });
        name
    }
    fn constant_address(&mut self, e: &Expr) -> Result<(String, i16), String> {
        match e {
            Expr::String(bytes) => Ok((self.string(bytes), 0)),
            Expr::Name(name) => match self.globals.get(name) {
                Some(Binding {
                    address: Address::Global(symbol),
                    ..
                }) => Ok((symbol.clone(), 0)),
                _ => Err(format!("unknown address constant '{name}'")),
            },
            Expr::Unary(op, e) if op == "&" => self.constant_address(e),
            Expr::Cast(_, e) => self.constant_address(e),
            Expr::Index(base, index) => {
                let ty = self.global_type(base)?;
                let element = match self.types.0[ty].kind {
                    Kind::Array { element, .. } | Kind::Pointer(element) => element,
                    _ => return Err("index of nonarray address constant".into()),
                };
                let n = self.constant(index)?.0;
                let (symbol, offset) = self.constant_address(base)?;
                Ok((
                    symbol,
                    offset.wrapping_add(
                        (n.wrapping_mul(u32::from(self.types.0[element].size))) as i16,
                    ),
                ))
            }
            Expr::Member(base, name, false) => {
                let ty = self.global_type(base)?;
                let field = self.types.field(ty, name)?;
                let (symbol, offset) = self.constant_address(base)?;
                Ok((symbol, offset.wrapping_add(field.offset as i16)))
            }
            Expr::Binary(op, base, index) if op == "+" || op == "-" => {
                let ty = self.global_type(base)?;
                let scale = match self.types.0[ty].kind {
                    Kind::Array { element, .. } | Kind::Pointer(element) => {
                        self.types.0[element].size
                    }
                    _ => 1,
                };
                let n = self.constant(index)?.0 as i16;
                let (symbol, offset) = self.constant_address(base)?;
                let delta = n.wrapping_mul(scale as i16);
                Ok((
                    symbol,
                    if op == "+" {
                        offset.wrapping_add(delta)
                    } else {
                        offset.wrapping_sub(delta)
                    },
                ))
            }
            _ => Err("not a link-time address constant".into()),
        }
    }
    fn global_type(&self, e: &Expr) -> Result<Ty, String> {
        match e {
            Expr::Name(n) => self
                .globals
                .get(n)
                .map(|b| b.ty)
                .ok_or_else(|| format!("unknown object '{n}'")),
            Expr::Cast(t, _) => Ok(*t),
            Expr::Index(b, _) => match self.types.0[self.global_type(b)?].kind {
                Kind::Array { element, .. } | Kind::Pointer(element) => Ok(element),
                _ => Err("not an array".into()),
            },
            Expr::Member(b, n, false) => Ok(self.types.field(self.global_type(b)?, n)?.ty),
            Expr::Unary(op, e) if op == "&" => self.global_type(e),
            _ => Err("unknown constant address type".into()),
        }
    }
    fn object(&mut self, name: String, decl: &Decl) -> Result<(), String> {
        let ty = decl.ty;
        self.supported(ty)?;
        let size = self.types.0[ty].size;
        if size == 0 {
            return Err(format!("zero/incomplete object '{name}'"));
        }
        let mut obj = ir::Object {
            placement: decl.placement,
            name,
            data: vec![0; usize::from(size)],
            relocations: Vec::new(),
            read_only: self.types.readonly(ty),
            alignment: 1,
        };
        if let Some(init) = &decl.init {
            self.object_init(&mut obj, 0, ty, None, init)?;
        }
        obj.validate_placement()?;
        self.objects.push(obj);
        Ok(())
    }
    fn object_init(
        &mut self,
        obj: &mut ir::Object,
        offset: u16,
        ty: Ty,
        bits: Option<(u8, u8)>,
        init: &Initializer,
    ) -> Result<(), String> {
        let init = init.for_object(&self.types, ty)?;
        if let Initializer::List(items) = init {
            let mut cursor = initializer::Cursor::new(&self.types, ty);
            for (path, value) in items {
                let child = cursor.select(
                    &mut initializer::Static::new(&self.types, &self.declarations),
                    path,
                    value,
                )?;
                self.object_init(obj, offset + child.offset, child.ty, child.bits, value)?;
            }
            return Ok(());
        }
        let Initializer::Expr(e) = init else {
            unreachable!()
        };
        if let (Kind::Array { element, .. }, Expr::String(bytes)) = (&self.types.0[ty].kind, &**e) {
            if self.types.0[*element].size != 1 {
                return Err("string needs a byte array".into());
            }
            let count = bytes.len().min(usize::from(self.types.0[ty].size));
            obj.data[usize::from(offset)..usize::from(offset) + count]
                .copy_from_slice(&bytes[..count]);
            return Ok(());
        }
        if matches!(self.types.0[ty].kind, Kind::Pointer(_)) {
            if let Ok((value, _)) = self.constant(e) {
                if value > 65535 {
                    return Err("pointer constant exceeds native address space".into());
                }
                put_integer(&mut obj.data, offset, 2, value);
            } else {
                let (symbol, addend) = self.constant_address(e)?;
                obj.relocations.push(ir::Relocation {
                    offset,
                    symbol,
                    addend,
                });
            }
            return Ok(());
        }
        let (v, from) = self.constant(e)?;
        let v = constant_convert(&self.types, v, from, ty);
        if let Some((shift, width)) = bits {
            let mask = ((1u16 << width) - 1) as u8;
            let byte = &mut obj.data[usize::from(offset)];
            *byte = (*byte & !(mask << shift)) | (((v as u8) & mask) << shift);
        } else {
            put_integer(&mut obj.data, offset, self.types.0[ty].size, v);
        }
        Ok(())
    }
}
fn put_integer(bytes: &mut [u8], offset: u16, size: u16, value: u32) {
    for i in 0..usize::from(size) {
        bytes[usize::from(offset) + i] = if i < 4 { (value >> (8 * i)) as u8 } else { 0 };
    }
}
fn constant_convert(types: &Types, v: u32, from: Ty, to: Ty) -> u32 {
    if types.boolean(to) {
        return u32::from(v != 0);
    }
    let v = if types.signed(from) && types.0[from].size < types.0[to].size {
        match types.0[from].size {
            1 => v as i8 as i32 as u32,
            2 => v as i16 as i32 as u32,
            _ => v,
        }
    } else {
        v
    };
    match types.0[to].size {
        1 => v & 255,
        2 => v & 65535,
        _ => v,
    }
}
struct FunctionLower<'a> {
    env: &'a mut Environment,
    function: ir::Function,
    result: Ty,
    scopes: Vec<HashMap<String, Binding>>,
    next_label: usize,
    breaks: Vec<usize>,
    continues: Vec<usize>,
    switches: Vec<Vec<(Option<u32>, usize)>>,
}

impl initializer::Context for FunctionLower<'_> {
    fn types(&self) -> &Types {
        &self.env.types
    }

    fn expression_type(&mut self, expr: &Expr) -> Result<Option<Ty>, String> {
        self.typeof_expr(expr).map(Some)
    }
}

impl<'a> FunctionLower<'a> {
    fn new(env: &'a mut Environment, source: &Function) -> Result<Self, String> {
        env.supported(source.result)?;
        let return_type = if source.result == VOID {
            None
        } else {
            Some(env.types.value(source.result))
        };
        let mut this = Self {
            env,
            function: ir::Function {
                name: source.name.clone(),
                params: Vec::new(),
                return_type,
                locals: Vec::new(),
                values: Vec::new(),
                instructions: Vec::new(),
            },
            result: source.result,
            scopes: vec![HashMap::new()],
            next_label: 0,
            breaks: Vec::new(),
            continues: Vec::new(),
            switches: Vec::new(),
        };
        for param in &source.params {
            let id = this.local(param.name.clone(), param.ty)?;
            this.function.params.push(id);
        }
        Ok(this)
    }
    fn lower(mut self, body: &Stmt) -> Result<ir::Function, String> {
        self.statement(body)?;
        if self.result == VOID {
            self.emit(Inst::Return(None));
        } else {
            let zero = self.number(0, self.result);
            self.emit(Inst::Return(Some(zero.id)));
        }
        Ok(self.function)
    }
    fn emit(&mut self, i: Inst) {
        self.function.instructions.push(i);
    }
    fn temp(&mut self, ty: Ty) -> Value {
        let id = self.function.values.len();
        self.function.values.push(self.env.types.value(ty));
        Value { id, ty }
    }
    fn number(&mut self, value: u32, ty: Ty) -> Value {
        let v = self.temp(ty);
        self.emit(Inst::Const { dst: v.id, value });
        v
    }
    fn label(&mut self) -> usize {
        let n = self.next_label;
        self.next_label += 1;
        n
    }
    fn binding(&self, name: &str) -> Result<Binding, String> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.get(name))
            .or_else(|| self.env.globals.get(name))
            .cloned()
            .ok_or_else(|| format!("unknown object '{name}'"))
    }
    fn local(&mut self, name: String, ty: Ty) -> Result<usize, String> {
        self.env.supported(ty)?;
        let size = self.env.types.0[ty].size;
        if size == 0 {
            return Err(format!("incomplete local '{name}'"));
        }
        let id = self.function.locals.len();
        self.function.locals.push(Local {
            name: name.clone(),
            size,
            alignment: 1,
            volatile: self.env.types.contains_volatile(ty),
        });
        self.scopes.last_mut().unwrap().insert(
            name,
            Binding {
                ty,
                address: Address::Local(id),
            },
        );
        Ok(id)
    }
    fn address(&mut self, address: Address) -> ValueId {
        let dst = self.temp(U16).id;
        self.emit(Inst::Address { dst, address });
        dst
    }
    fn offset(&mut self, address: ValueId, offset: u16) -> ValueId {
        if offset == 0 {
            return address;
        }
        let rhs = self.number(u32::from(offset), U16);
        let dst = self.temp(U16);
        self.emit(Inst::Binary {
            dst: dst.id,
            op: Binary::Add,
            lhs: address,
            rhs: rhs.id,
        });
        dst.id
    }
    fn cast(&mut self, value: Value, ty: Ty) -> Result<Value, String> {
        if value.ty == VOID || ty == VOID {
            return if ty == VOID {
                Ok(Value {
                    id: usize::MAX,
                    ty: VOID,
                })
            } else {
                Err("void value in expression".into())
            };
        }
        if self.env.types.0[ty].size > 4 && self.env.types.scalar(ty) {
            return Err("integer widths beyond32bits are unsupported".into());
        }
        let src = self.env.types.value(value.ty);
        let dst = self.env.types.value(ty);
        if !self.env.types.scalar(value.ty) || !self.env.types.scalar(ty) {
            if src.size != dst.size {
                return Err("incompatible aggregate conversion".into());
            }
            return Ok(Value { id: value.id, ty });
        }
        if src == dst && (!self.env.types.boolean(ty) || self.env.types.boolean(value.ty)) {
            return Ok(Value { id: value.id, ty });
        }
        let out = self.temp(ty);
        self.emit(Inst::Cast {
            dst: out.id,
            src: value.id,
            boolean: self.env.types.boolean(ty),
        });
        Ok(out)
    }
    /// Conditions need control flow, not a stored C `int` containing 0 or 1.
    /// Preserve the exact order and short-circuit boundaries of calls,
    /// volatile reads and other expressions.
    fn branch(&mut self, e: &Expr, yes: ir::Label, no: ir::Label) -> Result<(), String> {
        match e {
            Expr::Unary(op, value) if op == "!" => self.branch(value, no, yes),
            // Both predicate arms produce int 0 or 1, so the conditional
            // needs no conversion or shared result slot. Only the selected
            // arm executes, and it can branch straight to the user's targets.
            Expr::Conditional(test, a, b) if predicate(a) && predicate(b) => {
                let left = self.label();
                let right = self.label();
                self.branch(test, left, right)?;
                self.emit(Inst::Label(left));
                self.branch(a, yes, no)?;
                self.emit(Inst::Label(right));
                self.branch(b, yes, no)
            }
            Expr::Binary(op, left, right) if op == "&&" || op == "||" => {
                let next = self.label();
                if op == "&&" {
                    self.branch(left, next, no)?;
                } else {
                    self.branch(left, yes, next)?;
                }
                self.emit(Inst::Label(next));
                self.branch(right, yes, no)
            }
            _ => {
                let value = self.expression(e)?;
                if !matches!(
                    self.env.types.0[value.ty].kind,
                    Kind::Integer { .. } | Kind::Pointer(_)
                ) {
                    return Err("condition requires a scalar value".into());
                }
                self.emit(Inst::Branch {
                    condition: value.id,
                    yes,
                    no,
                });
                Ok(())
            }
        }
    }
    fn load(&mut self, place: Place) -> Result<Value, String> {
        self.env.supported(place.ty)?;
        if let Kind::Array { element, .. } = self.env.types.0[place.ty].kind {
            let ty = self.env.types.pointer(element);
            return Ok(Value {
                id: place.address,
                ty,
            });
        }
        if let Some((shift, width)) = place.bits {
            let raw = self.temp(U8);
            self.emit(Inst::Load {
                dst: raw.id,
                address: place.address,
                volatile: self.env.types.0[place.ty].volatile,
            });
            let mut value = raw;
            if shift != 0 {
                let n = self.number(u32::from(shift), U8);
                let dst = self.temp(U8);
                self.emit(Inst::Binary {
                    dst: dst.id,
                    op: Binary::Shr,
                    lhs: value.id,
                    rhs: n.id,
                });
                value = dst;
            }
            let mask = self.number((1u32 << width) - 1, U8);
            let dst = self.temp(U8);
            self.emit(Inst::Binary {
                dst: dst.id,
                op: Binary::And,
                lhs: value.id,
                rhs: mask.id,
            });
            return self.field_value(dst, place.ty, width);
        }
        let v = self.temp(place.ty);
        self.emit(Inst::Load {
            dst: v.id,
            address: place.address,
            volatile: self.env.types.0[place.ty].volatile,
        });
        Ok(v)
    }
    fn field_value(&mut self, value: Value, ty: Ty, width: u8) -> Result<Value, String> {
        if self.env.types.signed(ty) && width < 8 {
            let count = self.number(u32::from(8 - width), U8);
            let shifted = self.temp(U8);
            self.emit(Inst::Binary {
                dst: shifted.id,
                op: Binary::Shl,
                lhs: value.id,
                rhs: count.id,
            });
            let signed = self.cast(shifted, I8)?;
            let result = self.temp(I8);
            self.emit(Inst::Binary {
                dst: result.id,
                op: Binary::Shr,
                lhs: signed.id,
                rhs: count.id,
            });
            self.cast(result, ty)
        } else {
            self.cast(value, ty)
        }
    }
    fn store(&mut self, place: &Place, value: Value) -> Result<Value, String> {
        let value = self.cast(value, place.ty)?;
        if let Some((shift, width)) = place.bits {
            let value = self.cast(value, U8)?;
            let mask = (1u32 << width) - 1;
            let m = self.number(mask, U8);
            let reduced = self.temp(U8);
            self.emit(Inst::Binary {
                dst: reduced.id,
                op: Binary::And,
                lhs: value.id,
                rhs: m.id,
            });
            let shifted = if shift == 0 {
                reduced
            } else {
                let n = self.number(u32::from(shift), U8);
                let out = self.temp(U8);
                self.emit(Inst::Binary {
                    dst: out.id,
                    op: Binary::Shl,
                    lhs: reduced.id,
                    rhs: n.id,
                });
                out
            };
            // Reload the allocation unit after RHS effects, preserving adjacent
            // fields even if a called function changed one of them.
            let old = self.temp(U8);
            self.emit(Inst::Load {
                dst: old.id,
                address: place.address,
                volatile: self.env.types.0[place.ty].volatile,
            });
            let keep = self.number(255 ^ (mask << shift), U8);
            let cleared = self.temp(U8);
            self.emit(Inst::Binary {
                dst: cleared.id,
                op: Binary::And,
                lhs: old.id,
                rhs: keep.id,
            });
            let merged = self.temp(U8);
            self.emit(Inst::Binary {
                dst: merged.id,
                op: Binary::Or,
                lhs: cleared.id,
                rhs: shifted.id,
            });
            self.emit(Inst::Store {
                address: place.address,
                src: merged.id,
                volatile: self.env.types.0[place.ty].volatile,
            });
            return self.field_value(reduced, place.ty, width);
        }
        self.emit(Inst::Store {
            address: place.address,
            src: value.id,
            volatile: self.env.types.0[place.ty].volatile,
        });
        Ok(value)
    }
    /// A member lvalue inherits its enclosing aggregate's qualifiers. Array
    /// qualification reaches elements when the array decays to a pointer;
    /// pointer members themselves are qualified, never their pointees.
    fn qualified_subobject(
        &mut self,
        ty: Ty,
        constant: bool,
        volatile: bool,
    ) -> Result<Ty, String> {
        let constant = constant || self.env.types.0[ty].constant;
        let volatile = volatile || self.env.types.0[ty].volatile;
        if !constant && !volatile {
            return Ok(ty);
        }
        let ty = if let Kind::Array { element, count } = self.env.types.0[ty].kind {
            let element = self.qualified_subobject(element, constant, volatile)?;
            self.env.types.array(element, count)?
        } else {
            ty
        };
        Ok(self.env.types.qualified(ty, constant, volatile))
    }
    fn member(&mut self, parent: Ty, name: &str) -> Result<Field, String> {
        let mut field = self.env.types.field(parent, name)?;
        let qualifiers = &self.env.types.0[parent];
        field.ty = self.qualified_subobject(field.ty, qualifiers.constant, qualifiers.volatile)?;
        Ok(field)
    }
    /// Resolve a run of embedded members before emitting address arithmetic.
    /// Each dot contributes a constant displacement and inherits the parent
    /// qualifiers. An arrow evaluates its pointer once and starts a new base.
    fn member_path(
        &mut self,
        base: &Expr,
        name: &str,
        arrow: bool,
    ) -> Result<(ValueId, Field), String> {
        let (address, parent, offset) = if arrow {
            let pointer = self.expression(base)?;
            let Kind::Pointer(ty) = self.env.types.0[pointer.ty].kind else {
                return Err("arrow on nonpointer".into());
            };
            (pointer.id, ty, 0)
        } else if let Expr::Member(object, member, indirect) = base {
            let (address, field) = self.member_path(object, member, *indirect)?;
            (address, field.ty, field.offset)
        } else {
            let place = self.place(base)?;
            (place.address, place.ty, 0)
        };
        let mut field = self.member(parent, name)?;
        field.offset = offset
            .checked_add(field.offset)
            .ok_or("member offset exceeds the address space")?;
        Ok((address, field))
    }
    fn require_modifiable(&self, place: &Place) -> Result<(), String> {
        fn contains_const(types: &Types, ty: Ty) -> bool {
            types.0[ty].constant
                || match &types.0[ty].kind {
                    Kind::Struct(fields) => {
                        fields.iter().any(|field| contains_const(types, field.ty))
                    }
                    Kind::Array { element, .. } => contains_const(types, *element),
                    _ => false,
                }
        }
        if contains_const(&self.env.types, place.ty) {
            Err("assignment to const-qualified object".into())
        } else {
            Ok(())
        }
    }
    fn place(&mut self, e: &Expr) -> Result<Place, String> {
        match e {
            Expr::Name(name) => {
                let b = self.binding(name)?;
                let address = self.address(b.address);
                Ok(Place {
                    address,
                    ty: b.ty,
                    bits: None,
                })
            }
            Expr::Unary(op, x) if op == "*" => {
                let value = self.expression(x)?;
                if let Kind::Pointer(ty) = self.env.types.0[value.ty].kind {
                    Ok(Place {
                        address: value.id,
                        ty,
                        bits: None,
                    })
                } else {
                    Err("dereference of nonpointer".into())
                }
            }
            Expr::Index(base, index) => {
                let a = self.expression(base)?;
                let i = self.expression(index)?;
                let ptr = self.arithmetic("+", a, i)?;
                let ty = match self.env.types.0[ptr.ty].kind {
                    Kind::Pointer(t) => t,
                    _ => return Err("index of nonpointer".into()),
                };
                Ok(Place {
                    address: ptr.id,
                    ty,
                    bits: None,
                })
            }
            Expr::Member(base, name, arrow) => {
                let (base, field) = self.member_path(base, name, *arrow)?;
                let address = self.offset(base, field.offset);
                Ok(Place {
                    address,
                    ty: field.ty,
                    bits: field.bits,
                })
            }
            Expr::Init(..) | Expr::Call(..) | Expr::Conditional(..) => {
                let v = self.expression(e)?;
                let address = self.address(Address::Value(v.id));
                Ok(Place {
                    address,
                    ty: v.ty,
                    bits: None,
                })
            }
            _ => Err("expression is not an addressable object".into()),
        }
    }
    fn initialized_type(&mut self, ty: Ty, init: &Initializer) -> Result<Ty, String> {
        match initializer::inferred_array(self, ty, init)? {
            Some((element, count)) => self.env.types.array(element, count),
            None => Ok(ty),
        }
    }
    fn typeof_expr(&mut self, e: &Expr) -> Result<Ty, String> {
        Ok(match e {
            Expr::Number(_, t) | Expr::Cast(t, _) => *t,
            Expr::Init(t, init) => self.initialized_type(*t, init)?,
            Expr::Name(n) => {
                if let Some((_, t)) = self.env.constants.get(n) {
                    *t
                } else {
                    self.binding(n)?.ty
                }
            }
            Expr::String(bytes) => self.env.types.array(
                I8,
                u16::try_from(bytes.len()).map_err(|_| "string too long")?,
            )?,
            Expr::SizeType(_) | Expr::SizeValue(_) => U16,
            Expr::Call(fun, _) => {
                if let Expr::Name(name) = &**fun {
                    self.env
                        .signatures
                        .get(name)
                        .map(|s| s.0)
                        .ok_or_else(|| format!("unknown function '{name}'"))?
                } else {
                    return Err("indirect calls unsupported".into());
                }
            }
            Expr::Unary(op, x) => {
                let t = self.typeof_expr(x)?;
                match op.as_str() {
                    "&" => self.env.types.pointer(t),
                    "*" => match self.env.types.0[t].kind {
                        Kind::Pointer(p) => p,
                        _ => return Err("dereference of nonpointer".into()),
                    },
                    "!" => I16,
                    "++" | "--" => t,
                    _ => self.env.types.promote(t),
                }
            }
            Expr::Post(_, x) => self.typeof_expr(x)?,
            Expr::Index(x, _) => {
                let t = self.typeof_expr(x)?;
                match self.env.types.0[t].kind {
                    Kind::Pointer(p) | Kind::Array { element: p, .. } => p,
                    _ => return Err("index of nonarray".into()),
                }
            }
            Expr::Member(x, name, arrow) => {
                let mut t = self.typeof_expr(x)?;
                if *arrow {
                    t = match self.env.types.0[t].kind {
                        Kind::Pointer(p) => p,
                        _ => return Err("arrow of nonpointer".into()),
                    };
                }
                self.member(t, name)?.ty
            }
            Expr::Conditional(_, a, b) => {
                let mut a = self.typeof_expr(a)?;
                let mut b = self.typeof_expr(b)?;
                if let Kind::Array { element, .. } = self.env.types.0[a].kind {
                    a = self.env.types.pointer(element);
                }
                if let Kind::Array { element, .. } = self.env.types.0[b].kind {
                    b = self.env.types.pointer(element);
                }
                if a == VOID || b == VOID {
                    VOID
                } else if !self.env.types.scalar(a)
                    || matches!(self.env.types.0[a].kind, Kind::Pointer(_))
                {
                    a
                } else if matches!(self.env.types.0[b].kind, Kind::Pointer(_)) {
                    b
                } else {
                    self.env.types.common(a, b)
                }
            }
            Expr::Binary(op, a, b) => {
                let at = self.typeof_expr(a)?;
                let bt = self.typeof_expr(b)?;
                match op.as_str() {
                    "," => bt,
                    "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>=" => {
                        at
                    }
                    _ if predicate(e) => I16,
                    "<<" | ">>" => self.env.types.promote(at),
                    "+" | "-" if matches!(self.env.types.0[at].kind, Kind::Pointer(_)) => at,
                    "+" if matches!(self.env.types.0[bt].kind, Kind::Pointer(_)) => bt,
                    _ => self.env.types.common(at, bt),
                }
            }
        })
    }
    fn arithmetic(&mut self, op: &str, a: Value, b: Value) -> Result<Value, String> {
        if matches!(op, "+" | "-") {
            let ap = if let Kind::Pointer(p) = self.env.types.0[a.ty].kind {
                Some(p)
            } else {
                None
            };
            let bp = if let Kind::Pointer(p) = self.env.types.0[b.ty].kind {
                Some(p)
            } else {
                None
            };
            if let (Some(p), None) = (ap, bp) {
                let n = self.cast(b, U16)?;
                let size = self.number(u32::from(self.env.types.0[p].size), U16);
                let scaled = self.temp(U16);
                self.emit(Inst::Binary {
                    dst: scaled.id,
                    op: Binary::Mul,
                    lhs: n.id,
                    rhs: size.id,
                });
                let out = self.temp(a.ty);
                self.emit(Inst::Binary {
                    dst: out.id,
                    op: if op == "+" { Binary::Add } else { Binary::Sub },
                    lhs: a.id,
                    rhs: scaled.id,
                });
                return Ok(out);
            }
            if ap.is_none() && bp.is_some() && op == "+" {
                return self.arithmetic(op, b, a);
            }
            if let (Some(p), Some(_)) = (ap, bp) {
                if op != "-" {
                    return Err("cannot add pointers".into());
                }
                let a = self.cast(a, I16)?;
                let b = self.cast(b, I16)?;
                let diff = self.temp(I16);
                self.emit(Inst::Binary {
                    dst: diff.id,
                    op: Binary::Sub,
                    lhs: a.id,
                    rhs: b.id,
                });
                let size = self.number(u32::from(self.env.types.0[p].size), I16);
                let out = self.temp(I16);
                self.emit(Inst::Binary {
                    dst: out.id,
                    op: Binary::Div,
                    lhs: diff.id,
                    rhs: size.id,
                });
                return Ok(out);
            }
        }
        let bin = match op {
            "+" => Binary::Add,
            "-" => Binary::Sub,
            "*" => Binary::Mul,
            "/" => Binary::Div,
            "%" => Binary::Mod,
            "&" => Binary::And,
            "|" => Binary::Or,
            "^" => Binary::Xor,
            "<<" => Binary::Shl,
            ">>" => Binary::Shr,
            "==" => Binary::Eq,
            "!=" => Binary::Ne,
            "<" => Binary::Lt,
            "<=" => Binary::Le,
            ">" => Binary::Gt,
            ">=" => Binary::Ge,
            _ => return Err(format!("unknown binary operation '{op}'")),
        };
        let comparison = matches!(
            bin,
            Binary::Eq | Binary::Ne | Binary::Lt | Binary::Le | Binary::Gt | Binary::Ge
        );
        let shift = matches!(bin, Binary::Shl | Binary::Shr);
        let ty = if shift {
            self.env.types.promote(a.ty)
        } else if matches!(self.env.types.0[a.ty].kind, Kind::Pointer(_))
            || matches!(self.env.types.0[b.ty].kind, Kind::Pointer(_))
        {
            U16
        } else {
            self.env.types.common(a.ty, b.ty)
        };
        let a = self.cast(a, ty)?;
        let b = if shift {
            let p = self.env.types.promote(b.ty);
            self.cast(b, p)?
        } else {
            self.cast(b, ty)?
        };
        let out = self.temp(if comparison { I16 } else { ty });
        self.emit(Inst::Binary {
            dst: out.id,
            op: bin,
            lhs: a.id,
            rhs: b.id,
        });
        Ok(out)
    }
    fn expression(&mut self, e: &Expr) -> Result<Value, String> {
        match e {
            Expr::Number(v, ty) => Ok(self.number(*v, *ty)),
            Expr::Name(name) => {
                if let Some((v, ty)) = self.env.constants.get(name).copied() {
                    Ok(self.number(v, ty))
                } else {
                    let p = self.place(e)?;
                    self.load(p)
                }
            }
            Expr::String(bytes) => {
                let symbol = self.env.string(bytes);
                let id = self.address(Address::Global(symbol));
                let ty = self.env.types.pointer(I8);
                Ok(Value { id, ty })
            }
            Expr::Index(..) | Expr::Member(..) => {
                let p = self.place(e)?;
                self.load(p)
            }
            Expr::SizeType(ty) => Ok(self.number(u32::from(self.env.types.0[*ty].size), U16)),
            Expr::SizeValue(x) => {
                // sizeof never evaluates its operand, including a pointer
                // expression used to select a field. Bitfields have no C
                // object size independent of their containing allocation unit.
                if let Expr::Member(base, name, arrow) = &**x {
                    let mut container = self.typeof_expr(base)?;
                    if *arrow {
                        container = match self.env.types.0[container].kind {
                            Kind::Pointer(p) => p,
                            _ => return Err("arrow of nonpointer".into()),
                        };
                    }
                    if self.env.types.field(container, name)?.bits.is_some() {
                        return Err("cannot apply sizeof to a bitfield".into());
                    }
                }
                let ty = self.typeof_expr(x)?;
                Ok(self.number(u32::from(self.env.types.0[ty].size), U16))
            }
            Expr::Cast(ty, x) => {
                let value = self.expression(x)?;
                self.cast(value, *ty)
            }
            Expr::Init(ty, init) => {
                let ty = self.initialized_type(*ty, init)?;
                let out = self.number(0, ty);
                let address = self.address(Address::Value(out.id));
                self.initialize(
                    Place {
                        address,
                        ty,
                        bits: None,
                    },
                    init,
                )?;
                Ok(out)
            }
            Expr::Call(fun, args) => {
                let Expr::Name(name) = &**fun else {
                    return Err("indirect calls unsupported".into());
                };
                let (result, params) = self
                    .env
                    .signatures
                    .get(name)
                    .cloned()
                    .ok_or_else(|| format!("unknown function '{name}'"))?;
                if params.len() != args.len() {
                    return Err(format!("'{name}' argument count differs"));
                }
                let mut values = Vec::new();
                for (arg, ty) in args.iter().zip(params) {
                    let v = self.expression(arg)?;
                    let v = self.cast(v, ty)?;
                    values.push(v.id);
                }
                let out = if result == VOID {
                    None
                } else {
                    Some(self.temp(result))
                };
                if name == PEEK_FAR {
                    self.emit(Inst::FarLoad {
                        dst: out.expect("validated far load result").id,
                        bank: values[0],
                        offset: values[1],
                    });
                } else if name == POKE_FAR {
                    self.emit(Inst::FarStore {
                        bank: values[0],
                        offset: values[1],
                        src: values[2],
                    });
                } else if let Some(fill) = video_intrinsic(name) {
                    self.emit(Inst::Vram {
                        args: values.try_into().expect("validated video signature"),
                        fill,
                    });
                } else if let Some((bytes, _)) = bcd_intrinsic(name) {
                    self.emit(Inst::BcdAdd {
                        dst: out.expect("validated intrinsic result").id,
                        lhs: values[0],
                        rhs: values[1],
                        bytes,
                    });
                } else {
                    self.emit(Inst::Call {
                        dst: out.map(|v| v.id),
                        function: name.clone(),
                        args: values,
                    });
                }
                Ok(out.unwrap_or(Value {
                    id: usize::MAX,
                    ty: VOID,
                }))
            }
            Expr::Post(op, x) => self.increment(x, op, false),
            Expr::Unary(op, x) => {
                if op == "&" {
                    let p = self.place(x)?;
                    if p.bits.is_some() {
                        return Err("cannot take address of a bitfield".into());
                    }
                    let ty = self.env.types.pointer(p.ty);
                    return Ok(Value { id: p.address, ty });
                }
                if op == "*" {
                    let p = self.place(e)?;
                    return self.load(p);
                }
                if op == "++" || op == "--" {
                    return self.increment(x, op, true);
                }
                let value = self.expression(x)?;
                if op == "!" {
                    let out = self.temp(I16);
                    self.emit(Inst::Unary {
                        dst: out.id,
                        op: Unary::LogicalNot,
                        src: value.id,
                    });
                    return Ok(out);
                }
                let ty = self.env.types.promote(value.ty);
                let value = self.cast(value, ty)?;
                if op == "+" {
                    return Ok(value);
                }
                let out = self.temp(ty);
                self.emit(Inst::Unary {
                    dst: out.id,
                    op: if op == "-" { Unary::Neg } else { Unary::Not },
                    src: value.id,
                });
                Ok(out)
            }
            Expr::Binary(op, a, b) => {
                if op == "," {
                    self.expression(a)?;
                    return self.expression(b);
                }
                if matches!(
                    op.as_str(),
                    "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>="
                ) {
                    let place = self.place(a)?;
                    self.require_modifiable(&place)?;
                    let old = if op != "=" {
                        Some(self.load(place.clone())?)
                    } else {
                        None
                    };
                    let right = self.expression(b)?;
                    let value = if let Some(old) = old {
                        self.arithmetic(&op[..op.len() - 1], old, right)?
                    } else {
                        right
                    };
                    return self.store(&place, value);
                }
                if op == "&&" || op == "||" {
                    let out = self.temp(I16);
                    let yes = self.label();
                    let no = self.label();
                    let end = self.label();
                    self.branch(e, yes, no)?;
                    self.emit(Inst::Label(yes));
                    let v = self.number(1, I16);
                    self.emit(Inst::Copy {
                        dst: out.id,
                        src: v.id,
                    });
                    self.emit(Inst::Jump(end));
                    self.emit(Inst::Label(no));
                    let v = self.number(0, I16);
                    self.emit(Inst::Copy {
                        dst: out.id,
                        src: v.id,
                    });
                    self.emit(Inst::Label(end));
                    return Ok(out);
                }
                let a = self.expression(a)?;
                let b = self.expression(b)?;
                self.arithmetic(op, a, b)
            }
            Expr::Conditional(c, a, b) => {
                let ty = self.typeof_expr(e)?;
                // Comparisons and logical operators already produce exactly
                // 0 or 1. Keep that value in the expression tree instead of
                // adding a branch and a second materialization of the result.
                // The arms still determine the type (e.g. 1UL : 0UL).
                if predicate(c)
                    && matches!(
                        (a.as_ref(), b.as_ref()),
                        (Expr::Number(1, _), Expr::Number(0, _))
                    )
                {
                    let result = self.expression(c)?;
                    return self.cast(result, ty);
                }
                let out = if ty == VOID {
                    None
                } else {
                    Some(self.temp(ty))
                };
                let yes = self.label();
                let no = self.label();
                let end = self.label();
                self.branch(c, yes, no)?;
                self.emit(Inst::Label(yes));
                let v = self.expression(a)?;
                if let Some(out) = out {
                    let v = self.cast(v, ty)?;
                    self.emit(Inst::Copy {
                        dst: out.id,
                        src: v.id,
                    });
                }
                self.emit(Inst::Jump(end));
                self.emit(Inst::Label(no));
                let v = self.expression(b)?;
                if let Some(out) = out {
                    let v = self.cast(v, ty)?;
                    self.emit(Inst::Copy {
                        dst: out.id,
                        src: v.id,
                    });
                }
                self.emit(Inst::Label(end));
                Ok(out.unwrap_or(Value {
                    id: usize::MAX,
                    ty: VOID,
                }))
            }
        }
    }
    fn increment(&mut self, e: &Expr, op: &str, prefix: bool) -> Result<Value, String> {
        let place = self.place(e)?;
        self.require_modifiable(&place)?;
        let old = self.load(place.clone())?;
        let one = self.number(1, I16);
        let value = self.arithmetic(if op == "++" { "+" } else { "-" }, old, one)?;
        let value = self.store(&place, value)?;
        Ok(if prefix { value } else { old })
    }
    fn initialize(&mut self, place: Place, init: &Initializer) -> Result<(), String> {
        let init = init.for_object(&self.env.types, place.ty)?;
        if let Initializer::Expr(e) = init {
            if let (Kind::Array { element, .. }, Expr::String(bytes)) =
                (&self.env.types.0[place.ty].kind, &**e)
            {
                if self.env.types.0[*element].size != 1 {
                    return Err("string initializer requires byte array".into());
                }
                // The aggregate was zero-filled. Copy at most the literal's
                // own length so a wider row cannot read into another object.
                let width = bytes
                    .len()
                    .min(usize::from(self.env.types.0[place.ty].size));
                let ty = self.env.types.array(*element, width as u16)?;
                let symbol = self.env.string(&bytes[..width]);
                let address = self.address(Address::Global(symbol));
                let v = self.temp(ty);
                self.emit(Inst::Load {
                    dst: v.id,
                    address,
                    volatile: false,
                });
                self.emit(Inst::Store {
                    address: place.address,
                    src: v.id,
                    volatile: false,
                });
                return Ok(());
            }
            let value = self.expression(e)?;
            self.store(&place, value)?;
            return Ok(());
        }
        let Initializer::List(items) = init else {
            unreachable!()
        };
        let mut cursor = initializer::Cursor::new(&self.env.types, place.ty);
        for (path, value) in items {
            let field = cursor.select(self, path, value)?;
            let address = self.offset(place.address, field.offset);
            self.initialize(
                Place {
                    address,
                    ty: field.ty,
                    bits: field.bits,
                },
                value,
            )?;
        }
        Ok(())
    }
    fn declaration(&mut self, d: &Decl) -> Result<(), String> {
        if d.static_ {
            let name = format!("__{}_{}_{}", self.function.name, d.name, self.env.unique);
            self.env.unique += 1;
            self.env.object(name.clone(), d)?;
            self.scopes.last_mut().unwrap().insert(
                d.name.clone(),
                Binding {
                    ty: d.ty,
                    address: Address::Global(name),
                },
            );
            return Ok(());
        }
        let ty = match &d.init {
            Some(init) => self.initialized_type(d.ty, init)?,
            None => d.ty,
        };
        let id = self.local(d.name.clone(), ty)?;
        if let Some(init) = &d.init {
            let address = self.address(Address::Local(id));
            if !self.env.types.scalar(ty) {
                let zero = self.number(0, ty);
                self.emit(Inst::Store {
                    address,
                    src: zero.id,
                    volatile: false,
                });
            }
            self.initialize(
                Place {
                    address,
                    ty,
                    bits: None,
                },
                init,
            )?;
        }
        Ok(())
    }
    // Contracts observe ordinary scalar snapshots, never an extra write,
    // function call or volatile access. Inspect the entire predicate first:
    // even an unreachable short-circuit arm must satisfy this small language.
    fn check_contract(&mut self, e: &Expr, budget: &mut usize) -> Result<(), String> {
        *budget = budget
            .checked_sub(1)
            .ok_or("contract predicate is too large")?;
        match e {
            Expr::Number(..) | Expr::Name(_) | Expr::SizeType(_) => {}
            Expr::Member(..) => {
                self.contract_member_type(e, budget)?;
            }
            Expr::Cast(_, value) | Expr::SizeValue(value) => self.check_contract(value, budget)?,
            Expr::Unary(op, value) if matches!(op.as_str(), "+" | "-" | "!" | "~") => {
                self.check_contract(value, budget)?;
            }
            Expr::Binary(op, left, right)
                if matches!(op.as_str(), "+" | "-" | "*" | "/" | "%" | "<<" | ">>"
                    | "&" | "|" | "^" | "==" | "!=" | "<" | "<=" | ">" | ">=" | "&&" | "||") => {
                self.check_contract(left, budget)?;
                self.check_contract(right, budget)?;
            }
            Expr::Conditional(condition, yes, no) => {
                self.check_contract(condition, budget)?;
                self.check_contract(yes, budget)?;
                self.check_contract(no, budget)?;
            }
            _ => return Err("contract predicates require pure scalar expressions; calls, writes and pointer dereferences are not supported".into()),
        }
        let ty = self.typeof_expr(e)?;
        if self.env.types.0[ty].volatile {
            return Err("volatile reads are not allowed in contract predicates".into());
        }
        if !matches!(self.env.types.0[ty].kind, Kind::Integer { .. }) {
            return Err(
                "contract predicates require integer scalars or direct scalar struct members"
                    .into(),
            );
        }
        self.env.supported(ty)
    }

    // A member can inherit volatile from any enclosing aggregate even when
    // the declared field type itself has no qualifier. Do not accept arrows
    // or indexed bases: their validity needs a separate memory proof.
    fn contract_member_type(&mut self, e: &Expr, budget: &mut usize) -> Result<Ty, String> {
        *budget = budget
            .checked_sub(1)
            .ok_or("contract predicate is too large")?;
        let ty = match e {
            Expr::Name(name) => self.binding(name)?.ty,
            Expr::Member(base, name, false) => {
                let parent = self.contract_member_type(base, budget)?;
                self.env.types.field(parent, name)?.ty
            }
            _ => return Err("contract member predicates require a direct struct object, not a pointer or temporary".into()),
        };
        if self.env.types.0[ty].volatile {
            return Err("volatile reads are not allowed in contract predicates".into());
        }
        Ok(ty)
    }

    fn contract(&mut self, kind: ir::ContractKind, e: &Expr, site: u32) -> Result<(), String> {
        if let Expr::Binary(op, left, right) = e {
            if op == "&&" {
                // The first clause must hold before evaluating the second.
                // Separate instructions expose each comparison to analysis;
                // checked builds retain C's left-to-right failure behavior.
                self.contract(kind, left, site)?;
                return self.contract(kind, right, site);
            }
        }
        let condition = self.expression(e)?;
        self.emit(Inst::Contract {
            kind,
            condition: condition.id,
            site,
        });
        Ok(())
    }

    fn statement(&mut self, s: &Stmt) -> Result<(), String> {
        match s {
            Stmt::Empty => {}
            Stmt::Expr(e) => {
                self.expression(e)?;
            }
            Stmt::Contract {
                kind,
                predicate,
                site,
            } => {
                self.check_contract(predicate, &mut 1024)
                    .map_err(|error| format!("contract site {site}: {error}"))?;
                self.contract(*kind, predicate, *site)?;
            }
            Stmt::Decls(ds) => {
                for d in ds {
                    self.declaration(d)?;
                }
            }
            Stmt::Block(list) => {
                self.scopes.push(HashMap::new());
                for s in list {
                    self.statement(s)?;
                }
                self.scopes.pop();
            }
            Stmt::Return(e) => {
                let value = if let Some(e) = e {
                    let v = self.expression(e)?;
                    let v = self.cast(v, self.result)?;
                    if self.result == VOID {
                        None
                    } else {
                        Some(v.id)
                    }
                } else {
                    None
                };
                self.emit(Inst::Return(value));
            }
            Stmt::If(c, a, b) => {
                let yes = self.label();
                let no = self.label();
                let end = self.label();
                self.branch(c, yes, no)?;
                self.emit(Inst::Label(yes));
                self.statement(a)?;
                self.emit(Inst::Jump(end));
                self.emit(Inst::Label(no));
                if let Some(b) = b {
                    self.statement(b)?;
                }
                self.emit(Inst::Label(end));
            }
            Stmt::While(c, body) => {
                let cond = self.label();
                let run = self.label();
                let end = self.label();
                self.breaks.push(end);
                self.continues.push(cond);
                self.emit(Inst::Label(cond));
                self.branch(c, run, end)?;
                self.emit(Inst::Label(run));
                self.statement(body)?;
                self.emit(Inst::Jump(cond));
                self.emit(Inst::Label(end));
                self.breaks.pop();
                self.continues.pop();
            }
            Stmt::Do(body, c) => {
                let run = self.label();
                let cond = self.label();
                let end = self.label();
                self.breaks.push(end);
                self.continues.push(cond);
                self.emit(Inst::Label(run));
                self.statement(body)?;
                self.emit(Inst::Label(cond));
                self.branch(c, run, end)?;
                self.emit(Inst::Label(end));
                self.breaks.pop();
                self.continues.pop();
            }
            Stmt::For(init, c, step, body) => {
                self.scopes.push(HashMap::new());
                self.statement(init)?;
                let cond = self.label();
                let run = self.label();
                let advance = self.label();
                let end = self.label();
                self.breaks.push(end);
                self.continues.push(advance);
                self.emit(Inst::Label(cond));
                if let Some(c) = c {
                    self.branch(c, run, end)?;
                } else {
                    self.emit(Inst::Jump(run));
                }
                self.emit(Inst::Label(run));
                self.statement(body)?;
                self.emit(Inst::Label(advance));
                if let Some(step) = step {
                    self.expression(step)?;
                }
                self.emit(Inst::Jump(cond));
                self.emit(Inst::Label(end));
                self.breaks.pop();
                self.continues.pop();
                self.scopes.pop();
            }
            Stmt::Break => self.emit(Inst::Jump(
                *self.breaks.last().ok_or("break outside loop/switch")?,
            )),
            Stmt::Continue => self.emit(Inst::Jump(
                *self.continues.last().ok_or("continue outside loop")?,
            )),
            Stmt::Switch(e, body) => {
                let mut cases = Vec::new();
                self.collect_cases(body, &mut cases)?;
                let end = self.label();
                let mut targets = Vec::new();
                for case in cases {
                    let label = self.label();
                    targets.push((case, label));
                }
                let value = self.expression(e)?;
                let ty = self.env.types.promote(value.ty);
                let value = self.cast(value, ty)?;
                let default = targets
                    .iter()
                    .find_map(|(case, label)| if case.is_none() { Some(*label) } else { None })
                    .unwrap_or(end);
                for (case, target) in &targets {
                    if let Some(case) = case {
                        let next = self.label();
                        let constant = self.number(*case, ty);
                        let compare = self.arithmetic("==", value, constant)?;
                        self.emit(Inst::Branch {
                            condition: compare.id,
                            yes: *target,
                            no: next,
                        });
                        self.emit(Inst::Label(next));
                    }
                }
                self.emit(Inst::Jump(default));
                self.switches.push(targets);
                self.breaks.push(end);
                self.statement(body)?;
                self.emit(Inst::Label(end));
                self.breaks.pop();
                self.switches.pop();
            }
            Stmt::Case(value) => {
                let value = if let Some(value) = value {
                    Some(self.env.constant(value)?.0)
                } else {
                    None
                };
                let label = self
                    .switches
                    .last()
                    .and_then(|cases| cases.iter().find(|(v, _)| *v == value))
                    .map(|(_, l)| *l)
                    .ok_or("case outside switch")?;
                self.emit(Inst::Label(label));
            }
        }
        Ok(())
    }
    fn collect_cases(&self, s: &Stmt, cases: &mut Vec<Option<u32>>) -> Result<(), String> {
        match s {
            Stmt::Case(e) => {
                let v = if let Some(e) = e {
                    Some(self.env.constant(e)?.0)
                } else {
                    None
                };
                if cases.contains(&v) {
                    return Err("duplicate case/default".into());
                }
                cases.push(v);
            }
            Stmt::Block(list) => {
                for s in list {
                    self.collect_cases(s, cases)?;
                }
            }
            Stmt::If(_, a, b) => {
                self.collect_cases(a, cases)?;
                if let Some(b) = b {
                    self.collect_cases(b, cases)?;
                }
            }
            Stmt::While(_, s) | Stmt::Do(s, _) | Stmt::For(_, _, _, s) => {
                self.collect_cases(s, cases)?
            }
            _ => {}
        }
        Ok(())
    }
}
