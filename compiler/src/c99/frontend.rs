//! C declarations, aggregate layout and expression lowering for whole programs.
//! This frontend is independent of the small scalar optimizer's 16-bit IR;
//! it keeps explicit memory and full-width C values until target lowering.
use super::ir;
use std::collections::HashMap;

mod initializer;
mod lower;
mod syntax;

const PEEK_FAR: &str = "__cc8b_peek_far";
const POKE_FAR: &str = "__cc8b_poke_far";

type Ty = usize;
const VOID: Ty = 0;
const U8: Ty = 1;
const I8: Ty = 2;
const U16: Ty = 3;
const I16: Ty = 4;
const U32: Ty = 5;
const I32: Ty = 6;
const BOOL: Ty = 7;

#[derive(Clone, Debug)]
enum Kind {
    Void,
    Integer { signed: bool, boolean: bool },
    Pointer(Ty),
    Array { element: Ty, count: u16 },
    Struct(Vec<Field>),
}
#[derive(Clone, Debug)]
struct Type {
    kind: Kind,
    size: u16,
    constant: bool,
    volatile: bool,
}
#[derive(Clone, Debug, PartialEq)]
struct Field {
    name: String,
    ty: Ty,
    offset: u16,
    bits: Option<(u8, u8)>,
}
#[derive(Clone, Debug)]
struct Types(Vec<Type>);
impl Types {
    fn readonly(&self, ty: Ty) -> bool {
        self.0[ty].constant
            || match self.0[ty].kind {
                Kind::Array { element, .. } => self.readonly(element),
                _ => false,
            }
    }

    fn contains_volatile(&self, ty: Ty) -> bool {
        let ty = &self.0[ty];
        ty.volatile
            || match &ty.kind {
                Kind::Struct(fields) => fields.iter().any(|f| self.contains_volatile(f.ty)),
                Kind::Array { element, .. } => self.contains_volatile(*element),
                // A pointer to volatile storage is not itself a volatile object.
                _ => false,
            }
    }

    fn new() -> Self {
        let mut t = Self(vec![Type {
            kind: Kind::Void,
            size: 0,
            constant: false,
            volatile: false,
        }]);
        for (size, signed, boolean) in [
            (1, false, false),
            (1, true, false),
            (2, false, false),
            (2, true, false),
            (4, false, false),
            (4, true, false),
            (1, false, true),
        ] {
            t.0.push(Type {
                kind: Kind::Integer { signed, boolean },
                size,
                constant: false,
                volatile: false,
            });
        }
        t
    }
    fn add(&mut self, kind: Kind, size: u16) -> Ty {
        let id = self.0.len();
        self.0.push(Type {
            kind,
            size,
            constant: false,
            volatile: false,
        });
        id
    }
    fn pointer(&mut self, ty: Ty) -> Ty {
        if let Some(i) = self
            .0
            .iter()
            .position(|t| matches!(t.kind, Kind::Pointer(p) if p==ty) && !t.constant && !t.volatile)
        {
            return i;
        }
        self.add(Kind::Pointer(ty), 2)
    }
    fn array(&mut self, ty: Ty, count: u16) -> Result<Ty, String> {
        let size = self.0[ty]
            .size
            .checked_mul(count)
            .ok_or("object exceeds the 16-bit address space")?;
        Ok(self.add(Kind::Array { element: ty, count }, size))
    }
    fn qualified(&mut self, ty: Ty, constant: bool, volatile: bool) -> Ty {
        if !constant && !volatile {
            return ty;
        }
        let mut t = self.0[ty].clone();
        t.constant |= constant;
        t.volatile |= volatile;
        let id = self.0.len();
        self.0.push(t);
        id
    }
    fn signed(&self, ty: Ty) -> bool {
        matches!(self.0[ty].kind, Kind::Integer { signed: true, .. })
    }
    fn boolean(&self, ty: Ty) -> bool {
        matches!(self.0[ty].kind, Kind::Integer { boolean: true, .. })
    }
    fn scalar(&self, ty: Ty) -> bool {
        matches!(self.0[ty].kind, Kind::Integer { .. } | Kind::Pointer(_))
    }
    fn value(&self, ty: Ty) -> ir::ValueType {
        ir::ValueType {
            size: self.0[ty].size,
            signed: self.signed(ty),
        }
    }
    fn promote(&self, ty: Ty) -> Ty {
        if matches!(self.0[ty].kind, Kind::Integer { .. }) && self.0[ty].size < 2 {
            I16
        } else {
            ty
        }
    }
    fn common(&self, a: Ty, b: Ty) -> Ty {
        let a = self.promote(a);
        let b = self.promote(b);
        let bytes = self.0[a].size.max(self.0[b].size);
        let signed = if self.0[a].size == self.0[b].size {
            self.signed(a) && self.signed(b)
        } else if self.0[a].size > self.0[b].size {
            self.signed(a)
        } else {
            self.signed(b)
        };
        match (bytes, signed) {
            (4, true) => I32,
            (4, false) => U32,
            (_, true) => I16,
            (_, false) => U16,
        }
    }
    fn field(&self, ty: Ty, name: &str) -> Result<Field, String> {
        if let Kind::Struct(fields) = &self.0[ty].kind {
            fields
                .iter()
                .find(|f| f.name == name)
                .cloned()
                .ok_or_else(|| format!("unknown member '{name}'"))
        } else {
            Err(format!("member '{name}' on a non-struct value"))
        }
    }
}

