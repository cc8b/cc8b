# Compiler and assembly tools

For a user installation, follow [Install](../../README.md#install). To keep the binaries
in the checkout instead, use Make, stable Rust and Cargo at the repository root.

```sh
make
export PATH="$PWD/compiler/target/release:$PATH"
mkdir -p work
```

Use `make test` for the Rust suites and Python utility checks. Use `make test-c`
for portable C examples with Clang and GNU GCC. Native tests also need the
cc65 tools and Pasmo.

Without Make, use `cargo build --locked --release --manifest-path compiler/Cargo.toml --bins`.
The default output directory is `compiler/target/release/`. On Windows the
executables have an `.exe` suffix.

[Worked C examples](EXAMPLES.md) · [Port builds](#build-and-test-directories) ·
[Emulators](#optional-emulators) · [Verification](#verification)

## Compile C

Compile the [sample byte routines](../../compiler/examples/byte_kernels.c)
to assembly. These commands work without an external assembler.

```sh
cc8b --target 6502 --stats compiler/examples/byte_kernels.c -o work/kernels-6502.asm
cc8b --target 65816 --entry tile_index compiler/examples/byte_kernels.c -o work/tile-65816.asm
cc8b --target z80 --entry tile_index compiler/examples/byte_kernels.c -o work/tile-z80.asm
```

Run `eightbit-explorer` and open [127.0.0.1:8765](http://127.0.0.1:8765).
Choose **NMOS 6502** or **Z80** under **Target** to inspect the assembly
and compare function costs. Stop the server with Ctrl+C.

| Guide | What it covers |
| --- | --- |
| [cc8b](CC8B.md) | Compiling C routines, optimizing whole programs and linking native code |
| [Compiler and library responsibilities](CC8B.md#compiler-and-library-responsibilities) | When to inline, when to call a library and what floating point costs |
| [Current language and runtime limits](CC8B.md#current-language-and-runtime-limits) | Calling conventions, storage and library support in the current compiler |
| [65816](CC8B.md#native-65816-target) | Native mode, near pointers and banked memory |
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
printf '\311' > work/return.bin
da8b --target z80 work/return.bin -o work/return.asm
as8b work/return.asm -o work/return-rebuilt.bin
cmp work/return.bin work/return-rebuilt.bin
```

See [da8b and as8b](DA8B.md) for instruction syntax, Commodore `.prg` round
trips and control-flow hints.

For hardware integration, see the [X16 porting guide](../x16/README.md). For compiler
implementation details, see the [optimization pipeline](../internals/PIPELINE.md).

## Optional emulators

For X16 development, run `make emulator` to install the optional
[emulator and system firmware](../../tools/x16_compat/README.md) in `emulator/`.
Keep external projects in independent checkouts under `ports/`. Git
ignores both directories. The tools build and test without them. To boot the emulator, run
`emulator/x16emu -rom emulator/rom.bin`.

For the Wildbits K2, `make k2-run` clones the
[Rust emulator](https://github.com/benjcooley/wildbitsk2-emu) into
`emulators/wildbitsk2-emu/` and boots the verified firmware. The checkout
stays independent of cc8b. `make k2-probe` runs a [standalone C example](../../tools/k2/README.md)
in both CPU modes without downloading firmware.

## Build and test directories

With a compatible checkout in `ports/`, run `make ports` to list its targets.
`make all` builds the tools and every supported package. The compiler tools
stay under `compiler/target/release/`. Git ignores both `build/` and `work/`.

| Command | Output |
| --- | --- |
| `make x16`, `make k2`, `make c64` | One folder per program with launch notes and required files under `build/<platform>/` |
| `make sdl` | Standalone desktop executables for all three operating systems |
| `make windows`, `make mac`, `make linux` | One executable per program under `build/windows/`, `build/mac/` or `build/linux/` |
| `make build/PLATFORM/PORT` | One program for the selected platform |
| `make test/PORT` | Local checks in `work/` |

The ports checkout describes the SDKs and local inputs for each target.
The complete desktop build uses macOS for the universal Mac executable,
MinGW-w64 for Windows and a local Docker installation for Linux.

`make clean-work` removes the disposable `work/` directory, including
intermediate files, test builds and captures. `make clean-build` removes
the packages. `make clean` removes both directories. Move any saves you want
to keep outside these directories before cleaning.

## Verification

Run `make check` to type-check the Rust targets, `make test` for the Rust
and Python suites, and `make test-c` to compare the C examples under GCC
and Clang. Full validation also uses Python 3, ca65, ld65, od65 and Pasmo.
The [benchmarks](../internals/BENCHMARKS.md) compare generated routines
with handwritten assembly.
