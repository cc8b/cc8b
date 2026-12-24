//! Whole-program native C compilation. Unlike the kernel path, this path owns
//! aggregate storage and a call ABI, and never executes an interpreter at run
//! time. Its conservative first passes share machine-code correctness tests.
pub use crate::targets::mos6502::{backend, link};
pub(crate) mod aggregate_copy;
pub(crate) mod byte_loop;
pub(crate) mod call_graph;
pub(crate) mod conditional_shift;
pub(crate) mod copy;
pub(crate) mod cse;
pub(crate) mod cursor;
pub(crate) mod extract;
pub mod frontend;
mod initializers;
pub mod ir;
pub(crate) mod layout;
pub(crate) mod merge;
pub(crate) mod native_inline;
pub mod opt;
pub(crate) mod ordering;
pub mod preprocess;
pub mod range;
mod repetition;
pub(crate) mod reroll;
pub(crate) mod rotate_plan;
pub(crate) mod stride;
pub(crate) mod switch_plan;
pub mod verify;

pub fn compile(
    source: &str,
    defines: &[(String, String)],
    roots: &[String],
    optimize: bool,
) -> Result<ir::Program, String> {
    compile_with_roots(
        source,
        defines,
        (!roots.is_empty()).then_some(roots),
        optimize,
    )
}

/// `None` selects main (or every definition if there is no main); an explicit
/// empty root list preserves every definition, matching --keep-all-functions.
pub fn compile_with_roots(
    source: &str,
    defines: &[(String, String)],
    roots: Option<&[String]>,
    optimize: bool,
) -> Result<ir::Program, String> {
    compile_with_options(source, defines, roots, optimize, false)
}

/// Debug contracts check unproved assumptions before they can affect execution.
/// Proof requirements and explicit assertions are independent of this option.
pub fn compile_with_options(
    source: &str,
    defines: &[(String, String)],
    roots: Option<&[String]>,
    optimize: bool,
    debug_contracts: bool,
) -> Result<ir::Program, String> {
    let source = preprocess::preprocess(source, defines)?;
    compile_preprocessed(&source, roots, optimize, debug_contracts)
}

