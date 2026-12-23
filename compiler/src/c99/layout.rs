//! Target layout queries used by native IR selection proofs.
use super::ir::*;
use std::collections::BTreeSet;

/// Only values guaranteed to emit no instructions may separate the
/// publication and its carry consumer. Each backend owns that guarantee.
pub(crate) trait Layout {
    fn constant(&self, value: ValueId) -> Option<u32>;
    fn address(&self, value: ValueId) -> Option<(&str, i32)>;
    fn local_name(&self, function: &Function, id: usize) -> String;
    fn global_name(&self, program: &Program, name: &str) -> String;
    fn private_locals(&self, function: &Function) -> BTreeSet<usize>;

    /// Resolve only fixed, relocatable object addresses. A local, a
    /// function symbol or a computed pointer cannot seed a global walk.
    fn object_address(&self, program: &Program, value: ValueId) -> Option<(usize, i32)> {
        let (symbol, offset) = self.address(value)?;
        let object = program
            .objects
            .iter()
            .position(|o| self.global_name(program, &o.name) == symbol)?;
        Some((object, offset))
    }
}
