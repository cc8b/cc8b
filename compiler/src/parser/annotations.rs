//! Statement contracts are a deliberately small language inside recognized
//! comments. Ordinary comments remain whitespace. Predicates only inspect
//! current scalar locals, so checking them never duplicates a call or bus read.
use super::*;
use cfg::{ContractKind, ValueConstraint};

pub(super) struct CheckedAnnotation {
    pub span: Span,
    pub predicate: String,
    pub site: u16,
}
pub(super) struct Refinement {
    pub name: String,
    pub constraint: ValueConstraint,
    pub span: Span,
}
pub(super) struct Analysis {
    pub refinements: Vec<Refinement>,
    pub checked_predicate: String,
}

impl Parser {
    pub(super) fn annotation(&mut self) -> Result<Stmt, Diagnostic> {
        let token = self.bump();
        let K::Annotation(text) = token.kind else {
            unreachable!()
        };
        let offset = token.span.start + 3; // after /*@
        let mut tokens = lex(&text).map_err(|mut error| {
            error.span.start += offset;
            error.span.end += offset;
            error
        })?;
        for token in &mut tokens {
            token.span.start += offset;
            token.span.end += offset;
        }
        let mut parser = Parser {
            tokens,
            pos: 0,
            annotation_site: 0,
        };
        let kind = match parser.bump() {
            Token {
                kind: K::Ident(name),
                ..
            } if name == "assume" => ContractKind::Assume,
            Token {
                kind: K::Ident(name),
                ..
            } if name == "prove" => ContractKind::Prove,
            Token {
                kind: K::Ident(name),
                ..
            } if name == "assert" => ContractKind::Assert,
            token => {
                return Err(Diagnostic::new(
                    "expected assume(predicate);, prove(predicate); or assert(predicate); in annotation",
                    token.span,
                ))
            }
        };
        parser.expect(K::LParen, "'(' before annotation predicate")?;
        let predicate = parser.expr(0)?;
        parser.expect(K::RParen, "')' after annotation predicate")?;
        parser.expect(K::Semicolon, "';' after annotation predicate")?;
        parser.expect(K::Eof, "the end of the annotation")?;
        self.annotation_site = self.annotation_site.checked_add(1).ok_or_else(|| {
            Diagnostic::new(
                "a translation unit supports at most 65535 annotation sites",
                token.span,
            )
        })?;
        Ok(Stmt {
            kind: StmtKind::Contract {
                kind,
                predicate,
                site: self.annotation_site,
            },
            span: token.span,
        })
    }
}

struct OperandInfo {
    name: String,
    source_type: Type,
    expression_type: Type,
    mask: Option<u16>,
    checked: String,
    span: Span,
}
fn common_type(lhs: Type, rhs: Type) -> Type {
    if lhs.promoted() == Type::U16 || rhs.promoted() == Type::U16 {
        Type::U16
    } else {
        Type::I16
    }
}
fn c_type(ty: Type) -> &'static str {
    match ty {
        Type::U8 => "uint8_t",
        Type::U16 => "uint16_t",
        Type::I16 => "int16_t",
        Type::BytePtr => unreachable!(),
    }
}
fn c_cast(ty: Type, expression: &str) -> String {
    format!("(({})({expression}))", c_type(ty))
}
fn c_constant(ty: Type, value: u16) -> String {
    c_cast(ty, &format!("0x{value:04x}u"))
}
fn constant(expr: &Expr) -> Result<(Type, u16), Diagnostic> {
    arrays::constant(expr).map_err(|error| {
        Diagnostic::new(
            format!("annotation constant: {}", error.message),
            error.span,
        )
    })
}
fn operand(
    expr: &Expr,
    resolve: &impl Fn(&str, Span) -> Result<Type, Diagnostic>,
) -> Result<OperandInfo, Diagnostic> {
    if let ExprKind::Variable(name) = &expr.kind {
        let ty = resolve(name, expr.span)?;
        if ty == Type::BytePtr {
            return Err(Diagnostic::new(
                "annotation predicates require scalar integers, not pointers",
                expr.span,
            ));
        }
        return Ok(OperandInfo {
            name: name.clone(),
            source_type: ty,
            expression_type: ty,
            mask: None,
            checked: name.clone(),
            span: expr.span,
        });
    }
    if let ExprKind::Binary(AstBinary::Arithmetic(BinOp::And), lhs, rhs) = &expr.kind {
        let (variable, mask) = if matches!(lhs.kind, ExprKind::Variable(_)) {
            (lhs, rhs)
        } else {
            (rhs, lhs)
        };
        let mut base = operand(variable, resolve)?;
        if base.mask.is_some() {
            return Err(Diagnostic::new(
                "annotation operands support one scalar and one constant bit mask",
                expr.span,
            ));
        }
        let (mask_type, mask) = constant(mask)?;
        let ty = common_type(base.source_type, mask_type);
        // AND works on the same 16-bit patterns on host and target. Normalize
        // the result before comparing, including a negative signed result.
        base.checked = c_cast(
            ty,
            &format!(
                "{} & {}",
                c_cast(Type::U16, &base.checked),
                c_constant(Type::U16, mask)
            ),
        );
        base.expression_type = ty;
        base.mask = Some(mask);
        base.span = expr.span;
        return Ok(base);
    }
    Err(Diagnostic::new("annotation operands must be scalar locals/parameters, optionally ANDed with a numeric constant mask; calls, arrays, and other expressions are not allowed", expr.span))
}