#[derive(Clone, Debug)]
enum Expr {
    Number(u32, Ty),
    String(Vec<u8>),
    Name(String),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Member(Box<Expr>, String, bool),
    Cast(Ty, Box<Expr>),
    SizeType(Ty),
    SizeValue(Box<Expr>),
    Init(Ty, Initializer),
    Post(String, Box<Expr>),
}
#[derive(Clone, Debug)]
enum Designator {
    Field(String),
    Index(u16),
}

#[derive(Clone, Debug)]
enum Initializer {
    Expr(Box<Expr>),
    List(Vec<(Vec<Designator>, Initializer)>),
}
#[derive(Clone, Debug)]
struct Decl {
    placement: ir::ObjectPlacement,
    name: String,
    ty: Ty,
    init: Option<Initializer>,
    static_: bool,
}
#[derive(Clone, Debug)]
enum Stmt {
    Block(Vec<Stmt>),
    Decls(Vec<Decl>),
    Expr(Expr),
    Contract {
        kind: ir::ContractKind,
        predicate: Expr,
        site: u32,
    },
    Empty,
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    Do(Box<Stmt>, Expr),
    For(Box<Stmt>, Option<Expr>, Option<Expr>, Box<Stmt>),
    Switch(Expr, Box<Stmt>),
    Case(Option<Expr>),
    Return(Option<Expr>),
    Break,
    Continue,
}
#[derive(Clone, Debug)]
struct Function {
    name: String,
    result: Ty,
    params: Vec<Decl>,
    body: Option<Stmt>,
}
#[derive(Clone, Debug)]
struct Unit {
    types: Types,
    globals: Vec<Decl>,
    functions: Vec<Function>,
    constants: HashMap<String, (u32, Ty)>,
}

