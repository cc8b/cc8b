//! Native Z80 emission from the shared memory-aware C IR. The C frontend and
//! semantic optimizations are shared with 6502; instruction lowering, calling
//! convention, assembly syntax and image layout belong to this target.
pub mod backend;
use crate::c99::{copy, cse};
mod globals;
pub mod link;
mod loops;
