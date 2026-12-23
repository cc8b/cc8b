//! Layout fields consumed by the selected-instruction tests. Both harnesses
//! use the production symbol resolver without exposing backend internals.
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Frame {
    pub(super) base: usize,
    pub(super) size: usize,
    pub(super) isolated: bool,
    pub(super) locals: Vec<usize>,
    pub(super) values: Vec<Option<usize>>,
    pub(super) result: usize,
    pub(super) outgoing: BTreeMap<usize, usize>,
    pub(super) callee_slots: BTreeMap<String, (usize, usize)>,
}
