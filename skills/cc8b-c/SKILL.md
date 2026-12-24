---
name: cc8b-c
description: Translate 8-bit assembly into a readable, portable cc8b C file, optimize state and contracts, and compare the generated code with the original CPU listing. Use when writing or reviewing a shared core, dividing an assembly translation among agents, testing native equivalence, or investigating code size and timing.
---

# Write portable 8-bit C with cc8b

Preserve the source program's observable behavior in one ordinary, commented
`.c` file. Keep device access, clocks, startup and presentation in adapters.
For binary input, [run `da8b` and `as8b`](../../docs/PORTING.md#porting-with-an-agent)
in a private workspace. Give `da8b` the correct CPU and load address.
Reassemble its listing with `as8b` and compare every byte with the input.
Resolve differences before translating. Then verify the C separately against
observed behavior. A byte match cannot establish that a routine was understood.

## One C file per port

Use the source machine and title for the directory and file names. For
example, a port of a program called Orbit from an arcade board uses this
layout in the independent ports checkout.

```text
arcade/orbit/
  orbit_arcade.c       Only C source for every build
  README.md            Build, run, controls, switches and status
  orbit.clean          Reviewed behavioral notes, when available
  UNFINISHED.md        Known gaps and the next reproducible check, while needed
  tests/               Independent tests, inputs and expected results
    original/          Ignored private checks against the original
  x16/                 X16 bindings, startup, memory map and packaging
  k2/                  K2 bindings and packaging
  preview/             Desktop bindings and launch instructions
```

Use `<source>/<title>/<title>_<source>.c`. Add only the target folders
the port uses. Keep all state, constants, rules, reset and tick functions
in that file. Organize large ports into named sections. Never split the
implementation into extra `.c` files, implementation headers or per-target
copies. Host checks and packaging must use that same file. Keep generated
listings, temporary builds and captures under `work/` and packages under
`build/` in the enclosing workspace.

**Aim for zero platform-specific `#ifdef`s in the port file.** Use the
[same hardware operations](#select-device-operations-at-build-time) everywhere.
The build selects the adapter. A new target should need no edits to the
shared C. If a hardware difference truly cannot be isolated, explain it
at the binding boundary, keep the exception local and test both paths.

Before handoff, count C files throughout the title directory and check the
shared file for machine names, CPU checks, device registers and SDK calls.
Build every target from the same source. Keep changes to older layouts
separate from unrelated edits.

## Scale presentation by capability

Keep full detail by default. A slower machine might draw fewer particles
or omit shadows. First try doing that entirely in the adapter. If the
shared file needs a limit to save RAM or cycles, name the feature or
budget. For example, two builds on the same machine can select different
levels of detail.

| Setting | Full detail | Reduced detail |
| --- | --- | --- |
| Decorative sparks drawn per tick | `-DSPARK_LIMIT=16` | `-DSPARK_LIMIT=4` |
| Shadow layer | `-DDRAW_SHADOWS=1` | `-DDRAW_SHADOWS=0` |

Use a constant loop bound for a budget. Use `#if DRAW_SHADOWS` when a
feature and its storage must disappear together. Supply numeric defaults
when the build omits these flags. Never name a quality setting after a
machine or infer it from the CPU.

Replay the same inputs at full and reduced detail. Check the tick rate,
state, collision results and random sequence. Skipping an effect must preserve
random number consumption and observable reads. Document the visual difference
and measure the busiest tick and memory use at both settings.

## Optional fixes, mods and test controls

Preserve the original behavior by default, including confirmed quirks.
Use independent, compile-time presence guards. Leave them **undefined**
in a normal build. With `#ifdef`, defining a switch as zero still enables it.

| Switch | Purpose | Example |
| --- | --- | --- |
| `FIX_<NAME>` | Correct one reproduced original bug. Always fix translation mistakes in the default code. | `FIX_SCORE_ROLLOVER` |
| `MOD_<NAME>` | Opt into a deliberate behavior or presentation change. | `MOD_HIGH_CONTRAST` |
| `CC8B_TEST_KEYS` | Enable test cheats, keys and equivalent agent actions only in a test build. | Advance a stage or step one tick |

Give every fix and mod its own switch. Keep the conditional around the
smallest affected decision. Put test-only actions, state, strings, key
bindings and dispatch sites behind `CC8B_TEST_KEYS`. Map a physical key
in the adapter and an agent command to the same named action at the same
tick boundary. Use the normal transition where possible. Label any
injected state. Enabling a cheat must never enable a fix or mod.

In the title README, record each flag, the starting state, trigger, expected
change and one unaffected case. For each cheat, give its key and agent
action. Compare the default replay with controls enabled but idle, then
compare the key with its agent action. Test each option alone. Inspect the
release listing and map for leftover test code, storage and strings.
Keep original evidence local and follow the [notes format](../port-to-clean/references/format.md#optional-test-controls-and-rom-fixes)
for a clean-room handoff.

## Keep original-program evidence local

Apply this rule to every agent, even in a private repository. Commit only
clean-room tests and information. Put tests that run the original program,
inspect its memory or disassembly, or compare against its internals in the
title's Git-ignored `tests/original/`. Keep their helpers, register snapshots,
extracted tables, fixtures, traces and diagnostics there too. Never put that
material in comments, generated files or handoffs. Keep supplied media and
private implementations out of Git. A private trial can receive the agreed
media separately. Tests may use the port's normal asset loader.

Write the shareable tests independently from the observable behavior in
the reviewed `.clean` notes. Use named actions, synthetic inputs and results
visible through the port interface. A replay comparing host and target
builds of the port is suitable. A replay that needs original instructions or
a dump is local. Split mixed tests before staging. Keep media
identity (name, size and digest) separate from implementation details.

Before each commit, check `git check-ignore -v --no-index` on a private file,
inspect `git ls-files` and `git diff --cached`, and run the shared suite in
a fresh export without the private tests. Ignore rules cannot untrack an
indexed file. Preserve the local copy when removing it from the index.
Use an explicit allowlist for handoffs. Run private comparisons separately
and report their scope without publishing the underlying evidence.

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
interrupts and timing. Keep raw and annotated listings locally. Verify the raw bytes
by assembling them again. Check intentional overlapping instructions and
computed jumps before deciding routine boundaries.

Read [Parallel translation and testing](references/verification.md) before
assigning work. Use the [replay procedure](references/verification.md#verify-a-whole-port-with-deterministic-replays)
for each integrated port. Give independent routines to subagents in parallel.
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
- Include only `<stdint.h>` and the cc8b headers used by the core. Add
  `<stddef.h>` when a standard definition such as `offsetof` is required.
  Keep the shared core independent of the C runtime. Avoid `stdio.h`,
  `stdlib.h`, allocation, logging and POSIX calls. Put host diagnostics in
  the test harness. Use the appropriate cc8b headers for contracts, memory
  access or packed decimal arithmetic. Keep inline assembly out of portable
  code. A special machine operation belongs in an intrinsic with host semantics
  or in the adapter.
- For consecutive video writes, use `eb_vram_copy` or `eb_vram_fill` from
  `<cc8b_video.h>`. Keep device selection in the build and supply a mapped
  `eb_vram_bank` for host comparisons. Split runs at 255 bytes and bank
  boundaries. Check the [transfer contract](../../docs/tools/CC8B.md#video-memory-transfers).

## Arrange state by lifetime and access pattern

Plan the layout **before dividing the port among agents**. Record who writes
each field, how often it is read, when it resets and whether its address is
observable. A correct core must work with all writable objects in ordinary
RAM. Treat any fast memory as a target-specific opportunity.

| Lifetime and use | Representation in the shared C file |
| --- | --- |
| Immutable rules, movement patterns, lookup tables | File-scope `static const` arrays of the narrowest accurate type. Verify placement in read-only storage. |
| Frequent cross-tick state | Small named file-scope objects. Use `static CC8B_HOT` for zero-filled counters, positions or indexes that dominate the measured inner loop. |
| Bulk or less frequent state | `static CC8B_BSS` for zero-filled history, maps, queues and saved records. Split a hot cursor from its large buffer. |
| Mutable nonzero defaults | Use a writable initializer or copy defaults at reset. Count initializer bytes, reset code and startup cost. |
| Temporary results | Ordinary byte or word locals near their use. Keep them live for as few calls as possible. |
| Device state | Keep bus addresses, banks, access order and interrupt ownership in the adapter. Preserve observable reads and writes. |

- **Known instance.** Give related fields a named struct and access the
  instance directly, such as `player.x`. Prefer `advance_player(void)` to
  threading a state pointer through all callers. Return a byte when one
  result suffices. Use pointers for truly runtime-selected storage.
- **Repeated instances.** Use an array of records when a routine consumes
  whole records. Try parallel byte arrays when a loop scans one field across
  many instances. Compare the cost of multiplying the index by the record
  stride with direct indexing. Preserve fixed entry points when the original
  has distinct rules for specific instances. Measure the callers too.
- **Layout.** Keep fields used together close. Split rarely touched data out
  of a hot struct so a single counter cannot pull a whole map into fast RAM.
  Check padding and actual target offsets. Avoid hard-coded host offsets,
  pointer widths and bitfield order. Preserve externally defined layouts
  with explicit byte encoding, masks or generated offsets. Change field order
  only when no access depends on it.
- **Locals.** Allow cc8b to assign registers and overlap static frame slots
  across disjoint calls. Avoid escaping addresses of temporaries, recursion
  and interrupt reentry. A local does not need `static` to avoid a stack
  allocation. Give persistent state an explicit owner and reset policy.
  Budget stack space for return addresses, saves and interrupts.
- **Placement.** Aim for fewer than 256 frequently used bytes as a design
  heuristic. Rank by accesses and savings per byte. On a 6502, deduct system,
  interrupt, adapter and compiler reservations. A marked object may fall back
  to normal RAM. One more object can also displace the entire frame overlay.
  On a Z80 both hints use ordinary BSS. Compare linked sizes and measured
  clocks with and without the hint on each target.
- **Initialization.** Both hints require zero-filled writable globals.
  Verify [the linked RAM ranges](../../docs/tools/CC8B.md#zero-initialized-globals)
  starting with dirty RAM. Clear the declared zero-filled ranges once before
  entry and verify zero initializer bytes. Test a second round separately.
  Reset round state deliberately and preserve credits or persistent scores
  when the original does.

## Select device operations at build time

Use the same [hardware operations](../../docs/tools/CC8B.md#compile-time-hardware-bindings)
from `<cc8b_hw.h>` on every machine. For example, sample
`EB_HW_ACTIONS(0u)` once, test `EB_ACTION_PRIMARY` and emit a logical
`EB_HW_TILE_WRITE(cell, tile)`. The target owns the key, address and encoding.

Use the build script to choose a binding for each operation. The X16
build can set `-DCC8B_VIDEO_X16` for VERA pitch and transfers. The C64
build can set `-DCC8B_VIDEO_C64` for a 40-cell pitch. These are header
options. Keep them out of the shared logic. K2 can map the same calls
to its selected display mode and the host can record them for a test.

A target can supply a small binding prefix before the port text at build
time. Keep this generated input in `work/`. The cc8b preprocessor reads
its bundled headers. Avoid relying on a custom include search path.
Use only the operations the program needs. Keep gameplay and mutable
application state out of binding files.

| Concern | Shared code owns | Platform adapter owns |
| --- | --- | --- |
| Keyboard and joystick | Named action bits, player identity, held/pressed rules and repeat timing | Key scans, pad protocol, polarity, bindings and disconnect handling |
| Video | Logical cells, tile identity, palette intent and any state read back by gameplay | Screen layout, bank selection, tile encoding, colors, scaling and transfer scheduling |
| Sprites | Actor coordinates, pose, visibility and gameplay collision rules | Sprite slots, hardware attributes, coordinate conversion, clipping and multiplexing |
| Audio | Cue identity, starts, stops, priority and audible timing | Channel allocation, mixer, device pitch units, envelopes, samples and ordered register writes |

- Choose the narrowest useful operation. Examples include `read_actions()`,
  `place_player(x)`, `light_marker()` and `play_chime()`. A fixed actor can
  have a dedicated entry. Use an index only for a real runtime choice.
  Avoid a universal device struct, function-pointer table, per-frame
  format conversion or a duplicate framebuffer just to cross this boundary.
- Sample input once at the original latch point. Use direct writes for
  immediate outputs. Batch adjacent video updates when timing permits.
  For deferred output, buffer only the dirty fields or ordered events that
  must survive until the device accepts them. State the capacity and prove
  that the busiest tick fits. Preserve retriggers and intermediate gate writes.
- Request a constant pitch, for example `#define TILE_STRIDE EB_HW_TILE_STRIDE(40u)`.
  Keep packed source strides and visible column counts separate from hardware
  pitch. Check the first and last visible cells and untouched padding. Never
  convert each packed position back to a row and column inside a hot loop.
- Compute a logical tile index once. For a row-major map use
  `uint16_t cell = EB_HW_TILE_OFFSET(x, y, stride);` after checking the
  coordinates. Use a pure mapping helper for rotated or split layouts.
  Reuse the cell for tile and color operations. When reading and updating
  one tile, save `uint16_t addr = EB_HW_TILE_ADDR(cell);` and use
  `EB_HW_TILE_READ_AT(addr)` and `EB_HW_TILE_WRITE_AT(addr, tile)`.
  Advance the logical cell by the stride in loops. Inspect both listings
  for repeated arithmetic. Preserve each
  observable read and its order, even if the address stays constant.
- Put binding tests and custom setup in the adapter. Keep per-sprite and
  per-tile conditionals out of the shared update loop. For optional sprite,
  scroll and voice output, include `<cc8b_hw_output.h>` after the real bindings.
  Unbound calls discard their arguments, so update state and sample inputs
  separately. Always implement required readback and collision semantics.
  Keep full coordinates, palette
  and sprite attributes distinct. Test both axes independently, X across
  255, and the same hit and miss with default and replaced output bindings.
  A renderer change must preserve the collision state observed by the rules.
- For speech, tunes or effects, publish a named `EB_HW_AUDIO_PLAY` at
  the request site. Stop a lane with `EB_HW_AUDIO_STOP`. Use ordered
  `EB_HW_AUDIO_COMMAND` calls for sequencer writes, including repeats and
  zeros. Retain exact voice modulation where needed. After staging a full
  voice bank, `EB_HW_AUDIO_COMMIT()` lets an adapter publish it atomically.
  Test simultaneous retriggers and reset. Keep any readable shadow state.
- Retain hardware semantics that affect the rules. A latched collision,
  raster read, keyboard matrix combination, audio modulation sequence or
  read-after-write to video RAM may be observable. Declare that dependency
  and reproduce it explicitly. A sound cue alone suffices only if the
  adapter can reproduce the required modulation and timing.
- Use a host adapter that records logical events. Compare the event stream
  at tick boundaries and verify each real adapter's ordered writes against
  its own layout. Inspect the linked symbols and assembly for unused device
  storage, extra calls, copies and runtime target checks. Time setup plus I/O.

The [compiler test fixture](../../compiler/tests/fixtures/portable_io.c)
combines two synthetic layouts to test the same operations. In a port,
keep these bindings in the target build. The default maps active-high keys to actions and
writes a tone gate twice. `-DPACKED_DISPLAY=1` selects an active-low pad,
interleaved sprite records and a sound command. The same update compiles for
both CPUs. The [native test](../../compiler/tests/platform_adapters.rs)
runs all input-byte pairs on both layouts, checking the order and values of
the reads and writes. Run it from the tools checkout.

```sh
cargo test --release --manifest-path compiler/Cargo.toml --test platform_adapters
```

## Example port file prefix

Start with units and ownership, fixed-width types, named records, storage
groups and immutable tables. This small complete example adds a reset and
one update so the intended lifetimes are visible. Both ring lengths are
powers of two. The masks implement wraparound and the proofs check the
resulting indexes. The layout works when both placement hints expand away.

```c
/* One fixed tick per call. The horizontal coordinate wraps at 256.
 * The adapter owns input sampling, drawing and the tick clock.
 */
#include <stdint.h>
#include <cc8b.h>

#define TRAIL_LENGTH 64u

/* The player moves on three of every four ticks. */
typedef struct {
    uint8_t x;
    uint8_t phase;
    uint8_t trail_head;
} player_t;

/* Access the one player directly. Store the longer history separately. */
static CC8B_HOT player_t player;
static CC8B_BSS uint8_t trail_x[TRAIL_LENGTH];
static const uint8_t step_by_phase[4] = { 1u, 1u, 0u, 1u };

/* A new round can start without a cold boot. */
void reset_round(void)
{
    uint8_t slot;
    player.x = 0u;
    player.phase = 0u;
    player.trail_head = 0u;
    for (slot = 0u; slot < TRAIL_LENGTH; ++slot) {
        trail_x[slot] = 0u;
    }
}

/* Return the position that just left the trail. */
uint8_t advance_player(void)
{
    uint8_t phase = (uint8_t)(player.phase & 3u);
    uint8_t slot = (uint8_t)(player.trail_head & (TRAIL_LENGTH - 1u));
    /*@ prove(phase < 4u); @*/
    /*@ prove(slot < TRAIL_LENGTH); @*/
    uint8_t oldest = trail_x[slot];

    player.x = (uint8_t)(player.x + step_by_phase[phase]);
    trail_x[slot] = player.x;
    player.phase = (uint8_t)(phase + 1u);
    player.trail_head = (uint8_t)(slot + 1u);
    return oldest;
}
```

Check the linked symbols for `player`, `trail_x` and `step_by_phase`.
The logical budget is three hot bytes, 64 bulk bytes and four constant bytes.
Track compiler scratch, frame storage and padding separately. Verify that
removing the placement hints leaves the replay unchanged. For example, save
the block as `port.c` and run these checks from the tools checkout.

```sh
for cpu in 6502 z80; do
    compiler/target/release/cc8b --target "$cpu" --whole-program \
        --entry reset_round --entry advance_player --link port.c "$cpu.bin"
done
```

In the host and target harnesses run 1,024 ticks, call `reset_round()` and
repeat. Expect 64 zero returns at the start of each round. Tick 65 returns
the position from tick 1, tick 66 returns the position from tick 2, and so
on. Check the first wrap of the byte coordinate as well as the ring index.

## Tell the compiler what is true

Try `prove` first at the point where a bound matters, before narrowing a
value. If proof fails, look for a counterexample or a missing constraint. If
a violation is an error, use `assert` to check the input and retry the
downstream proof. Use a real C branch for invalid inputs that must be handled
in production. Reserve `assume` for a precondition independently guaranteed
by every caller and exercise it with `--debug-contracts`.

An assertion lets an unproven bound affect code generation on the path
where the runtime check succeeds. Place it before the first use that needs
the bound. In this example the 6502 can shift a single byte after checking
the full word. Compare that arithmetic separately from the guard and the
failure path when measuring bytes and clocks.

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
