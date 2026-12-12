# Porting 8-bit software to comparable hardware

A port should behave like the original on a machine with a different CPU,
display and sound system. Keep shared logic and timing in a shared C file.
Give each target an adapter for its native hardware. Compare behavior with
a reference during development, then ship a standalone program.

**[Plan and verify a port](PORTING.md)** · **[Port to Commander X16](x16/README.md)** ·
**[Write efficient cc8b C](../skills/cc8b-c/SKILL.md)** · **[Use the X16 skill](../skills/port-x16/SKILL.md)**

## What runs on the target

Compile the translated C to instructions for the destination CPU. Its own
hardware handles graphics, sound and input. The finished port needs no
emulation of the source CPU or FPGA recreation of the source board.
An emulator can still help test the port during development.

## Work through a port

| Stage | What to establish | Guide |
| --- | --- | --- |
| Choose a target | Can the busiest scene meet the tick deadline and fit in memory? | [Target fit](../skills/port-x16/references/target-fit.md) |
| Map the source | Which CPU owns each routine, table and shared memory region? | [Assembly round trips](tools/DA8B.md) |
| Translate one behavior | At what tick and in which field does the C result first differ? | [Compare program state](PORTING.md#3-translate-a-small-piece-and-compare-it) |
| Connect the display | How do tile addresses, attributes and sprite priorities map to the visible screen? | [VERA video](x16/VIDEO.md) |
| Connect the clock | Can input and sound stay synchronized when the display rate differs? | [Timing, audio and input](x16/RUNTIME.md) |
| Verify a release | What can deterministic replay, live captures and hardware each establish? | [Emulator interfaces](x16/MCP.md) |

## Optional ports

Keep application sources, platform adapters and replay inputs in a separate
project. The top-level `ports/` directory is ignored, so an independent
checkout there can have its own build commands and history. The tools work
without that checkout. To try them on the bundled examples, [compile a C
routine or round-trip a binary](tools/README.md).

## Guides and references

- [Using the tools](tools/README.md) covers commands, C extensions, assembly
  syntax, target selection and local analysis.
- [Tool internals](internals/README.md) explains how the compiler optimizes
  code, how the disassembler follows control flow, and how we measure results.
- [Hardware and assembler references](reference/README.md) collect source
  manuals and memory layout guidance.