/// Compile text returned by `preprocess`. Interactive clients can check the
/// expanded tokens once and reuse the same translation unit for O0 and O1.
pub fn compile_preprocessed(
    source: &str,
    roots: Option<&[String]>,
    optimize: bool,
    debug_contracts: bool,
) -> Result<ir::Program, String> {
    let mut program = frontend::parse(source, roots.unwrap_or(&[]))?;
    if roots.is_some_and(|roots| roots.is_empty()) {
        program.roots = program
            .functions
            .iter()
            .map(|function| function.name.clone())
            .collect();
    }
    verify::verify(&program)?;
    if optimize {
        opt::optimize(&mut program)?;
    }
    range::resolve(&mut program, debug_contracts)?;
    if optimize {
        // Removing discharged contracts also exposes their predicate temporaries
        // to dead-code elimination. Guards retain their original operands.
        opt::optimize(&mut program)?;
    }
    verify::verify(&program)?;
    Ok(program)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ir::{Inst, ValueType};

    #[test]
    fn far_memory_requires_the_reserved_signatures_even_after_a_header() {
        for declaration in [
            "uint8_t __cc8b_peek_far;",
            "uint16_t __cc8b_peek_far(uint8_t, uint16_t);",
            "uint8_t __cc8b_peek_far(int8_t, uint16_t);",
            "uint8_t __cc8b_peek_far(uint8_t, uint8_t *);",
            "uint8_t __cc8b_peek_far(uint8_t b, uint16_t p) { return b; }",
            "uint8_t __cc8b_poke_far(uint8_t, uint16_t, uint8_t);",
            "void __cc8b_poke_far(uint8_t, uint16_t, int8_t);",
            "void __cc8b_poke_far(uint8_t, uint16_t);",
            "void __cc8b_poke_far(uint8_t b, uint16_t p, uint8_t v) {}",
        ] {
            let source = format!("#include <cc8b.h>\n{declaration}\nvoid entry(void) {{}}");
            let message = compile(&source, &[], &[], true).unwrap_err();
            assert!(
                message.contains("reserved far-memory intrinsic"),
                "{message}"
            );
        }
    }

    #[test]
    fn far_memory_preserves_byte_transactions_and_full_offset_demand() {
        let source = r#"
            #include <cc8b.h>
            void entry(uint8_t bank, uint16_t p) {
                uint16_t offset = p + 0x1200u;
                (void)eb_peek_far(bank, offset);
                (void)eb_peek_far(bank, offset);
                eb_poke_far(bank, offset, eb_peek_far(bank, offset));
                eb_poke_far(bank, offset, 0x1ffu);
            }
        "#;
        for optimize in [false, true] {
            let program = compile(source, &[], &[], optimize).unwrap();
            let f = &program.functions[0];
            let mut effects = String::new();
            for inst in &f.instructions {
                let (bank, offset, value) = match *inst {
                    Inst::FarLoad { dst, bank, offset } => {
                        effects.push('R');
                        (bank, offset, dst)
                    }
                    Inst::FarStore { bank, offset, src } => {
                        effects.push('W');
                        (bank, offset, src)
                    }
                    _ => continue,
                };
                assert_eq!(f.values[bank], ValueType::BYTE);
                assert_eq!(f.values[offset], ValueType::WORD);
                assert_eq!(f.values[value], ValueType::BYTE);
                for id in [bank, offset, value] {
                    let mut broken = program.clone();
                    broken.functions[0].values[id].signed = true;
                    assert!(verify::verify(&broken).is_err());
                }
            }
            assert_eq!(effects, "RRRWW");
        }
    }

    #[test]
    fn far_memory_invalidates_bank_zero_facts_and_escaped_local_stores() {
        for operation in [
            "(void)eb_peek_far(0u, offset)",
            "eb_poke_far(0u, offset, 9u)",
        ] {
            let source = format!(
                "#include <cc8b.h>\nuint8_t value; void entry(uint16_t offset) {{\n\
                 value = 7u; {operation}; /*@ prove(value == 7u); @*/ }}"
            );
            for optimize in [false, true] {
                let message = compile(&source, &[], &[], optimize).unwrap_err();
                assert!(message.contains("could not prove"), "{message}");
            }
        }
        let source = "#include <cc8b.h>\nuint8_t entry(void) { uint8_t x = 7u;\n\
                      eb_poke_far(0u, (uint16_t)&x, 9u); return x; }";
        let program = compile(source, &[], &[], true).unwrap();
        let code = &program.functions[0].instructions;
        let write = code
            .iter()
            .position(|i| matches!(i, Inst::FarStore { .. }))
            .unwrap();
        assert!(code[..write]
            .iter()
            .any(|i| matches!(i, Inst::Store { .. })));
        assert!(code[write + 1..]
            .iter()
            .any(|i| matches!(i, Inst::Load { .. })));
    }

    #[test]
    fn far_memory_keeps_discarded_helper_reads_and_prevents_loop_replacement() {
        let source = r#"
            #include <cc8b.h>
            static uint8_t read_status(void) { return eb_peek_far(1u, 2u); }
            void entry(uint8_t *p, uint8_t n) {
                (void)read_status();
                while (n) { *p++ = 42u; (void)eb_peek_far(0u, 3u); --n; }
            }
        "#;
        let program = compile(source, &[], &["entry".into()], true).unwrap();
        let code = || program.functions.iter().flat_map(|f| &f.instructions);
        assert_eq!(
            code().filter(|i| matches!(i, Inst::FarLoad { .. })).count(),
            2
        );
        assert!(!code().any(|i| matches!(i, Inst::Fill { .. })));
        for f in &program.functions {
            assert!(byte_loop::plans(&program, f, |_| false).is_empty());
        }
    }

    #[test]
    fn bitfields_have_neither_independent_addresses_nor_sizeof() {
        for expression in ["sizeof(s.flag)", "sizeof(p->flag)", "&s.flag"] {
            let source = format!("#include <stdint.h>\ntypedef struct {{ uint8_t flag:1; }} Flags; uint16_t f(void) {{ Flags s={{0}}; Flags *p=&s; return {expression}; }}");
            assert!(compile(&source, &[], &[], true)
                .unwrap_err()
                .contains("bitfield"));
        }
    }
    #[test]
    fn explicit_all_roots_preserve_definitions_even_with_main() {
        let source = "int extra(void) { return 7; } int main(void) { return 0; }";
        let default = compile_with_roots(source, &[], None, true).unwrap();
        assert_eq!(default.functions.len(), 1);
        assert_eq!(default.functions[0].name, "main");
        let all = compile_with_roots(source, &[], Some(&[]), true).unwrap();
        assert_eq!(all.functions.len(), 2);
        assert_eq!(all.roots, ["extra", "main"]);
    }
    #[test]
    fn unused_header_wide_typedefs_are_not_runtime_support() {
        let ok = "#include <stdint.h>\nuint16_t f(void) { return sizeof(uint64_t); }";
        assert!(compile(ok, &[], &["f".into()], true).is_ok());
        let bad = "#include <stdint.h>\nuint64_t f(uint64_t x) { return x + 1; }";
        assert!(compile(bad, &[], &["f".into()], true)
            .unwrap_err()
            .contains("64-bit"));
    }
}
