---
name: port-x16
description: Assess whether a program will run well on Commander X16, then plan, build or verify a native port using an optimized cc8b C core, VERA graphics, audio, input and a standalone PRG. Use for X16 feasibility, a hardware or desktop conversion, or a requested comparison with another target.
---

# Port a program to Commander X16

Start with the user's intended fidelity, source and target. For a feasibility
question, give a recommendation and the evidence for it. For implementation,
continue into a working, tested slice where the available sources permit it.
Use the [standard port folder](../cc8b-c/SKILL.md#one-c-file-per-port) and
[optional switches](../cc8b-c/SKILL.md#optional-fixes-mods-and-test-controls).

Follow the [clean-room boundary](../cc8b-c/SKILL.md#keep-original-program-evidence-local)
for every agent and checkpoint. Commit only clean-room tests and information.
Keep all tests of the original program, their helpers and fixtures in the
title's Git-ignored `tests/original/`.
Keep original code, raw data, dumps and traces out of commits and handoffs.
Test the port separately with named inputs and observable outcomes. Check
the staged files and verify a fresh export before committing.

## Decide what will run well

Read [Target fit](references/target-fit.md) before committing to an approach.
Identify the busiest credible scene and the functions that must run every
tick. State what is measured, what is an estimate and what is still unknown.
Check the actual machine revision, screen mode and peripherals. When comparing
another platform, build a separate budget using that platform's own instruction
costs, memory map, display contention and sound hardware.

Give a short recommendation early. If a hard limit or measured sustained cost
makes the requested experience unlikely, explain the limiting number gently.
Suggest the smallest useful benchmark, a better target, or a concrete compromise
and its visible cost. Respect an informed choice to proceed. Keep the original
requirements intact until the user selects a tradeoff. Continue work that is
useful under either choice. A missing measurement is a reason to measure.

## Port folder

Keep **one portable `.c` file** at `<source>/<title>/<title>_<source>.c`.
Put the title README, optional `.clean` notes, `tests/` and `x16/` next
to it. The `x16/` folder owns VERA bindings, startup, interrupt handling,
memory layout and packaging. Compile the same file for every target.

Aim for **zero platform-specific conditionals** in the port file.
Bind `EB_HW_*` outside it and select `-DCC8B_VIDEO_X16` in the build.
[Scale presentation by capability](../cc8b-c/SKILL.md#scale-presentation-by-capability)
with settings such as `SPARK_LIMIT` and `DRAW_SHADOWS`. Keep the same
tick rate, collisions and random sequence at every detail level.

Keep `FIX_*`, `MOD_*` and `CC8B_TEST_KEYS` independent
and undefined in ordinary builds. Map each test key to the same action
as its agent command and keep cheats out of the packaged PRG.

## Translate and verify the shared C

For a cc8b implementation or review, follow the [cc8b C skill](../cc8b-c/SKILL.md).
Every contributor must deliver a maintainable C implementation of the original
behavior. Reject decompiler output as port source. A routine such as
`sub_8120` mutating `var_17` or `ram[0x0210]` is still analysis work.
Identify the behavior and state, then express them as a named operation on
meaningful fields, for example `advance_animation()` updating
`player.animation_frame`. Keep original addresses in the source map and
comments. Give real device registers and address-dependent tables symbolic
names and document the hardware dependency.

Keep the rules in one readable `.c` file with `<stdint.h>`, the cc8b headers
it uses and byte-sized locals. Add `<stddef.h>` only for a needed definition
such as `offsetof`. Keep library calls outside the core. Access a known file-scope
instance directly. Avoid passing a state pointer through every function or
using a struct pointer where a byte index or a direct field suffices.
Use the [portable layout rules](../cc8b-c/SKILL.md#arrange-state-by-lifetime-and-access-pattern)
and [example C prefix](../cc8b-c/SKILL.md#example-port-file-prefix).
Make every path work in ordinary RAM. If the X16 adapter reserves space for
`CC8B_HOT`, verify its linked addresses, interrupt ownership and startup
clearing. Report hot state, frame storage and platform reservations separately.

Use `/*@ prove(...); @*/` first, then `/*@ assert(...); @*/` if the bound
requires a runtime check. Use `<eightbit_contracts.h>` for checked host and
whole-program builds. Test caller guarantees before trusting an assumption.

Split substantial assembly translations among subagents by independent
routine groups. Use [parallel translation and exhaustive tests](../cc8b-c/references/verification.md)
to establish the shared state, test every bounded input domain against
the original, and run each increment before integration. One integrator
owns the shared file. Follow the [whole-port replay procedure](../cc8b-c/references/verification.md#verify-a-whole-port-with-deterministic-replays)
and compare the packaged X16 build at equivalent tick boundaries. Report
original-instruction, host, native core and adapter coverage separately.
Pass the same naming, state layout and measurement requirements to every
translator. Review each contribution as C before integrating it. A working
display alone cannot establish that the translation is complete.

[Recompile for the source CPU](../cc8b-c/references/source-comparison.md)
when supported. A Z80 listing is the comparison point for a Z80 original,
even when the delivery target is the X16. Investigate gaps in the C and
compiler there. Compile the same core with `--target 6502 --whole-program`
and measure the complete X16 build on its own hardware budget.
Record matched routines, inputs, state changes, code bytes, instruction
counts and cycle costs. Account for tables and adapter code separately.
Resolve material differences or record the specific gaps as unfinished.

## Bind the shared operations to the X16

Use the [compile-time device interface](../cc8b-c/SKILL.md#select-device-operations-at-build-time).
Translate keys and controller buttons into the same action bits. Convert
logical cells and poses to VERA tiles and sprite attributes when writing
them. Map cues or timed voice changes to the chosen sound hardware.
Keep register layouts, slot numbers and upload scheduling in the X16
adapter. Use the core's logical state for gameplay queries. If original
hardware reads affected gameplay, verify a faithful equivalent separately.
Use `-DCC8B_VIDEO_X16` and `#define TILE_STRIDE EB_HW_TILE_STRIDE(40u)`
for a 40-column view. This selects a 64-cell, 128-byte VERA map row.
Set the layer width to match. Keep the packed source at 40 cells, draw
the 40 visible entries and skip the 24 unused cells per row.
Compute each logical cell once and reuse the offset for tile and color.
Translate that offset into a VERA address inside the adapter. Account for
auto-increment and other users of the address latch before reusing a physical
address. Keep output selection in the binding section. Use
`<cc8b_hw_output.h>` after binding any optional presentation outputs.
Prefer direct writes or a small dirty list where those preserve timing.
Measure the full input, rendering and audio path in the busiest scene.

## Build one complete interaction

- Inventory the existing source, asset rights and formats, fixed tick, input
  polarity, video geometry and sound events. Use provided materials. For a
  source port, begin at its existing update and render boundaries. For a
  supplied program image, retain the program map and a reproducible reference.
  Separate code from data and allow intentional overlapping control paths.
- Preserve observable behavior, even timing-dependent quirks the user cares
  about. Keep fixed-width state, deterministic input, a testable update and
  compact presentation data separate from hardware access. Implement one
  input-to-screen interaction plus its reset and exit path early.
- Allocate the loader and resident CPU regions, stack, zero page, banks,
  video RAM, audio buffers and interrupt scratch explicitly. Verify load-time
  and run-time overlaps separately. Check a bank switch with an interrupt in
  the middle. Keep interrupts out of non-reentrant code.
- Measure rendering traffic, worst sprite row, audio deadlines, input latency
  and tick backlog together. Compare deterministic snapshots with the reference.
  Exercise the slowest scene with sound on. Boot the final release from an
  isolated directory and test exit, controls and a second start. Distinguish
  emulator evidence from physical hardware tests.

## Locate tools and application sources separately

When installed by symlink, resolve these links from the physical skill
directory. Identify a cc8b checkout by `compiler/Cargo.toml` and
`tools/x16_port_budget.py`. Run the [compiler and budget examples](../../docs/x16/README.md)
from that root. The tools work independently of application sources and the emulator.
For binary analysis, see [da8b and as8b](../../docs/tools/DA8B.md).

Find the application in its own project or, if present, the
[independent ports checkout](../../docs/README.md#optional-ports). Inspect its
build scripts, symbols and tests before choosing commands. Use the [port folder](#port-folder)
above. Build the core with host compilers and cc8b when available. Derive
assembly offsets from the target layout. A flat compiler image still needs
X16 startup, hardware integration and packaging to boot as a PRG.

For contiguous VRAM updates from C, try the [video memory intrinsics](../../docs/x16/VIDEO.md#upload-a-run-from-c)
with `--target 6502 -DCC8B_VIDEO_X16`. Establish ownership of address generator
0 and the source bank before the call. Compare the generated loop with a
handwritten transfer, then check both VRAM banks and guard bytes in an
emulator dump. Include setup cost in the frame budget.

Consult the relevant [video](../../docs/x16/VIDEO.md),
[runtime](../../docs/x16/RUNTIME.md) or [verification](../../docs/x16/MCP.md)
section. Recalculate the worked example's addresses, bank assignments and
timing for the actual application. Budget frequently accessed state separately from
available zero page. Package only the target code and required assets.

If the checkout is unavailable, use the project's own build tools, measured
memory map and the hardware references in Target fit. For an implementation,
report the artifact, reproducible commands, supported controls, tested
scenes, remaining work and any assumptions that affect accuracy.
