# da8b and as8b

`da8b` disassembles a program image for the selected processor. `as8b` reads the
processor ID from the listing and rebuilds the binary from the instructions.
Both tools are written in Rust. They can support processors independently
of the C compiler and run without a third-party assembler.

## Round trip a program

Run these commands from the project root. The example builds a tiny Z80
program at `$4000`. It calls a subroutine that increments A, then returns.
The final two bytes hold the address of that subroutine.

Use a matching stable Rust compiler and Cargo. If a package manager's
`rustc` shadows the working rustup toolchain, select the latter for this shell
with `export PATH="$(dirname "$(rustup which rustc)"):$PATH"`.

```sh
cargo build --release --manifest-path compiler/Cargo.toml --bin da8b --bin as8b
export PATH="$PWD/compiler/target/release:$PATH"
da8b --list-targets
mkdir -p work
printf '\315\004\100\311\074\311\004\100' > work/counter.bin
da8b --target z80 --origin 0x4000 --raw work/counter.bin -o work/counter.raw.asm
as8b work/counter.raw.asm -o work/counter-rebuilt.bin
cmp work/counter.bin work/counter-rebuilt.bin
```

A successful `cmp` produces no output. [Add labels and a table](#control-flow)
to inspect the same image with symbolic operands.

## CPU selection

Every generated listing begins with `; CPU: <id>`. The ID names the
instruction set. The next line identifies the assembly dialect. For example,
the following file selects the processor without any command-line CPU flag.

```asm
; CPU: z80
; Zilog Z80 (Pasmo)
org $4000
    ret
```

With no explicit CPU selection, `as8b` reads the header from the leading
comment block. It rejects missing, unknown or conflicting CPU names.
An explicit `--target` or `--cpu` takes precedence. The default output for
`as8b path/name.asm` is `path/name.bin` (or `path/name.prg` for PRG listings).
Use `-o -` for binary stdout.

Both tools expose the same [processor registry](../../compiler/src/asm_target.rs) through
`--list-targets`. Check the installed build for the current list. A board
map identifies the processor and origin of each program separately. A board
can have different instruction sets for the main and sound processors.

| Processor ID | Assembly and disassembly | Word order | Address model |
| --- | --- | --- | --- |
| `6502` | Available | Little-endian | Flat 16-bit NMOS |
| `z80` | Available | Little-endian | Flat 16-bit |
| `mc6809` | Available | Big-endian | Flat 16-bit |
| `8080` | Reserved | Little-endian | Flat 16-bit |
| `8086` | Reserved | Little-endian | Segment and offset |
| `386` | Available | Little-endian | 16-bit DOS segments with 32-bit overrides |
| `68000` | Available | Big-endian | 32-bit logical addresses, even instruction addresses |

Reserved IDs produce a diagnostic until an implementation is available.
For example, selecting an 8080 cannot silently enable Z80 instructions.

## 16-bit DOS and 386 instructions

Select `--target 386` (also `i386`, `80386`, `i80386` or `x86-16`) for real-mode
integer code. The default operand and address sizes are 16 bits. The codec
handles 32-bit overrides independently, including indexed addressing with
a scale factor. It does not implement a 32-bit default code segment, x87 or
the full set of system instructions. The target applies to these two tools
only. It does not select a C compiler backend.

For a flat image, specify the linear listing origin. For a DOS executable
the tools retain the header, relocations, overlay bytes and trailing data.

```sh
da8b --target 386 --origin 0x100 hello.com -o hello.asm
da8b --target 386 game.exe --functions game.tsv -o game.asm
as8b game.asm -o game.check.bin
cmp game.exe game.check.bin
```

With this target, `.exe` selects `--format mz`. Give all MZ hints as **file
offsets** and omit `--origin`. In the absence of explicit roots, traversal
starts at the load image offset plus `16 * CS + IP`. Near transfers use linear
listing coordinates. Direct far transfers preserve the segment and offset
pair. A `--table` entry is four bytes, a little-endian offset followed by a
little-endian segment. A recognized Borland FBOV directory lets the walker
follow resident gateways into overlays and interpret segment fixups there.
For such a file, add `--all-exports` to seed every overlay export as well.

Assembly uses Intel operand order. Use `db`, `dw` and `dd` for bytes, words
and doublewords. A `.ld` suffix selects the register
direction encoding and `.rm` forces the ModR/M form when an alternative exists.
Some byte sequences have several encodings for the same operands. The
listing keeps ambiguous encodings as data when the encoder would choose
different bytes. It also preserves unreached bytes. Byte equality alone
cannot establish code coverage or resolve indirect calls. `as8b` validates
an MZ header from the listing and writes the file unchanged in layout.
It does not recalculate relocations or relink a resized executable.

## Commodore `.prg` images

`da8b` and `as8b` round-trip Commodore `.prg` files (a 2-byte little-endian load
address followed by the image payload, as used by the Commodore 64 and Commander
X16). Inputs ending in `.prg` default to `--format prg`, which reads the load
address from the 2-byte header, emits `; Format: prg` below `; CPU:`, and
detects standard Commodore BASIC `SYS` stubs (keeping the stub bytes as data and
seeding the decimal `SYS` target) when no explicit `--entry` or `--label` is
given.

```sh
da8b --target 6502 game.prg -o game.asm
as8b game.asm -o rebuilt.prg
cmp game.prg rebuilt.prg
```

With no `-o` flag, `as8b` writes `name.prg` when the listing carries
`; Format: prg` (or `--format prg` is passed), prepending the `.org` load
address as two little-endian bytes. Pass `--format raw` (or `bin`) or
`--format prg` to either tool to override the filename extension or `; Format:`
header. `--origin` cannot be combined with PRG input. Because `; Format: prg` is
a comment, external assemblers such as `ca65` still assemble the raw payload
unchanged.

## Current flat-image syntax

The assembler uses two passes. It resolves labels and relative branches
from the actual addresses and ignores all byte comments. The source can
contain one origin, labels, instructions, `db`, `fcb`, `dc.b` or `.byte`, and 16-bit
`dw`, `fdb`, `dc.w` or `.word` values in target byte order. Use decimal, `0x` or `$` for
numbers. On NMOS 6502,
`lda $44` selects zero page and `lda a:$0044` or `lda $0044` forces an absolute
access. A label used as an address has word width in both passes.

This is a flat-image assembler for the dialects emitted by `da8b`. Linker
segments, macros, arbitrary expressions, external symbols and relocatable
objects remain outside this subset. The C compiler still uses its existing
link and assembly tools. Its generated output can include those features.

## Control flow

Start with the bytes above. Label the subroutine at `$4004`, describe the
pointer at `$4006` and save the inferred function index. Then check that the
annotated listing also rebuilds byte for byte.

```sh
da8b --target z80 --origin 0x4000 --entry 0x4000 \
    --label 0x4004=increment --comment '0x4004=Advance the counter in A' \
    --table 0x4006:1 --functions work/counter.tsv \
    work/counter.bin -o work/counter.asm
as8b work/counter.asm -o work/counter-labelled.bin
cmp work/counter.bin work/counter-labelled.bin
```

The default root of a raw image is the load address. Supply repeated `--entry` and `--label`
options to choose roots. A direct call, restart vector or explicitly supplied
table of routine addresses creates a routine candidate. Branches create local
labels. The function index lists addresses, names, explicit entries, calls,
table slots and comments. An entry may be a shared epilogue or dispatch stub.

* `--comment ADDRESS=TEXT` annotates a location without forcing execution.
* `--data ADDRESS:LENGTH` excludes bytes from decoding. A path cannot cross
  a marked boundary. `--table ADDRESS:COUNT` reads COUNT native routine
  pointers (two bytes on flat 16-bit targets, four on `68000`, offset and
  segment on `386`) in the selected processor's byte order. `--rel-table ADDRESS:COUNT[@BASE]` reads COUNT
  signed 16-bit offsets relative to `BASE` (or `ADDRESS` when omitted).
* `--inline ADDRESS:LENGTH` skips inline operands after unconditional calls.
  `--noreturn ADDRESS` stops their fallthrough. Conditional calls still
  permit an untaken path.
* `--raw` prints numeric operands for the same reachable instructions.
* `--z80-index-halves` enables the IXH, IXL, IYH and IYL forms.
  General undocumented opcodes remain disabled.

Indirect jumps, unconditional returns, unsupported instructions and
truncated operands stop the current path. Unreached bytes remain data.
Instruction alignment belongs to the processor. A branch can land on any
byte on a 6502 or Z80. Examine each legal target at its own address, even
when another instruction already covers that byte.
At shared bytes the listings show both decoded instructions in comments and
emit the underlying bytes once. Other paths can still reach a valid
instruction after a rejected path.

For the implementation and the steps to add a CPU, see
[how the assembly tools work](../internals/ASSEMBLY.md).

## Verification

```sh
cargo test --release --manifest-path compiler/Cargo.toml --bin as8b --bin da8b --test da8b --test dos_x86
```

Integration tests use Pasmo, ca65 and ld65 in addition to as8b. Set
`CC8B_PASMO` to select a Pasmo executable. Coverage includes 151 documented
NMOS encodings, 696 canonical Z80 forms, 92 optional index-half forms,
overlaps, wraparound, inline data, truncation, and edited instructions.
The DOS tests exercise size overrides, far pointers, MZ headers, overlay
exports and fixups on synthetic byte streams. A byte comparison detects translation errors in encodings. It cannot establish
which unobserved indirect targets will run on a real board.
