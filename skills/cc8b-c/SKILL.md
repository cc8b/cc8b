---
name: cc8b-c
description: Translate 8-bit assembly into a readable, portable cc8b C file, optimize state and contracts, and compare the generated code with the original CPU listing. Use when writing or reviewing a shared core, dividing an assembly translation among agents, testing native equivalence, or investigating code size and timing.
---

# Write portable 8-bit C with cc8b

Preserve the source program's observable behavior in one ordinary, commented
`.c` file. Keep device access, clocks, startup and presentation in adapters.
Work from the source listing and observed state transitions. A desktop
implementation can help test the translation. Verify its differences with the
original before borrowing its abstractions.

## Recover the meaning before writing C

Every port must read like C written by someone who understands the program.
Keep decompiler listings and uncertain addresses in the analysis workspace.
Do not submit mechanical register translations, numbered temporaries such as
`v12`, address-derived names such as `byte_42a0` or `sub_8140`, or a flat RAM
array standing in for the program's variables.

- Trace each value from writer to reader. Establish its purpose, width,
  lifetime and units. Name the operation and the value accordingly, such as
  `advance_animation()`, `remaining_ticks` and `player.animation_frame`.
  Numbered channels, indexes and coordinates are useful when the number has
  an actual meaning in the program.
- Model related state with named fields, arrays, typed records and constants.
  Preserve parallel arrays when indexing or the original layout benefits.
  Use loops and decisions that expose the algorithm. Explain wraparound,
  intentional aliasing and unusual control flow where they matter.
- Keep numeric locations in comments and reference maps. Where an address
  affects behavior, isolate it behind a named register, table, offset or
  adapter operation. Explain why the location is significant. Record unknown
  semantics as unfinished analysis and verify them before naming the field.
- Compare the compiled result with the corresponding source-CPU routines.
  Check the same inputs, outputs and side effects, then compare code bytes,
  instructions and cycles including shared helpers. Investigate the largest
  differences. Keep the readable C and reduce compiler defects to small tests.

## Map the original and divide the work

Identify the source CPU, entry points, bank map, data tables, shared state,
interrupts and timing. Keep raw and annotated listings. Verify the raw bytes
by assembling them again. Check intentional overlapping instructions and
computed jumps before deciding routine boundaries.

For a substantial translation, read [Parallel translation and testing](references/verification.md)
before assigning work. Give independent routines to subagents in parallel.
Freeze their shared symbols and test interfaces first. Use a separate agent
for the reference runner or independent tests when capacity permits. One
integrator owns the final C file. Run and verify each increment before relying
on it. Keep other independent work moving while checks run.

## Choose the cheapest accurate representation

- Start with `#include <stdint.h>`. Prefer `uint8_t` for flags, indexes,
  counters and short-lived locals. Choose `int8_t` for signed deltas and
  words for genuine 16-bit values. Widen only where needed. A byte sum can
  have a ninth bit. Cast at the original wrap point. Check integer promotions
  on both the 16-bit-int target and host. Avoid signed overflow, accidental
  sign extension and assumptions about pointer size.
- Keep the shared core independent of the C library. Avoid `stdio.h`,
  `stdlib.h`, allocation, logging and POSIX calls. Put host diagnostics in
  the test harness. Use the appropriate cc8b headers for contracts, memory
  access or packed decimal arithmetic. Keep inline assembly out of portable
  code. A special machine operation belongs in an intrinsic with host semantics
  or in the adapter.
- For consecutive video writes, use `eb_vram_copy` or `eb_vram_fill` from
  `<cc8b_video.h>`. Keep device selection in the build and supply a mapped
  `eb_vram_bank` for host comparisons. Split runs at 255 bytes and bank
  boundaries. Check the [transfer contract](../../docs/tools/CC8B.md#video-memory-transfers).
- Most persistent objects belong at file scope. Use `static` for private
  state, `const` tables for immutable data and a clear reset path. For a
  single device, prefer `advance(void)` accessing `phase` directly over
  threading `state_t *s` through callers. Return a small value instead of
  writing through a temporary output pointer. Group related fields in a
  struct when it helps, then access the known instance by name.
- Keep genuine indirection for runtime-selected buffers or multiple live
  instances. For repeated records try byte indexes into parallel arrays.
  If original routines use different fixed addresses or rules, give them
  direct entry points. Share common arithmetic. Check whether inlining
  already removes a pointer before duplicating code. Measure the callers too.
- Aim for **under 256 bytes of hot globals**. Count frequently touched fields
  separately from tables, bulk RAM and display or sound buffers. On 6502,
  subtract platform, bank, interrupt and compiler reservations from zero page.
  Check the actual linked addresses. Use generated offsets at assembly
  boundaries. Host struct padding and bitfield order can differ.
- Give locals short live ranges. Whole-program cc8b uses registers and static
  slots that can overlap across disjoint calls. Avoid recursion and interrupt
  reentry. Budget the hardware stack for calls, temporaries and interrupts.
  Keep volatile traffic at hardware boundaries and preserve access order.

## Tell the compiler what is true

Try `prove` first at the point where a bound matters, before narrowing a
value. If proof fails, look for a counterexample or a missing constraint. If
a violation is an error, use `assert` to check the input and retry the
downstream proof. Use a real C branch for invalid inputs that must be handled
in production. Reserve `assume` for a precondition independently guaranteed
by every caller and exercise it with `--debug-contracts`.

```c
#include <stdint.h>

uint8_t column(uint16_t pixel) {
    /*@ assert(pixel < 240u); @*/
    uint16_t cell = pixel >> 3;
    /*@ prove(cell < 30u); @*/
    return (uint8_t)cell;
}
```

Keep each comment directive in a braced block, with a pure predicate on a
stable value. GCC and Clang ignore the comments. For checked host tests of
whole programs include `<eightbit_contracts.h>` and use `EIGHTBIT_PROVE`,
`EIGHTBIT_ASSERT` and `EIGHTBIT_ASSUME` with `-Icompiler/include`. With
`NDEBUG` the host loses all three checks and native code loses the assertion
macro. Native proofs and assumptions remain, as do explicit native assertion
comments. A false assumption may yield different answers on the host and
target. A proof derived from it cannot protect you. See
[contract modes](../../docs/tools/CONTRACTS.md).

## Compile back to the source CPU first

Follow [Source comparison](references/source-comparison.md) after each tested
slice. For a Z80 source headed to the X16, generate **Z80** first and compare
it with the original Z80 routine. Investigate unnecessary indirection,
widening and helper calls. Then compile the same C for **6502** and measure
the destination independently. When a source backend is unavailable, say so
and keep the original execution trace as the behavior reference.

Finish with the source revision, commands, tested domains, first unresolved
mismatch, size and timing by CPU, and remaining uncertainty. Keep the C file
readable. Comment the reason for unusual widths, access order and invariants.
