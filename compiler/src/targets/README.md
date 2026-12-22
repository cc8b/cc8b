# Processor targets

Each CPU has a directory here. [The compiler driver](../main.rs) selects
a backend after parsing the C file. The assembler and disassembler use
their own [processor registry](../asm_target.rs). Support for one tool
does not imply support for the others.

| Target | C compilation | Assembly and disassembly | Linking |
| --- | --- | --- | --- |
| [NMOS 6502](mos6502/mod.rs) | [Scalar kernels](mos6502/kernel/mod.rs) and [whole programs](mos6502/backend/mod.rs) | [as8b](mos6502/assemble.rs) and [da8b](mos6502/disassemble.rs) | [ca65 and ld65](mos6502/link.rs) |
| [W65C816](w65816/mod.rs) | Whole programs using the shared MOS allocator, near pointers and [24-bit data access](w65816/far.rs) | ca65 accepts the compiler output. as8b and da8b lack a 65816 mode. | [MOS flat linker](mos6502/link.rs) |
| [Z80](z80/mod.rs) | [Whole programs](z80/backend/mod.rs) | [as8b](z80/assemble.rs) and [da8b](z80/disassemble.rs) | [Pasmo](z80/link.rs) |
| MC6809 | — | [as8b](mc6809/assemble.rs) and [da8b](mc6809/disassemble.rs) | — |
| 68000 | — | [as8b](m68k/assemble.rs) and [da8b](m68k/disassemble.rs) | — |
| 386 real mode | — | [as8b](i386/encode.rs) and [da8b](i386/decode.rs) | — |

See the [assembly tool guide](../../../docs/tools/DA8B.md#cpu-selection)
for processor IDs, supported instruction subsets and image formats.

The [6502 machine model](mos6502/machine/mod.rs) describes instruction
effects and register liveness. The [kernel search](mos6502/search.rs)
uses these costs when choosing between candidate programs. The 65816
selector uses the same byte-level effects to decide where a wider
accumulator is safe. Z80 has a separate [machine model](z80/backend/machine.rs).

Keep CPU-independent parsing, IR and optimization in the shared modules.
The [whole-program frontend](../c99/mod.rs) serves all three C targets.
The [library](../lib.rs) re-exports the original public module paths so
existing Rust callers can continue using `mos6502`, `machine`, `search`,
`z80`, `c99::backend` and `c99::link`.

After changing a target, run `make check` and `make test` from the project
root. For native 65816 execution and program loading, run `make test-k2`.
See [the pipeline guide](../../../docs/internals/PIPELINE.md) for the
selection and optimization stages.
