# Native Z80 test oracle

`mod.rs` is a test-only interpreter for the documented base, CB and ED instructions
emitted by cc8b. It is independent of the compiler's IR evaluator and emitter.
The compiler and its output never depend on this interpreter. Unsupported
opcodes, including IX/IY prefixes and undocumented SLL, produce an error.

`z80_native.rs` assembles emitted assembly with Pasmo (or `CC8B_PASMO`), loads the
actual image and initialized RAM, zeroes BSS, and executes the exported functions.
Each call begins with deliberately hostile register/flag values. ROM writes,
unknown RAM writes, instruction fetches outside code, unbalanced/overflowing
stacks and instruction-budget overruns fail. The whole `$ff00` page is reserved
for the stack; the test convention starts SP at `$fffe` and treats a return PC of
`$ffff` as completion. Data and stack accesses can be traced in byte order. Optional PC profiling
accumulates instruction T-states across calls and can be paused without clearing
its counters; the 65536-entry profile is allocated only when enabled.

Independent CPU tests exhaust ADD/ADC/SUB/SBC byte operands and carry inputs,
exercise every left word against ADC/SBC boundary operands, and exhaust ADC/DAA
with both incoming carries, including malformed BCD. Hardcoded fixtures check
flags, shifts, rotates, stack/word bus order, cycle counts and block transfers.
In particular, LDI/LDIR with BC=0 performs a transfer and wraps BC to 65535.

The C differential corpus executes raw and optimized IR through the same native
backend. It checks exhaustive byte pairs; selected word/dword edges, shifts,
rotates, signed comparisons/casts/division; BCD at every supported width; aliasing,
aggregate arguments/results, bitfields, initialized pointers, escaped field
addresses, volatile access order, guards, calls and zero-count loops. Direct IR
cases cover mutable source/result aliases, every rotate distance, constant shifts,
constant arithmetic identities and zero-comparison operand ordering. Private-call
corpora check packed register arguments, captured snapshots, old results surviving
later calls, volatile formal initialization, caller-frame pointers, exported and
address-escaped memory interfaces, sign/zero-extended returns and tail-call stacks.
Focused direct-IR cases run all four register-ABI/CFG-retention configurations. Source-level
results are compared with independently calculated Rust expectations and programs
compiled by both Clang and GNU GCC. Handwritten assembly separately checks small
arithmetic/BCD kernels and records their code size and execution cost.

The C references use `<cc8b.h>` and fixed-width types. Test inputs exclude division
by zero and signed MIN/-1. Explicit widening avoids host signed-int overflow.
Shift counts are masked below the operand width. Signed right shifts and narrowing
casts deliberately test the two's-complement/arithmetic-shift behavior shared by
cc8b, Clang and GCC. Host pointer comparisons use valid objects; target-only page
crossing tests use an equivalent naturally aligned host object.

Run from the repository root:

```sh
cargo test --release --manifest-path compiler/Cargo.toml --test z80_native
```

Pasmo, Clang and a real GNU GCC (not Apple's `gcc` alias) must be available. This is
an instruction-semantic oracle, not a machine emulator: it does not model external
I/O, video, sound, interrupts, contention or a particular Z80 computer.