fn reverse(op: CompareOp) -> CompareOp {
    match op {
        CompareOp::Eq => CompareOp::Eq,
        CompareOp::Ne => CompareOp::Ne,
        CompareOp::Lt => CompareOp::Gt,
        CompareOp::Le => CompareOp::Ge,
        CompareOp::Gt => CompareOp::Lt,
        CompareOp::Ge => CompareOp::Le,
    }
}
fn spelling(op: CompareOp) -> &'static str {
    match op {
        CompareOp::Eq => "==",
        CompareOp::Ne => "!=",
        CompareOp::Lt => "<",
        CompareOp::Le => "<=",
        CompareOp::Gt => ">",
        CompareOp::Ge => ">=",
    }
}
fn range_constraint(ty: Type, comparison_type: Type, op: CompareOp, value: u16) -> ValueConstraint {
    let signed = ty == Type::I16 && comparison_type == Type::I16;
    let (lo, hi) = if signed {
        (-32768i32, 32767i32)
    } else {
        (0, i32::from(ty.mask()))
    };
    let value = if comparison_type == Type::I16 {
        i32::from(value as i16)
    } else {
        i32::from(value)
    };
    let ranges = match op {
        CompareOp::Eq => vec![(value, value)],
        CompareOp::Ne => vec![(lo, value - 1), (value + 1, hi)],
        CompareOp::Lt => vec![(lo, value - 1)],
        CompareOp::Le => vec![(lo, value)],
        CompareOp::Gt => vec![(value + 1, hi)],
        CompareOp::Ge => vec![(value, hi)],
    };
    let mut intervals = Vec::new();
    for (a, b) in ranges {
        let (a, b) = (a.max(lo), b.min(hi));
        if a > b {
            continue;
        }
        if a < 0 && b >= 0 {
            intervals.push((0, b as u16));
            intervals.push((a as i16 as u16, 65535));
        } else {
            intervals.push((a as i16 as u16, b as i16 as u16));
        }
    }
    intervals.sort_unstable();
    let mut merged: Vec<(u16, u16)> = Vec::new();
    for (a, b) in intervals {
        if let Some(last) = merged.last_mut() {
            if u32::from(a) <= u32::from(last.1) + 1 {
                last.1 = last.1.max(b);
                continue;
            }
        }
        merged.push((a, b));
    }
    ValueConstraint {
        intervals: merged,
        known_zero: 0,
        known_one: 0,
    }
}
fn masked_constraint(ty: Type, mask: u16, op: CompareOp, value: u16) -> Option<ValueConstraint> {
    let mask = mask & ty.mask();
    let mut result = ValueConstraint::full(ty);
    if op == CompareOp::Eq {
        if value & !mask != 0 {
            result.intervals.clear();
        } else {
            result.known_zero = mask & !value;
            result.known_one = value;
        }
        Some(result)
    } else if op == CompareOp::Ne && value & !mask == 0 && mask.count_ones() <= 1 {
        if mask == 0 {
            result.intervals.clear();
        } else {
            result.known_zero = value;
            result.known_one = mask & !value;
        }
        Some(result)
    } else {
        // General masked inequalities describe non-contiguous sets. The full
        // predicate is still checked; this first version makes no false range
        // promise just to force an addressing optimization.
        None
    }
}

