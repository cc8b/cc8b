//! Resolve aggregate initializer positions once per brace level. Both the
//! inferred outer bound and the emitted stores must use the same positions.
use super::{Decl, Designator, Expr, Field, Initializer, Kind, Ty, Types};

impl Initializer {
    /// A scalar or a whole character string may be surrounded by braces.
    /// An array of strings still has one initializer per row.
    pub(super) fn for_object(&self, types: &Types, ty: Ty) -> Result<&Self, String> {
        let mut current = self;
        while let Self::List(items) = current {
            let Some((path, value)) = items.first() else {
                break;
            };
            if !types.scalar(ty) {
                if path.is_empty()
                    && items.len() == 1
                    && byte_array(types, ty)
                    && matches!(value, Self::Expr(e) if matches!(&**e, Expr::String(_)))
                {
                    return Ok(value);
                }
                break;
            }
            if !path.is_empty() {
                return Err("designator in scalar initializer".into());
            }
            if items.len() != 1 {
                return Err("excess scalar initializers".into());
            }
            current = value;
        }
        Ok(current)
    }
}

fn byte_array(types: &Types, ty: Ty) -> bool {
    let Kind::Array { element, .. } = types.0[ty].kind else {
        return false;
    };
    types.0[element].size == 1
        && matches!(types.0[element].kind, Kind::Integer { boolean: false, .. })
}

/// Identify record copies without evaluating the expression or emitting a load.
/// Static initializers have only the global declarations available.
pub(super) trait Context {
    fn types(&self) -> &Types;
    fn expression_type(&mut self, expr: &Expr) -> Result<Option<Ty>, String>;

    fn consumes_whole(&mut self, ty: Ty, expr: &Expr) -> Result<bool, String> {
        match self.types().0[ty].kind {
            Kind::Array { .. } => {
                Ok(matches!(expr, Expr::String(_)) && byte_array(self.types(), ty))
            }
            Kind::Struct(_) => {
                let Some(src) = self.expression_type(expr)? else {
                    return Ok(false);
                };
                // Top-level qualifiers can give two copies of the same
                // record distinct type IDs. The fields remain unchanged.
                let types = self.types();
                Ok(matches!((&types.0[ty].kind, &types.0[src].kind),
                    (Kind::Struct(a), Kind::Struct(b)) if a == b))
            }
            _ => Ok(true),
        }
    }
}

pub(super) struct Static<'a> {
    types: &'a Types,
    globals: &'a [Decl],
}

impl<'a> Static<'a> {
    pub(super) fn new(types: &'a Types, globals: &'a [Decl]) -> Self {
        Self { types, globals }
    }

    fn element(&self, ty: Ty) -> Option<Ty> {
        match self.types.0[ty].kind {
            Kind::Array { element, .. } | Kind::Pointer(element) => Some(element),
            _ => None,
        }
    }
}

impl Context for Static<'_> {
    fn types(&self) -> &Types {
        self.types
    }

    fn expression_type(&mut self, expr: &Expr) -> Result<Option<Ty>, String> {
        // An unevaluated sizeof can include record copies even though a
        // static object's data must consist of constants and addresses.
        Ok(match expr {
            Expr::Init(ty, _) | Expr::Cast(ty, _) => Some(*ty),
            Expr::Name(name) => self.globals.iter().find(|d| d.name == *name).map(|d| d.ty),
            Expr::Index(base, _) => self.expression_type(base)?.and_then(|ty| self.element(ty)),
            Expr::Unary(op, base) if op == "*" => {
                self.expression_type(base)?.and_then(|ty| self.element(ty))
            }
            Expr::Member(base, name, arrow) => {
                let mut base = self.expression_type(base)?;
                if *arrow {
                    base = base.and_then(|ty| self.element(ty));
                }
                base.map(|ty| self.types.field(ty, name).map(|field| field.ty))
                    .transpose()?
            }
            Expr::Conditional(_, yes, _) => self.expression_type(yes)?,
            Expr::Binary(op, _, rhs) if op == "," || op == "=" => self.expression_type(rhs)?,
            Expr::Call(..) => return Err("unknown call result in constant initializer".into()),
            _ => None,
        })
    }
}

