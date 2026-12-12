//! File-scope fixed-size arrays. Initial storage is a typed constant value
//! vector, rather than host-layout bytes or an implicit pointer expression.
use super::*;

impl Parser {
    pub(super) fn array_qualifiers(
        &mut self,
        is_static: &mut bool,
        read_only: &mut bool,
    ) -> Result<(), Diagnostic> {
        while self.keyword("static") || self.keyword("const") {
            let token = self.bump();
            let flag = if token.kind == K::Ident("static".into()) {
                &mut *is_static
            } else {
                &mut *read_only
            };
            if *flag {
                return Err(Diagnostic::new(
                    "duplicate file-scope qualifier",
                    token.span,
                ));
            }
            *flag = true;
        }
        Ok(())
    }

    pub(super) fn array(
        &mut self,
        name: String,
        element_type: Type,
        read_only: bool,
        start: Span,
    ) -> Result<Array, Diagnostic> {
        if element_type == Type::BytePtr {
            return Err(Diagnostic::new("arrays of pointers are not implemented; array elements must be uint8_t, uint16_t, or int16_t", start));
        }
        self.expect(K::LBracket, "'[' before array extent")?;
        if self.is(&K::RBracket) {
            return Err(Diagnostic::new("an explicit constant array extent is required; inferred extents are not implemented", self.token().span));
        }
        let extent = self.expr(0)?;
        let (ty, length) = constant(&extent)?;
        if length == 0 || (ty.is_signed() && (length as i16) < 0) {
            return Err(Diagnostic::new(
                "array extent must be a positive integer constant",
                extent.span,
            ));
        }
        let length = usize::from(length);
        if length * usize::from(element_type.bits() / 8) > 65535 {
            return Err(Diagnostic::new(
                "array storage exceeds the 65535-byte object limit",
                extent.span,
            ));
        }
        self.expect(K::RBracket, "']' after array extent")?;
        if self.is(&K::LBracket) {
            return Err(Diagnostic::new(
                "multidimensional arrays are not implemented",
                self.token().span,
            ));
        }
        let mut values = Vec::new();
        if self.is(&K::Assign) {
            self.bump();
            self.expect(K::LBrace, "a brace-enclosed array initializer")?;
            if self.is(&K::RBrace) {
                return Err(Diagnostic::new("empty array initializers are not supported by C99; use {0} or omit the initializer", self.token().span));
            }
            loop {
                let value = self.expr(0)?;
                if values.len() == length {
                    return Err(Diagnostic::new(
                        "too many initializers for the declared array extent",
                        value.span,
                    ));
                }
                let (_, value) = constant(&value)?;
                // Assignment conversion follows the same integer model as
                // local stores: uint8_t truncates; words retain all 16 bits.
                values.push(value & element_type.mask());
                if !self.is(&K::Comma) {
                    break;
                }
                self.bump();
                if self.is(&K::RBrace) {
                    break;
                }
            }
            self.expect(K::RBrace, "'}' after array initializer")?;
        }
        let end = self
            .expect(K::Semicolon, "';' after array definition")?
            .span;
        values.resize(length, 0);
        Ok(Array {
            name,
            element_type,
            values,
            read_only,
            span: start.join(end),
        })
    }
}