pub(super) fn analyze(
    predicate: &Expr,
    resolve: impl Fn(&str, Span) -> Result<Type, Diagnostic>,
) -> Result<Analysis, Diagnostic> {
    fn numeric(expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Constant(..) => true,
            ExprKind::Cast(ty, value) => *ty != Type::BytePtr && numeric(value),
            ExprKind::Unary(_, value) => numeric(value),
            ExprKind::Binary(_, lhs, rhs) => numeric(lhs) && numeric(rhs),
            _ => false,
        }
    }
    fn visit(
        expr: &Expr,
        resolve: &impl Fn(&str, Span) -> Result<Type, Diagnostic>,
        analysis: &mut Analysis,
        clauses: &mut usize,
    ) -> Result<String, Diagnostic> {
        // Fold all-numeric predicates using target C16 rules, including
        // short-circuiting inside a constant expression. Invalid arithmetic
        // remains a diagnostic instead of falling through to operand parsing.
        let literal = if numeric(expr) {
            let (_, value) = constant(expr)?;
            if value > 1 {
                return Err(Diagnostic::new(
                    "constant annotation predicates must evaluate to 0 or 1",
                    expr.span,
                ));
            }
            Some(value)
        } else {
            None
        };
        if literal.is_none() {
            if let ExprKind::Binary(AstBinary::LogicalAnd, lhs, rhs) = &expr.kind {
                return Ok(format!(
                    "({}) && ({})",
                    visit(lhs, resolve, analysis, clauses)?,
                    visit(rhs, resolve, analysis, clauses)?
                ));
            }
        }
        *clauses += 1;
        if *clauses > 32 {
            return Err(Diagnostic::new(
                "annotations support at most 32 predicate clauses",
                expr.span,
            ));
        }
        if let Some(value) = literal {
            return Ok(value.to_string());
        }
        let ExprKind::Binary(AstBinary::Compare(mut op), lhs, rhs) = &expr.kind else {
            return Err(Diagnostic::new(
                "annotation predicates support comparisons, &&, and boolean literals 0/1",
                expr.span,
            ));
        };
        let (operand_expr, constant_expr) = if arrays::constant(lhs).is_ok() {
            op = reverse(op);
            (rhs, lhs)
        } else {
            (lhs, rhs)
        };
        let operand = operand(operand_expr, resolve)?;
        let (constant_type, value) = constant(constant_expr)?;
        let comparison_type = common_type(operand.expression_type, constant_type);
        let constraint = if let Some(mask) = operand.mask {
            masked_constraint(operand.source_type, mask, op, value)
        } else {
            Some(range_constraint(
                operand.source_type,
                comparison_type,
                op,
                value,
            ))
        };
        if let Some(constraint) = constraint {
            analysis.refinements.push(Refinement {
                name: operand.name,
                constraint,
                span: operand.span,
            });
        }
        Ok(format!(
            "{} {} {}",
            c_cast(comparison_type, &operand.checked),
            spelling(op),
            c_constant(comparison_type, value)
        ))
    }
    let mut analysis = Analysis {
        refinements: Vec::new(),
        checked_predicate: String::new(),
    };
    analysis.checked_predicate = visit(predicate, &resolve, &mut analysis, &mut 0)?;
    Ok(analysis)
}

