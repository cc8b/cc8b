# Compiler and assembly tools

Run these commands from the repository root with Make, stable Rust and Cargo.
The examples use the default Cargo output directory.

```sh
make
export PATH="$PWD/compiler/target/release:$PATH"
mkdir -p build
```

Use `make test` for the Rust suites and Python utility checks. Use `make test-c`
for portable C examples with Clang and GNU GCC. Native tests also need the
cc65 tools and Pasmo.

## Compile C

Compile the [sample byte routines](../../compiler/examples/byte_kernels.c)
to assembly. Both commands work without an external assembler.

```sh
cc8b --target 6502 --stats compiler/examples/byte_kernels.c -o build/kernels-6502.asm
cc8b --target z80 --entry tile_index compiler/examples/byte_kernels.c -o build/tile-z80.asm
```

Run `eightbit-explorer` and open [127.0.0.1:8765](http://127.0.0.1:8765).
Choose **NMOS 6502** or **Z80** under **Target** to inspect the assembly
and compare function costs. Stop the server with Ctrl+C.

| Guide | What it covers |
| --- | --- |
| [cc8b](CC8B.md) | C subset, 6502 code generation, whole programs and linking |
| [Z80](Z80.md) | Z80 options, Pasmo, calling convention and memory layout |
| [Compiler explorer](EXPLORER.md) | Examples, optimization controls and local HTTP API |
| [Runtime](RUNTIME.md) | Kernel memory access, output hooks and formatted text |
| [Contracts](CONTRACTS.md) | Assumptions, proofs and debug checks |
| [Packed BCD](BCD.md) | Decimal addition at four fixed widths |

## Disassemble and rebuild a binary

Try a one-instruction Z80 program. The disassembler records the CPU in the
listing so the assembler can select it automatically. A successful `cmp`
prints nothing.

```sh
printf '\311' > build/return.bin
da8b --target z80 build/return.bin -o build/return.asm
as8b build/return.asm -o build/return-rebuilt.bin
cmp build/return.bin build/return-rebuilt.bin
```

See [da8b and as8b](DA8B.md) for instruction syntax, Commodore `.prg` round
trips and control-flow hints.

For hardware integration, see the [X16 porting guide](../x16/README.md). For compiler
implementation details, see the [optimization pipeline](../internals/PIPELINE.md).