pub(super) fn constant(expr: &Expr) -> Result<(Type, u16), Diagnostic> {
    // A skipped numeric branch may contain undefined arithmetic, but object
    // references and calls are outside this numeric-constant subset anywhere.
    fn numeric(expr: &Expr) -> Result<(), Diagnostic> {
        match &expr.kind {
            ExprKind::Constant(..) => Ok(()),
            ExprKind::Cast(ty, value) if *ty != Type::BytePtr => numeric(value),
            ExprKind::Unary(_, value) => numeric(value),
            ExprKind::Binary(_, lhs, rhs) => {
                numeric(lhs)?;
                numeric(rhs)
            }
            _ => Err(Diagnostic::new(
                "expected a numeric integer constant expression",
                expr.span,
            )),
        }
    }
    fn evaluate(expr: &Expr) -> Result<(Type, u16), Diagnostic> {
        let failure = |error: EvalError| {
            Diagnostic::new(format!("invalid constant expression: {error}"), expr.span)
        };
        match &expr.kind {
            ExprKind::Constant(ty, value) => Ok((*ty, *value)),
            ExprKind::Cast(ty, value) => Ok((*ty, evaluate(value)?.1 & ty.mask())),
            ExprKind::Unary(op, value) => {
                let (ty, value) = evaluate(value)?;
                let ty = ty.promoted();
                match op {
                    AstUnary::Plus => Ok((ty, value)),
                    AstUnary::LogicalNot => Ok((Type::I16, u16::from(value == 0))),
                    AstUnary::Neg => {
                        Ok((ty, eval_unary(UnaryOp::Neg, ty, value).map_err(failure)?))
                    }
                    AstUnary::BitNot => {
                        Ok((ty, eval_unary(UnaryOp::Not, ty, value).map_err(failure)?))
                    }
                }
            }
            ExprKind::Binary(op, lhs, rhs) => {
                let (left_type, left) = evaluate(lhs)?;
                if matches!(op, AstBinary::LogicalAnd) && left == 0 {
                    return Ok((Type::I16, 0));
                }
                if matches!(op, AstBinary::LogicalOr) && left != 0 {
                    return Ok((Type::I16, 1));
                }
                let (right_type, right) = evaluate(rhs)?;
                let left_type = left_type.promoted();
                let right_type = right_type.promoted();
                let ty = if matches!(op, AstBinary::Arithmetic(BinOp::Shl | BinOp::Shr)) {
                    left_type
                } else if left_type == Type::U16 || right_type == Type::U16 {
                    Type::U16
                } else {
                    Type::I16
                };
                match op {
                    AstBinary::Arithmetic(op) => {
                        Ok((ty, eval_binary(*op, ty, left, right).map_err(failure)?))
                    }
                    AstBinary::Compare(op) => Ok((Type::I16, cfg::compare(*op, ty, left, right))),
                    AstBinary::LogicalAnd | AstBinary::LogicalOr => {
                        Ok((Type::I16, u16::from(right != 0)))
                    }
                }
            }
            _ => unreachable!("constant expression syntax was checked first"),
        }
    }
    numeric(expr)?;
    evaluate(expr)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_all(source: &str, name: &str, args: &[u16], expected: u16) {
        for program in [
            parse(source).unwrap(),
            crate::compile(source, false).unwrap(),
            crate::compile(source, true).unwrap(),
        ] {
            assert_eq!(
                cfg::execute_program(&program, name, args)
                    .unwrap()
                    .return_value,
                expected
            );
        }
    }

    #[test]
    fn file_scope_storage_preserves_types_qualifiers_extents_and_zero_fill() {
        let program = parse("#include <stdint.h>\nstatic const uint8_t bytes[2+2] = {255,256,-1,};\nuint16_t const words[(1<<2)-1]={0xabcd,65535u};\nstatic int16_t signed_words[3]={-1,(int16_t)0x8000u};\nuint8_t empty[4];").unwrap();
        assert!(program.functions.is_empty());
        assert_eq!(program.arrays.len(), 4);
        assert_eq!(program.arrays[0].values, [255, 0, 255, 0]);
        assert_eq!(program.arrays[0].element_type, Type::U8);
        assert!(program.arrays[0].read_only);
        assert_eq!(program.arrays[1].values, [0xabcd, 65535, 0]);
        assert!(program.arrays[1].read_only);
        assert_eq!(program.arrays[2].values, [65535, 32768, 0]);
        assert_eq!(program.arrays[2].element_type, Type::I16);
        assert!(!program.arrays[2].read_only);
        assert_eq!(program.arrays[3].values, [0; 4]);
    }

    #[test]
    fn numeric_initializers_follow_c16_promotions_and_short_circuiting() {
        let program = parse("#include <stdint.h>\nuint16_t a[3==3]={((uint8_t)255+1)>>1};\nuint8_t b[2] = {0 && (1<<16), 1 || (32767+1)};\nint16_t c[2] = {-8>>1, ~0};").unwrap();
        assert_eq!(program.arrays[0].values, [128]);
        assert_eq!(program.arrays[1].values, [0, 1]);
        assert_eq!(program.arrays[2].values, [(-4i16) as u16, 65535]);
        for source in [
            "uint16_t a[1]={32767+1};",
            "uint16_t a[1]={1<<16};",
            "uint16_t a[1]={-(int16_t)0x8000u};",
            "uint8_t a[1]={f()};uint8_t f(void){return 1;}",
            "const uint8_t a[1]={1};uint8_t b[a[0]];",
            "uint8_t a[1]={0 && f()};uint8_t f(void){return 1;}",
            "uint8_t a[(volatile uint8_t *)0];",
        ] {
            assert!(parse(source).is_err(), "{source}");
        }
    }

    #[test]
    fn array_indices_and_elements_keep_distinct_types_in_the_cfg() {
        let source = "#include <stdint.h>\nuint8_t bytes[300];int16_t words[300];\nuint16_t f(uint8_t small,int16_t signed_index,uint16_t index){bytes[small]=511;words[signed_index]=-1;return bytes[index]+words[index];}";
        let program = parse(source).unwrap();
        let body = program.functions[0].cfg.as_ref().unwrap();
        let mut indices = Vec::new();
        let mut elements = Vec::new();
        for instruction in body.blocks.iter().flat_map(|block| &block.instructions) {
            match instruction {
                cfg::Inst::ArrayLoad {
                    index,
                    dest,
                    element_type,
                    ..
                } => {
                    indices.push(body.value_types[*index]);
                    elements.push(*element_type);
                    assert_eq!(body.value_types[*dest], *element_type);
                }
                cfg::Inst::ArrayStore {
                    index,
                    value,
                    element_type,
                    ..
                } => {
                    indices.push(body.value_types[*index]);
                    elements.push(*element_type);
                    assert_eq!(body.value_types[*value], *element_type);
                }
                _ => {}
            }
        }
        assert_eq!(indices, [Type::U8, Type::I16, Type::U16, Type::U16]);
        assert_eq!(elements, [Type::U8, Type::I16, Type::U8, Type::I16]);
        run_all(source, "f", &[255, 255, 255], 254);
    }

    #[test]
    fn indexing_observes_precedence_parentheses_and_assignment_conversion() {
        let source = "#include <stdint.h>\nuint8_t a[4]={1,2,3,4};uint16_t b[4];\nuint16_t f(void){(a)[1+1]=511;b[a[0]]=a[2]+1;return b[1]+a[0]*a[1];}";
        run_all(source, "f", &[], 258);
    }

    #[test]
    fn stores_evaluate_index_then_rhs_exactly_once_and_keep_unused_index_effects() {
        let source = "#include <stdint.h>\nuint8_t counts[3];uint16_t values[4];\nuint16_t index(void){counts[0]=counts[0]+1;return 1;}\nuint16_t value(void){counts[1]=counts[1]+1;counts[2]=counts[0];return 65535u;}\nuint16_t f(void){values[index()]=value();values[index()];return values[1]==65535u && counts[0]==2 && counts[1]==1 && counts[2]==1;}";
        run_all(source, "f", &[], 1);
    }

    #[test]
    fn scalar_shadowing_is_legal_but_indexing_it_is_an_explicit_error() {
        run_all("#include <stdint.h>\nuint8_t a[2]={3,4};uint16_t f(void){{uint8_t a=7;a=8;}return a[1];}", "f", &[], 4);
        run_all(
            "#include <stdint.h>\nuint8_t a[2];uint16_t f(uint8_t a){return a;}",
            "f",
            &[7],
            7,
        );
        for body in ["uint8_t a=0;return a[0];", "{uint8_t a=0;a[0]=1;}return 0;"] {
            let source = format!("uint8_t a[2];uint16_t f(void){{{body}}}");
            let error = parse(&source).unwrap_err();
            assert!(
                error.message.contains("shadows the file-scope array"),
                "{error}"
            );
        }
        assert!(parse("uint8_t a[2];uint16_t f(void){return a();}")
            .unwrap_err()
            .message
            .contains("array, not a function"));
    }

    #[test]
    fn array_names_enter_file_scope_at_their_declaration() {
        for expression in ["later[0]", "later", "later()"] {
            let source = format!(
                "#include <stdint.h>\nuint16_t f(void){{return {expression};}}\nuint8_t later[2];"
            );
            let error = parse(&source).unwrap_err();
            assert!(
                error.message.contains("not declared before this use"),
                "{error}"
            );
            assert!(error.render(&source).starts_with("2:"));
        }
        run_all(
            "#include <stdint.h>\nuint16_t f(uint8_t later){return later;}uint8_t later[2];",
            "f",
            &[3],
            3,
        );
        run_all(
            "#include <stdint.h>\nuint8_t early[2]={3,7};uint16_t f(void){return early[1];}",
            "f",
            &[],
            7,
        );
        // Resolving forward function signatures remains an independent,
        // deliberately supported part of this frontend's call contract.
        run_all("#include <stdint.h>\nuint16_t f(void){return g();}uint8_t table[1]={9};uint16_t g(void){return table[0];}", "f", &[], 9);
    }

    #[test]
    fn constant_bad_indices_diagnose_except_in_provably_skipped_code() {
        for source in [
            "uint8_t a[2];uint16_t f(void){return a[-1];}",
            "uint8_t a[2];uint16_t f(void){a[2]=0;return 0;}",
            "uint8_t a[65535u];uint16_t f(void){return a[(int16_t)0x8000u];}",
        ] {
            assert!(parse(source)
                .unwrap_err()
                .message
                .contains("outside the declared extent"));
        }
        run_all(
            "#include <stdint.h>\nuint8_t a[2];uint16_t f(void){if(0){a[-1]=0;}return 0&&a[2];}",
            "f",
            &[],
            0,
        );
        let source = "uint8_t a[65535u];uint16_t f(int16_t i){return a[i];}";
        let program = parse(source).unwrap();
        assert!(cfg::execute_program(&program, "f", &[32768]).is_err());
    }

    #[test]
    fn malformed_or_unsupported_arrays_never_silently_change_shape() {
        for source in [
            "uint8_t a[0];",
            "uint8_t a[-1];",
            "uint16_t a[32768u];",
            "uint8_t a[] = {1};",
            "uint8_t a[2][2];",
            "uint8_t a[2]={1,2,3};",
            "uint8_t a[2]={};",
            "uint8_t a[2]=1;",
            "uint8_t a[2]={{1}};",
            "uint8_t a[2]={[0]=1};",
            "volatile uint8_t *a[2];",
            "uint8_t a[2],b[2];",
            "uint32_t a[2];",
            "int8_t a[2];",
            "uint8_t a[2];uint8_t a[3];",
            "uint8_t a[2];uint8_t a(void){return 0;}",
            "uint8_t a(void){return 0;}uint8_t a[2];",
            "uint8_t peek[2];",
            "uint16_t f(void){uint8_t a[2];return 0;}",
            "uint16_t f(uint8_t a[2]){return a[0];}",
            "uint8_t a[2];uint16_t f(void){return a;}",
            "uint8_t a[2];uint16_t f(void){a=1;return 0;}",
            "uint8_t a[2];uint16_t f(void){return &a[0];}",
            "uint8_t a[2];uint16_t f(void){return a[0][1];}",
            "uint8_t a[2];uint16_t f(void){a[0]++;return 0;}",
            "uint8_t a[2];uint16_t f(void){return a[toptr(0)];}",
            "const uint8_t a[2];uint16_t f(void){if(0)a[0]=1;return 0;}",
        ] {
            let error = parse(source).unwrap_err();
            assert!(
                error.span.start <= error.span.end && error.span.end <= source.len(),
                "{source}"
            );
        }
        assert_eq!(
            parse("uint8_t a[65535u];").unwrap().arrays[0].values.len(),
            65535
        );
        assert_eq!(
            parse("uint16_t a[32767];").unwrap().arrays[0].values.len(),
            32767
        );
    }

    #[test]
    fn array_diagnostics_retain_original_source_lines() {
        let source="#include <stdint.h>\r\nconst uint8_t a[2]={1,2};\r\nuint16_t f(void){\r\n    a[0]=3;\r\n    return 0;\r\n}";
        let error = parse(source).unwrap_err();
        assert!(error.message.contains("read-only array"));
        assert!(error.render(source).starts_with("4:5:"));
    }
}
