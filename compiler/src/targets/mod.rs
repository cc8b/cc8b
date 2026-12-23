//! Processor-specific implementations. Frontends and shared optimizations
//! stay in the parent crate. Each CPU owns its lowering and machine code.
mod call_weights;
pub mod mos6502;
pub mod w65816;
pub mod z80;
