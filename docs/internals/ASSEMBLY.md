# How da8b and as8b preserve a program image

The [assembly tools](../tools/DA8B.md) share a
[processor registry](../../compiler/src/asm_target.rs). A CPU profile
specifies instruction alignment, addressing and word order. A board map
describes how a particular machine connects its program chips. This lets a
multi-CPU board select a profile for each image independently of cc8b.

## Following code

The [control-flow analysis](../../compiler/src/da8b/flow.rs) queues entry
addresses. It checks each address against the mapped image, the processor's
alignment and the known data ranges. The decoder must accept the entire
instruction. A rejected step stops that path and records the reason.

The analysis tracks instruction starts separately from byte coverage.
For example, suppose a three-byte instruction starts at offset 4 and a
branch reaches offset 5. If the CPU permits the second address, da8b
examines both starts. A decoded instruction at offset 5 can reveal another
branch target. The listing comments show the interpretations and the
overlapping bytes appear once as data. Unreached bytes also remain data.

## Rebuilding the bytes

The [assembler](../../compiler/src/as8b/assemble.rs) selects the CPU and image
format from the leading comment metadata (`; CPU:` and optional `; Format: prg`)
or explicit options. The first pass determines instruction widths, origin and
label addresses. The second resolves the operands and emits bytes, prepending
the 2-byte little-endian load address when assembling a Commodore `.prg` image.
For 6502 `.prg` inputs with no explicit entry hints, `da8b` also recognizes
standard Commodore BASIC `SYS` stubs, preserving the stub bytes as data and
seeding the `SYS` target as the entry point. Address comments are for readers.
The encoder must derive the result from the actual instructions and data
directives.

A round trip can confirm the byte representation even if an indirect jump
target is missing. Test the control-flow decisions separately, including
invalid encodings, marked data, branch destinations and overlapping reads.

## Adding a processor

1. Register a stable CPU ID and aliases, word order, address model and
   instruction alignment. Keep the CPU ID separate from the board and the
   C compiler's ABI. Preserve earlier IDs when adding a new dialect.
2. Define the operand grammar, instruction widths, legal prefixes, branch
   bases and return semantics. Treat a target's interrupt vectors, indirect
   calls, inline data and jump tables explicitly.
3. Reuse the flat 16-bit reader only when its address model applies.
   The [8086](https://bitsavers.trailing-edge.com/components/intel/8086/9800722-03_The_8086_Family_Users_Manual_Oct79.pdf)
   needs segment context. The [68000](https://www.nxp.com/docs/en/reference-manual/MC68000UM.pdf)
   needs wider labels and word-aligned instruction starts. Keep logical
   addresses distinct from physical storage offsets and board-specific banks.
4. Test byte order, legal instruction forms, boundary displacements,
   truncation, invalid instructions and shared instruction bytes. Assemble
   the raw and annotated listings using only the header. Compare both with
   independent known bytes and a second assembler when available.
