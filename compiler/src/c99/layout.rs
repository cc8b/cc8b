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
}