pub fn parse(source: &str, roots: &[String]) -> Result<ir::Program, String> {
    let unit = syntax::parse(source)?;
    lower::lower(unit, roots)
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    fn program(source: &str, release: bool) -> Result<ir::Program, String> {
        let defines = if release {
            vec![("NDEBUG".into(), "1".into())]
        } else {
            Vec::new()
        };
        let source = crate::c99::preprocess::preprocess(source, &defines)?;
        parse(&source, &[])
    }

    fn contracts(program: &ir::Program) -> Vec<(ir::ContractKind, u32)> {
        program
            .functions
            .iter()
            .flat_map(|function| function.instructions.iter())
            .filter_map(|inst| match inst {
                ir::Inst::Contract { kind, site, .. } => Some((*kind, *site)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn native_contract_header_retains_release_assumptions_and_proofs() {
        let source = "#include <eightbit_contracts.h>\nunsigned f(unsigned x) {
            EIGHTBIT_ASSUME(x < 128u); EIGHTBIT_PROVE(x < 256u);
            EIGHTBIT_ASSERT(x != 0); return x;
        }";
        assert_eq!(
            contracts(&program(source, false).unwrap()),
            vec![
                (ir::ContractKind::Assume, 1),
                (ir::ContractKind::Prove, 2),
                (ir::ContractKind::Assert, 3),
            ]
        );
        assert_eq!(
            contracts(&program(source, true).unwrap()),
            vec![(ir::ContractKind::Assume, 1), (ir::ContractKind::Prove, 2),]
        );
    }

    #[test]
    fn marked_comments_expand_macros_and_obey_preprocessing_activity() {
        let p = program(
            "#include <assert.h>\n#define LIMIT 128u
            unsigned f(unsigned x) {
            #if 0
            /*@ prove(0); @*/
            /*@ malformed inactive annotation */
            #endif
            /* ordinary prove(0); */
            /*@ assume(x < LIMIT);\n prove(x < 256u); assert(x != 0); @*/
            return x;
            }
            unsigned g(unsigned x) { __eightbit_assume(x != 0); return x; }",
            false,
        )
        .unwrap();
        assert_eq!(
            contracts(&p),
            vec![
                (ir::ContractKind::Assume, 1),
                (ir::ContractKind::Prove, 2),
                (ir::ContractKind::Assert, 3),
                (ir::ContractKind::Assume, 4),
            ]
        );
    }

    #[test]
    fn conjunction_clauses_retain_order_and_share_one_site() {
        let p = program(
            "unsigned f(unsigned n) {
            __eightbit_assert(n != 0 && 100u / n < 40u);
            __eightbit_assume(n < 8u); return n;
        }",
            false,
        )
        .unwrap();
        let body = &p.functions[0].instructions;
        let guards: Vec<_> = body
            .iter()
            .enumerate()
            .filter_map(|(at, inst)| match inst {
                ir::Inst::Contract { site, .. } => Some((at, *site)),
                _ => None,
            })
            .collect();
        assert_eq!(
            guards.iter().map(|(_, site)| *site).collect::<Vec<_>>(),
            [1, 1, 2]
        );
        let divide = body
            .iter()
            .position(|inst| {
                matches!(
                    inst,
                    ir::Inst::Binary {
                        op: ir::Binary::Div,
                        ..
                    }
                )
            })
            .unwrap();
        assert!(guards[0].0 < divide && divide < guards[1].0);
        assert!(!body
            .iter()
            .any(|inst| matches!(inst, ir::Inst::Branch { .. })));
    }

    #[test]
    fn direct_nested_members_bitfields_and_scalar_casts_are_pure() {
        let p = program(
            "struct Inner { unsigned char flags:3; short x; };
            struct Outer { struct Inner inner; } state;
            unsigned f(unsigned n) {
                __eightbit_assume(state.inner.x >= 0 && state.inner.x < 28);
                __eightbit_prove((state.inner.flags & 7u) < 8u);
                __eightbit_assert((unsigned char)n < sizeof(unsigned));
                return n;
            }",
            false,
        )
        .unwrap();
        assert_eq!(contracts(&p).len(), 4);
        assert!(p.functions[0].instructions.iter().any(|inst| matches!(
            inst,
            ir::Inst::Load {
                volatile: false,
                ..
            }
        )));
    }

    #[test]
    fn impure_or_indirect_predicates_are_rejected_before_lowering() {
        for predicate in [
            "x++ < 8",
            "++x < 8",
            "(x = 3)",
            "(x += 1)",
            "call() < 8",
            "0 && call()",
            "1 ? x : call()",
            "(x, 1)",
            "*pointer < 8",
            "pointer[0] < 8",
            "record->x < 8",
            "sizeof(call())",
        ] {
            let source = format!(
                "struct S {{ unsigned x; }}; unsigned call(void);
                unsigned f(unsigned x, unsigned *pointer, struct S *record) {{
                    __eightbit_assume({predicate}); return x;
                }}"
            );
            let error = program(&source, false).unwrap_err();
            assert!(error.contains("contract site 1"), "{predicate}: {error}");
        }
    }

    #[test]
    fn volatile_fields_and_enclosing_aggregates_are_rejected() {
        for declaration in [
            "volatile unsigned value;",
            "struct S { volatile unsigned x; } value;",
            "struct S { unsigned x; }; volatile struct S value;",
            "struct S { unsigned x; }; struct T { volatile struct S inner; } value;",
        ] {
            let predicate = if declaration.contains("inner") {
                "value.inner.x < 8"
            } else if declaration.contains("struct") {
                "value.x < 8"
            } else {
                "value < 8"
            };
            let source = format!(
                "{declaration} unsigned f(void) {{ __eightbit_prove({predicate}); return 0; }}"
            );
            let error = program(&source, false).unwrap_err();
            assert!(error.contains("volatile reads"), "{declaration}: {error}");
        }
    }

    #[test]
    fn malformed_annotations_and_expression_builtins_fail_explicitly() {
        for statement in [
            "/*@ @*/",
            "/*@ unknown(1); @*/",
            "/*@ prove(1) @*/",
            "/*@ prove(1); */",
            "return __eightbit_prove(1);",
            "__eightbit_assume();",
        ] {
            assert!(
                program(
                    &format!("unsigned f(void) {{ {statement} return 0; }}"),
                    false
                )
                .is_err(),
                "{statement}"
            );
        }
    }

    #[test]
    fn ordinary_assert_is_not_promoted_to_optimizer_contract() {
        let p = program(
            "#include <assert.h>\nunsigned f(unsigned x) { assert(x < 8); return x; }",
            false,
        )
        .unwrap();
        assert!(contracts(&p).is_empty());
        assert!(p.functions[0].instructions.iter().any(|inst| matches!(inst,
            ir::Inst::Call { function, .. } if function == "__eightbit_assert_fail")));
    }

    #[test]
    fn comment_contracts_cannot_replace_unbraced_control_bodies() {
        for body in [
            "if (x) /*@ assume(x); @*/ return x;",
            "if (x) return x; else /*@ assume(x); @*/ return 0;",
            "while (x) /*@ assume(x); @*/ --x;",
            "for (;x;) /*@ assume(x); @*/ --x;",
            "do /*@ assume(x); @*/ --x; while (x);",
            "switch (x) /*@ assume(x); @*/ { default: return 0; }",
        ] {
            let error = program(
                &format!("unsigned f(unsigned x) {{ {body} return x; }}"),
                false,
            )
            .unwrap_err();
            assert!(error.contains("require braces"), "{body}: {error}");
        }
        program(
            "unsigned f(unsigned x) { if (x) { /*@ prove(x != 0); @*/ return x; } return 0; }",
            false,
        )
        .unwrap();
    }
}