/// Emit host C with runtime checks for every source annotation. The CLI runs
/// the separate proof pass first; this utility performs frontend validation and
/// preserves target C16 predicate conversions even on a host with 32-bit int.
pub fn checked_c(source: &str) -> Result<String, Diagnostic> {
    let ast = Parser {
        tokens: lex(source)?,
        pos: 0,
        annotation_site: 0,
    }
    .program()?;
    let (_, mut annotations) = lower::program_with_annotations(ast)?;
    annotations.sort_by_key(|annotation| annotation.span.start);
    let mut helper = "eightbit_checked_contract_fail".to_owned();
    let mut suffix = 0;
    while source.contains(&helper) {
        suffix += 1;
        helper = format!("eightbit_checked_contract_fail_{suffix}");
    }
    let mut output = String::new();
    if !annotations.is_empty() {
        output.push_str(&format!("#include <stdint.h>\n#include <stdio.h>\n#include <stdlib.h>\nstatic void {helper}(uint16_t site) {{ fprintf(stderr, \"contract assertion %u failed\\n\", (unsigned)site); abort(); }}\n"));
    }
    let mut start = 0;
    for annotation in annotations {
        output.push_str(&source[start..annotation.span.start]);
        output.push_str(&format!(
            "do {{ if (!({})) {helper}({}u); }} while (0);",
            annotation.predicate, annotation.site
        ));
        start = annotation.span.end;
    }
    output.push_str(&source[start..]);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(ty: Type, predicate: &str) -> String {
        format!(
            "#include <stdint.h>\n{} f({} x) {{ /*@ assume({predicate}); @*/ return x; }}",
            c_type(ty),
            c_type(ty)
        )
    }
    fn refinement(source: &str) -> ValueConstraint {
        let program = parse(source).unwrap();
        let body = program.functions[0].cfg.as_ref().unwrap();
        body.blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .find_map(|inst| match inst {
                cfg::Inst::Refine { constraint, .. } => Some(constraint.clone()),
                _ => None,
            })
            .expect("predicate has a refinement")
    }
    fn result(source: &str, input: u16) -> Result<u16, EvalError> {
        cfg::execute_program(&parse(source).unwrap(), "f", &[input])
            .map(|execution| execution.return_value)
    }

    #[test]
    fn bare_comparison_constraints_match_every_typed_bit_pattern() {
        for ty in [Type::U8, Type::U16, Type::I16] {
            for op in [
                CompareOp::Eq,
                CompareOp::Ne,
                CompareOp::Lt,
                CompareOp::Le,
                CompareOp::Gt,
                CompareOp::Ge,
            ] {
                for (constant_type, constant_value, literal) in [
                    (Type::I16, 0u16, "0"),
                    (Type::I16, 127, "127"),
                    (Type::I16, 255, "255"),
                    (Type::I16, 65535, "-1"),
                    (Type::I16, 32768, "(int16_t)0x8000u"),
                    (Type::U16, 0, "0u"),
                    (Type::U16, 255, "255u"),
                    (Type::U16, 32768, "32768u"),
                    (Type::U16, 65535, "65535u"),
                ] {
                    let predicate = format!("x {} {literal}", spelling(op));
                    let constraint = refinement(&source(ty, &predicate));
                    assert!(constraint.valid_for(ty), "{predicate}: {constraint:?}");
                    let comparison_type = common_type(ty, constant_type);
                    for value in 0..=ty.mask() {
                        let (a, b) = if comparison_type == Type::I16 {
                            (i32::from(value as i16), i32::from(constant_value as i16))
                        } else {
                            (i32::from(value), i32::from(constant_value))
                        };
                        let expected = match op {
                            CompareOp::Eq => a == b,
                            CompareOp::Ne => a != b,
                            CompareOp::Lt => a < b,
                            CompareOp::Le => a <= b,
                            CompareOp::Gt => a > b,
                            CompareOp::Ge => a >= b,
                        };
                        assert_eq!(
                            constraint.contains(value),
                            expected,
                            "{ty:?} {predicate}, value {value}"
                        );
                    }
                    let reversed = refinement(&source(
                        ty,
                        &format!("{literal} {} x", spelling(reverse(op))),
                    ));
                    assert_eq!(constraint, reversed);
                }
            }
        }
    }

    #[test]
    fn masked_equalities_preserve_high_bits_signedness_and_impossible_sets() {
        for ty in [Type::U8, Type::U16, Type::I16] {
            for (mask, value) in [
                (0u16, 0u16),
                (1, 0),
                (1, 1),
                (255, 127),
                (0xff00, 0),
                (0xff00, 0x8000),
                (65535, 65535),
                (3, 4),
            ] {
                let predicate = format!("(x & {mask}u) == {value}u");
                let constraint = refinement(&source(ty, &predicate));
                assert!(constraint.valid_for(ty));
                for x in 0..=ty.mask() {
                    assert_eq!(
                        constraint.contains(x),
                        x & mask == value,
                        "{ty:?}: {predicate}, {x}"
                    );
                }
            }
        }
        let constraint = refinement(&source(Type::U16, "(x & 8u) != 0"));
        for x in 0..=65535 {
            assert_eq!(constraint.contains(x), x & 8 != 0);
        }
        let source = source(Type::U16, "(x & 127u) < 32u");
        let program = parse(&source).unwrap();
        assert!(!program.functions[0]
            .cfg
            .as_ref()
            .unwrap()
            .blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .any(|inst| matches!(inst, cfg::Inst::Refine { .. })));
        assert_eq!(result(&source, 256).unwrap(), 256);
        assert!(result(&source, 32).is_err());
    }

    #[test]
    fn checks_precede_refinements_and_reassignments_do_not_inherit_them() {
        let text = source(Type::U16, "x <= 127u && x != 3u");
        let program = parse(&text).unwrap();
        let body = program.functions[0].cfg.as_ref().unwrap();
        let first_refined = body
            .blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .filter_map(|inst| match inst {
                cfg::Inst::Refine { dest, .. } => Some(*dest),
                _ => None,
            })
            .min()
            .unwrap();
        let mut contracts = 0;
        let mut refines = 0;
        for inst in body.blocks.iter().flat_map(|b| &b.instructions) {
            match inst {
                cfg::Inst::Contract {
                    condition,
                    kind,
                    site,
                    ..
                } => {
                    contracts += 1;
                    assert!(*condition < first_refined);
                    assert_eq!(*kind, ContractKind::Assume);
                    assert_eq!(*site, 1);
                }
                cfg::Inst::Compare { lhs, rhs, .. } => {
                    assert!(*lhs < first_refined && *rhs < first_refined)
                }
                cfg::Inst::Refine { .. } => refines += 1,
                _ => {}
            }
        }
        assert_eq!((contracts, refines), (1, 2));
        assert_eq!(result(&text, 127).unwrap(), 127);
        for input in [3, 128, 65535] {
            assert!(result(&text, input).is_err());
        }
        let reassigned="#include <stdint.h>\nuint16_t f(uint16_t x){/*@ assume(x<128u); @*/x=65535u;return x;}";
        assert_eq!(result(reassigned, 1).unwrap(), 65535);
        let looped="#include <stdint.h>\nuint16_t f(uint16_t x){uint16_t sum=0;while(x<4u){/*@ assume(x<3u); @*/sum=sum+x;x++;}return sum;}";
        assert!(result(looped, 0).is_err()); // check runs again when the local becomes3
    }

    #[test]
    fn site_ids_include_dead_annotations_and_scope_resolves_current_local() {
        let text="#include <stdint.h>\nuint16_t f(uint16_t x){if(0){/*@ prove(0); @*/}/*@ assume(x<128u); @*/{uint16_t x=2;/*@ prove(x==2); @*/}return x;}";
        let program = parse(text).unwrap();
        let mut sites: Vec<_> = program.functions[0]
            .cfg
            .as_ref()
            .unwrap()
            .blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .filter_map(|inst| match inst {
                cfg::Inst::Contract { site, .. } => Some(*site),
                _ => None,
            })
            .collect();
        sites.sort_unstable();
        assert_eq!(sites, [1, 2, 3]);
        assert_eq!(result(text, 3).unwrap(), 3);
        let emitted = checked_c(text).unwrap();
        assert!(emitted.contains("(1u)"));
        assert!(emitted.contains("(2u)"));
        assert!(emitted.contains("(3u)"));
    }

    #[test]
    fn forbidden_predicates_and_malformed_annotations_have_original_spans() {
        for predicate in [
            "peek(1)<8",
            "x+1<8",
            "x<peek(1)",
            "x<other",
            "x || 1",
            "!x",
            "x",
            "(x&1u)&2u",
            "(x&1u)==(x&1u)",
            "(x&1u&3u)==0",
            "x[0]==0",
            "0 && peek(1)==0",
            "x++<8",
            "++x<8",
            "x==2 && require(1)",
            "x == (1<<16)",
            "2",
        ] {
            let text = source(Type::U16, predicate);
            let error = parse(&text).unwrap_err();
            assert!(
                error.span.start <= error.span.end && error.span.end <= text.len(),
                "{predicate}: {error}"
            );
        }
        for text in [
            "uint16_t f(uint16_t x){/*@ assume(x<8); */return x;}",
            "uint16_t f(uint16_t x){/*@ require(x<8); @*/return x;}",
            "uint16_t f(uint16_t x){/*@ assume(x<8) @*/return x;}",
            "uint16_t f(uint16_t x){/*@ assume(x<8); prove(x<8); @*/return x;}",
            "uint16_t f(uint16_t x){if(x)/*@ assume(x<8); @*/return x;}",
            "uint16_t f(uint16_t x){while(x)/*@ assume(x<8); @*/return x;}",
            "/*@ assume(1); @*/uint16_t f(void){return 0;}",
            "uint16_t f(void){uint16_t x;/*@ assume(x<8); @*/return 0;}",
            "uint16_t f(volatile uint8_t *p){/*@ assume(p==0); @*/return 0;}",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
        let text="#include <stdint.h>\r\nuint16_t f(uint16_t x){\r\n  /*@ assume(missing<3); @*/\r\n  return x;\r\n}";
        let error = parse(text).unwrap_err();
        assert_eq!(&text[error.span.start..error.span.end], "missing");
        assert!(
            error.render(text).starts_with("3:14:"),
            "{}",
            error.render(text)
        );
        let too_many = source(Type::U16, &vec!["x<128u"; 33].join(" && "));
        assert!(parse(&too_many)
            .unwrap_err()
            .message
            .contains("32 predicate clauses"));
    }

    #[test]
    fn checked_c_uses_target_typed_predicates_and_keeps_plain_comments() {
        let text="#include <stdint.h>\n/* ordinary comment */\nint16_t f(int16_t x){/*@ assume(x==65535u); @*//*@ prove(x==-1); @*//*@ assume((x&65535u)==65535u); @*/return x;}";
        let emitted = checked_c(text).unwrap();
        assert!(emitted.contains("/* ordinary comment */"));
        assert!(!emitted.contains("/*@"));
        assert!(emitted.contains("((uint16_t)(x)) == ((uint16_t)(0xffffu))"));
        assert!(emitted.contains("((int16_t)(x)) == ((int16_t)(0xffffu))"));
        assert!(emitted.contains("abort();"));
        assert_eq!(result(text, 65535).unwrap(), 65535);
        let collision="#include <stdint.h>\nuint16_t f(uint16_t eightbit_checked_contract_fail){/*@ assume(eightbit_checked_contract_fail<8); @*/return eightbit_checked_contract_fail;}";
        assert!(checked_c(collision)
            .unwrap()
            .contains("static void eightbit_checked_contract_fail_1("));
        let plain = "uint16_t f(uint16_t x){/* assume(x<0); */return x;}";
        assert_eq!(checked_c(plain).unwrap(), plain);
    }

    #[test]
    fn numeric_predicates_fold_with_c16_rules_before_variable_extraction() {
        for predicate in ["1u<2u", "1==1", "(uint8_t)255+1==256", "1 || (1<<16)"] {
            let text = source(Type::U16, predicate);
            assert_eq!(result(&text, 7).unwrap(), 7);
            assert!(checked_c(&text).unwrap().contains("if (!(1))"));
        }
        let text = source(Type::U16, "2u>3u");
        assert!(parse(&text).is_ok()); // Reachability/proof resolution owns false contracts.
        assert!(result(&text, 0).is_err());
        assert!(checked_c(&text).unwrap().contains("if (!(0))"));
        for predicate in ["(1<<16)==0", "32767+1==0"] {
            assert!(parse(&source(Type::U16, predicate))
                .unwrap_err()
                .message
                .contains("invalid constant expression"));
        }
    }
}