/// Return an element type and count only for an array with an omitted bound.
pub(super) fn inferred_array(
    context: &mut impl Context,
    ty: Ty,
    init: &Initializer,
) -> Result<Option<(Ty, u16)>, String> {
    let Kind::Array { element, count: 0 } = context.types().0[ty].kind else {
        return Ok(None);
    };
    let count = match init.for_object(context.types(), ty)? {
        Initializer::Expr(e) => match &**e {
            Expr::String(bytes) => bytes.len(),
            _ => return Err("cannot infer array extent".into()),
        },
        Initializer::List(items) => {
            // A nested flexible member must never acquire storage through inference.
            let mut cursor = Cursor::new(context.types(), ty);
            cursor.root.limit = usize::MAX;
            let mut extent = 0;
            for (path, value) in items {
                cursor.select(context, path, value)?;
                // A designator can move backwards without shrinking the array.
                extent = extent.max(cursor.root.next);
            }
            extent
        }
    };
    Ok(Some((
        element,
        u16::try_from(count).map_err(|_| "array too large")?,
    )))
}

struct Level {
    ty: Ty,
    offset: u16,
    next: usize,
    limit: usize,
}

/// A designator starts at the current brace level. Positional initializers
/// resume after its last subobject, climbing back out as each level fills.
/// Flat lists never allocate the nested stack.
pub(super) struct Cursor {
    root: Level,
    nested: Vec<Level>,
}

impl Cursor {
    pub(super) fn new(types: &Types, ty: Ty) -> Self {
        Self {
            root: Level::new(types, ty, 0),
            nested: Vec::new(),
        }
    }

    fn descend(
        &mut self,
        types: &Types,
        parent: Field,
        part: Option<&Designator>,
    ) -> Result<Field, String> {
        let mut level = Level::new(types, parent.ty, parent.offset);
        let field = level.take(types, part)?;
        self.nested.push(level);
        Ok(field)
    }

    pub(super) fn select(
        &mut self,
        context: &mut impl Context,
        path: &[Designator],
        value: &Initializer,
    ) -> Result<Field, String> {
        if path.is_empty() {
            while self
                .nested
                .last()
                .is_some_and(|level| level.next >= level.limit)
            {
                self.nested.pop();
            }
        } else {
            self.nested.clear();
        }
        let level = self.nested.last_mut().unwrap_or(&mut self.root);
        let mut field = level.take(context.types(), path.first())?;
        for part in path.iter().skip(1) {
            field = self.descend(context.types(), field, Some(part))?;
        }
        // Braces, a byte string or a compatible record expression consume
        // an entire aggregate. Otherwise continue in its first subobject.
        if let Initializer::Expr(expr) = value {
            while !context.consumes_whole(field.ty, expr)? {
                field = self.descend(context.types(), field, None)?;
            }
        }
        Ok(field)
    }
}

impl Level {
    fn new(types: &Types, ty: Ty, offset: u16) -> Self {
        let limit = match &types.0[ty].kind {
            Kind::Array { count, .. } => usize::from(*count),
            Kind::Struct(fields) => fields.len(),
            _ => 0,
        };
        let mut level = Self {
            ty,
            offset,
            next: 0,
            limit,
        };
        level.skip_padding(types);
        level
    }

    fn skip_padding(&mut self, types: &Types) {
        if let Kind::Struct(fields) = &types.0[self.ty].kind {
            while fields.get(self.next).is_some_and(|f| f.name.is_empty()) {
                self.next += 1;
            }
        }
    }

    fn take(&mut self, types: &Types, designator: Option<&Designator>) -> Result<Field, String> {
        let (index, mut field) = match &types.0[self.ty].kind {
            Kind::Array { element, .. } => {
                let index = match designator {
                    Some(Designator::Index(n)) => usize::from(*n),
                    Some(Designator::Field(_)) => {
                        return Err("field designator in array initializer".into())
                    }
                    None => self.next,
                };
                if index >= self.limit {
                    return Err("excess array initializer".into());
                }
                let offset = u16::try_from(index)
                    .map_err(|_| "array too large")?
                    .checked_mul(types.0[*element].size)
                    .ok_or("object exceeds the 16-bit address space")?;
                (
                    index,
                    Field {
                        name: String::new(),
                        ty: *element,
                        offset,
                        bits: None,
                    },
                )
            }
            Kind::Struct(fields) => {
                let index = match designator {
                    Some(Designator::Field(name)) => fields
                        .iter()
                        .position(|f| f.name == *name)
                        .ok_or_else(|| format!("unknown designated member '{name}'"))?,
                    Some(Designator::Index(_)) => {
                        return Err("index designator in struct initializer".into())
                    }
                    None => self.next,
                };
                (
                    index,
                    fields
                        .get(index)
                        .cloned()
                        .ok_or("excess struct initializer")?,
                )
            }
            _ => return Err("initializer list for nonaggregate".into()),
        };
        self.next = index + 1;
        self.skip_padding(types);
        field.offset = self
            .offset
            .checked_add(field.offset)
            .ok_or("object exceeds the 16-bit address space")?;
        Ok(field)
    }
}
