# Tool internals

Start with the [compilation pipeline](PIPELINE.md) to trace a C expression
from parsing through optimization, register allocation and assembly.
The default 6502 path can compare several instruction sequences for a
small function. With `--whole-program`, the 6502, 65816 and Z80 backends share
a [C frontend](../../compiler/src/c99/) that tracks memory operations and
calls before each backend chooses instructions for its CPU. The
[processor directory guide](../../compiler/src/targets/README.md) lists the
compiler, assembler, disassembler and linker files for each CPU.

Use the [cc8b guide](../tools/CC8B.md) for build options and the
[explorer](../tools/EXPLORER.md) to compare generated code. For an existing
binary, [da8b](../../compiler/src/da8b/flow.rs) follows control flow from
known entry points. [as8b](../../compiler/src/as8b/assemble.rs) resolves
labels and encodes the listing in two passes. The tools share a
[processor registry](../../compiler/src/asm_target.rs). The
[round-trip guide](../tools/DA8B.md) shows how to check the rebuilt bytes.

[Control flow and assembly](ASSEMBLY.md) describes instruction boundaries
and shared bytes. [Code generation](CODEGEN.md) explains how cc8b chooses
instructions and tracks live values.

The [optimization inventory](OPTIMIZATIONS.md) links individual transformations
to the Rust code that implements them. See [performance results](../PERFORMANCE.md)
for compiler comparisons and Z80 ROM measurements.

## Reading the measurements

Run `make test` at the repository root for the Rust compiler, assembler,
disassembler and X16 budget suites. Run `make test-c` for the portable
C examples. Individual Cargo commands below select a smaller suite.

## 6502 and 65816 code generation

- [Register allocation](REGISTER_ALLOCATION.md) explains when A, X and Y can
  hold values across branches and how flag liveness limits instruction removal.
- [Handwritten benchmarks](BENCHMARKS.md) compare generated functions with
  independent 6502 routines using actual instruction bytes and cycle counts.
- The [optimization checklist](6502-OPTIMIZATIONS.md) tracks which Z80
  optimizations carry over to the 6502 and 65816 and how to test them.

```sh
cargo test --release --manifest-path compiler/Cargo.toml --test handwritten
```

## Z80 code generation

The [Z80 target guide](../tools/Z80.md) covers the calling convention, memory
layout, optimization flags and validation commands. [Instruction selection](CODEGEN.md#z80)
describes register reuse, address calculations and control flow.
Compare selected operations against handwritten references and independently
executed bytes with the native test suite.

```sh
cargo test --release --manifest-path compiler/Cargo.toml --test z80_native
```
