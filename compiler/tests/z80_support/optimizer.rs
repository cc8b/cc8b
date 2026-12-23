// Test the native machine pass directly, with the same sibling cost
// module as in the compiler. Keep its backend-only API private.
#[path = "../../src/targets/call_weights.rs"]
mod call_weights;
#[path = "../../src/targets/z80/backend/machine.rs"]
mod machine;
