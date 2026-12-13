//! NMOS 6502 code generation. Scalar kernels and whole programs share
//! machine instruction semantics but have different calling conventions.
pub mod backend;
pub mod kernel;
pub mod link;
pub mod machine;
pub mod search;

pub use kernel::*;
