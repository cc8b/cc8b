//! Whole-program native C compilation. Unlike the kernel path, this path owns
//! aggregate storage and a call ABI, and never executes an interpreter at run
//! time. Its conservative first passes share machine-code correctness tests.
pub use crate::targets::mos6502::{backend, link};
pub(crate) mod byte_loop;
pub mod frontend;
pub mod ir;
pub mod opt;
pub(crate) mod ordering;
pub mod preprocess;
pub mod range;
pub(crate) mod rotate_plan;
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
