# cc8b

cc8b is an optimizing C compiler for the NMOS 6502, W65C816 and [Z80](Z80.md).
It compiles individual routines and complete programs. The compiler is
written in Rust and has its own lexer, parser, typed intermediate
representation, optimizer and native code generators. All three targets
share the whole-program C front end and its semantic optimizations.
The [compiler internals](../internals/README.md) describe these optimizations
and how to measure them with the standalone examples and tests.

The companion [da8b disassembler and as8b assembler](DA8B.md) use a
shared processor registry separate from C code generation. Run either
tool with `--list-targets` to check processor support in the installed build.

The staged C/8-bit/machine optimization design is documented in
[PIPELINE.md](../internals/PIPELINE.md), including which stages are implemented and which
still require richer control-flow, memory, and whole-program analysis.
Measured comparisons against independent hand-written assembly are in
[BENCHMARKS.md](../internals/BENCHMARKS.md).

Run all commands in this guide from the repository root. For interactive
inspection, start the local compiler explorer.

```sh
cargo run --manifest-path compiler/Cargo.toml --bin eightbit-explorer
```

Open [http://127.0.0.1:8765](http://127.0.0.1:8765) to edit C and inspect
function costs. Choose **NMOS 6502** for the kernel compiler and its selection
policies or **Z80** for whole-program compilation. See
[the explorer guide](EXPLORER.md) for controls and server options.

There are two compilation paths. The default kernel path compiles byte/word
functions with mature scalar selection, contracts and bounded search.
`--whole-program` adds preprocessing, aggregates/bitfields, pointers, mutable
globals, local arrays, 32-bit integers and out-of-line calls. The [whole-program
example](#complete-native-programs) below uses the bundled C source.

The whole-program compiler support header is `<cc8b.h>`
([compiler/include/cc8b.h](../../compiler/include/cc8b.h)). It provides packed BCD
addition at several widths. GCC/Clang use the same ordinary C definitions with
`-I compiler/include` from the repository root; our preprocessor includes the
header directly. See [BCD.md](BCD.md) for the operation contracts.

### Portable includes and build switches

Start the shared C file with `<stdint.h>` and include only the cc8b headers
it uses. Include `<stddef.h>` for an actual layout dependency such as
`offsetof`. cc8b supplies both standard headers. They require no linked
library. Keep host I/O, allocation, operating system and SDK headers in
the adapter or tests. In whole-program mode cc8b reads its bundled headers
and skips includes in inactive branches.

Use `#ifdef EB_HW_ACTIONS` to check whether a binding exists. For a numeric
setting such as `-DDRAW_SHADOWS=0`, use `#if DRAW_SHADOWS`. Defining a
macro as `0` still satisfies `#ifdef`. A bare `-DDRAW_SHADOWS` supplies `1`.
Select the hardware in the build and [scale detail by capability](../../skills/cc8b-c/SKILL.md#scale-presentation-by-capability).
All native targets define `__EIGHTBIT__` in whole-program mode.

## Compiler and library responsibilities

Keep the compiler runtime small. Inline simple C operations when the cycle
savings justify the ROM cost. Put operations that are too large to inline
efficiently in a small runtime library. Link only the helpers the program
uses, once each. An integer-only program should pay no ROM or RAM cost for
floating point.

cc8b does not bundle a large standard library. Put the routines an
application needs directly in its C file, usually as `static` functions.
This makes the code and data you choose to include easy to review and
lets cc8b optimize each routine together with its callers. Use
`--whole-program --link --stats` with the application's entry points to
check how much code and read-only data actually occupy ROM.

### Floating point

`float` is in scope for cc8b. The native compiler does not yet implement it.

**Floating-point operations are expensive even with hardware assistance.**
An accelerator can do the arithmetic, but the CPU may still have to move
multi-byte operands, convert integers, wait for the result and read it back.
Include those steps when timing a hot loop. Where the required range and
precision allow it, compare the result with a fixed-point implementation.
Check the linked size as well, since even one operation can pull a software
helper into ROM.

## Current language and runtime limits

cc8b implements a [portable subset of C](#complete-native-programs).
The following limits apply to the current compiler and runtime.

- **Complex arithmetic and integer arithmetic wider than 32 bits.**
  Use explicit multi-byte routines for wider integers.
- **Recursion and reentrant calls.** The current calling convention reuses
  a function’s static frame on each call. cc8b rejects direct and mutual
  recursion. Keep interrupt handlers from reentering a function while its
  frame is in use.
- **Indirect calls with unknown targets.** Frame sharing and register reuse
  require a complete set of possible callees.
- **Variable-length arrays and `alloca`.** Keep temporary storage bounded
  at compile time.
- **General variadic calls and runtime format parsing.** The 6502 kernel
  compiler can still [expand literal formats](RUNTIME.md#literal-printf-subset)
  at compile time.
- **A bundled string library.** Write just the text operations the application
  uses. For a four-character label, a local comparison can check exactly
  four bytes. String literals and byte arrays still work, and the compiler
  can optimize byte-copy loops without `<string.h>`.
- **Nonlocal jumps with `setjmp` and `longjmp`.** These bypass the normal
  return paths used to allocate frames.
- **Inline assembly in shared C.** Use [intrinsics](#intrinsics) for CPU
  operations and platform adapters for hardware-specific code.
- **An implicit heap, threading runtime or hosted C library.** Keep memory
  management and operating system services explicit in the application or
  its platform adapter.

## Intrinsics

cc8b does not support inline assembly. To take advantage of a special CPU
instruction while keeping the source portable, expose the operation through
an intrinsic. Give it a C interface that describes the inputs, result and
any side effects. Each backend can then select the instructions that
implement that behavior on its CPU.

For example, [`eb_bcd_add8(a, b)`](BCD.md) adds two packed decimal bytes.
The Z80 backend emits `ADD` followed by `DAA`. The 6502 backend uses a
short adjustment routine in binary mode. GCC and Clang use the portable
C definition in [`cc8b.h`](../../compiler/include/cc8b.h). The same call
works on all three paths.

### Compile-time hardware bindings

Include [`<cc8b_hw.h>`](../../compiler/include/cc8b_hw.h) to share the same
logical operations across CPU families. The header defines action bits and
optional mapped planes. It allocates no buffers and installs no runtime
dispatch. Keep the [port in one C file](../../skills/cc8b-c/SKILL.md#one-c-file-per-port).
Select device bindings in the build. A target can supply a binding block
before the shared source at build time. Each required operation needs a
binding or a portable fallback.

| Operation | Semantics |
| --- | --- |
| `EB_HW_ACTIONS(player)`, `EB_HW_SYSTEM()` | Active-high player actions for indexes 0 and 1, and system switches. Sample once at the original latch point. |
| `EB_HW_TILE_STRIDE(width)` | Smallest hardware pitch in cells that fits a fixed number of columns. Invalid or variable widths fail compilation. |
| `EB_HW_TILE_OFFSET(column, row, stride)` | Pure row-major offset in cells. Evaluates each byte coordinate once, requires a positive constant stride and returns a `uint16_t`. |
| `EB_HW_TILE_ADDR(cell)`, `EB_HW_COLOR_ADDR(cell)` | Pure conversion of a logical cell to a reusable, plane-specific `uint16_t` address. |
| `EB_HW_TILE_READ_AT(addr)`, `EB_HW_TILE_WRITE_AT(addr, code)` | Access an address returned by `EB_HW_TILE_ADDR`. |
| `EB_HW_COLOR_READ_AT(addr)`, `EB_HW_COLOR_WRITE_AT(addr, palette)` | Access an address returned by `EB_HW_COLOR_ADDR`. |
| `EB_HW_TILE_READ(cell)`, `EB_HW_TILE_WRITE(cell, code)` | Zero-based cell within the logical tile plane. |
| `EB_HW_COLOR_READ(cell)`, `EB_HW_COLOR_WRITE(cell, palette)` | The corresponding index in the separate color plane. |
| `EB_HW_SPRITE_WRITE(slot, x, y, image, palette)`, `EB_HW_SPRITES_CLEAR()` | Present one complete sprite or clear the presentation slots. Map coordinates and image bits at the boundary. |
| `EB_HW_AUDIO_PLAY(lane, cue, flags)`, `EB_HW_AUDIO_STOP(lane)` | Start an effect, speech sample or tune. Select `EB_AUDIO_ONCE` or `EB_AUDIO_LOOP`. Playing again restarts the cue, even on the same tick. Stop affects only its lane. |
| `EB_HW_AUDIO_COMMAND(id, value)` | Publish each byte command in order, including duplicate commands and zeros. |
| `EB_HW_AUDIO_VOLUME(level)`, `EB_HW_AUDIO_COMMIT()` | Set master gain in the source range, with zero silent. Publish the complete group of audio updates without advancing time or restarting oscillators. |
| `EB_HW_VOICE_WRITE(channel, waveform, phase_step, volume)` | Present a logical voice at the declared tick. The source program defines pitch units, waveform identities and range. |
| `EB_HW_VOICE_PATCH(channel, patch)` | Select an instrument by byte ID and restore its initial modulation depths. Use `EB_WAVE_PATCH` alone as the waveform. |
| `EB_HW_VOICE_MODULATION(channel, modulator, depth)` | Change one patch input without triggering a new note. The input ID and depth are bytes. Zero depth disables that input. |
| `EB_HW_KEY()` | Sample one held ASCII key or `EB_KEY_NONE`. Keep debounce and repeat in the rules. |
| `EB_HW_SCROLL(region, x, y)` | Set the view origin in logical pixels within a region configured during setup. |
| `EB_HW_SPRITE_FLAGS(slot, flags)` | Supply visibility, flips, independent doubling on X and Y, background priority and multicolor using `EB_SPRITE_*`. Zero hides the slot. Keep the full coordinate in the position argument and palette bits in the palette argument. |
| `EB_HW_SPRITE_OVERLAP(group)` | Sample a byte of latched hits once. Bit 0 represents logical slot `8 * group`. Use only if the target reproduces the original collision rules and timing. |
| `EB_HW_VOICE_PULSE(channel, width)`, `EB_HW_VOICE_ENVELOPE(channel, attack, decay, sustain, release)`, `EB_HW_VOICE_GATE(channel, on)` | Use source units for pulse width and envelope parameters. Preserve every gate transition in order, including off and on in the same tick. |

These names are optional binding conventions. A target implements the operations
it uses. Leave display modes, region definitions, graphic uploads, audio
instruments and interrupt installation in custom setup code. Keep specialized
playback in an adapter when a voice snapshot cannot represent it. For a
scrolling display, update the origin or changed rows when possible. Measure
the worst frame before copying both full planes every tick.

Keep preprocessor choices together in the adapter. If unconnected sprite,
scroll or voice updates can be omitted, include
[`<cc8b_hw_output.h>`](../../compiler/include/cc8b_hw_output.h) once **after**
binding the real outputs. Perform any checks for required pairs of operations
before this include. The header supplies empty macros for missing presentation
outputs, so the same calls work in every build. Their arguments disappear
too. Sample inputs and change state before the call. The header leaves
input, collision and tile/color access to the program or its adapter.

Always update positions and visibility used by the rules even if the output
binding is replaced. A useful test runs the same two sprites through the
default and a recording adapter, once overlapping and once separated. Check
the collision result in both runs. Include positions crossing X = 255 and
horizontal-only and vertical-only scaling.

#### Frame and scanline events

Bind display requests before including `<cc8b_hw.h>`. It includes
[`<cc8b_hw_display.h>`](../../compiler/include/cc8b_hw_display.h), which
can also be used on its own. These requests update the adapter's schedule.
They never invoke the core while the request is being made.

| Request | Effect |
| --- | --- |
| `EB_HW_DISPLAY_VBLANK(1u)` | Deliver one event at vertical blank each source frame until `EB_HW_DISPLAY_VBLANK(0u)`. |
| `EB_HW_DISPLAY_LINE(line)` | Replace the recurring scanline event with the next and subsequent occurrences of the specified `uint16_t` source line. Line zero is valid. |
| `EB_HW_DISPLAY_LINE_CANCEL()` | Cancel the scanline event and leave the frame event unchanged. |

Bind the line request and cancellation together. The frame binding is
independent. Unbound requests emit no code and skip argument evaluation.
Keep required work such as advancing the game clock outside those arguments.

The adapter maps source timing to its display and calls ordinary named
core functions such as `on_vblank(void)` and `on_line(uint16_t line)` in
source order. Export each independently called entry with `--entry`.
The adapter owns interrupt setup, acknowledgement and dispatch. A C64
adapter sharing one raster interrupt between these events schedules the
next due event and delivers both when they coincide. Preserve the full
line number when reprogramming it. A desktop adapter can drive the same
calls from its frame loop.

cc8b overlays function storage across calls. Never interrupt a running
core call with another one. If an event arrives during a call, record it
in the adapter and dispatch it at a safe boundary. For a time-critical
split, prepare the register values ahead of time so the adapter can apply
them on the required line. The [test adapter](../../compiler/tests/fixtures/display_events.c)
exercises line zero, line 300 and independent cancellation.

Advance the sequencer at the original clock rate. For example, a display
split and a frame boundary may share one interrupt vector. If the source
ticks music once per frame, only the frame boundary should advance it.
An independent interrupt can refill the audio buffer.

#### Sound events and continuous voices

Use [`<cc8b_hw_audio.h>`](../../compiler/include/cc8b_hw_audio.h) after the
bindings when the core needs optional audio events but owns a fallback voice
bank. It leaves `EB_HW_VOICE_WRITE` available for a presence check. The
broader output header includes these defaults and also supplies empty voice
operations. Neither header reserves mixer RAM.

Choose the interface that captures the original behavior. Use a named cue
for a phrase, an ordered command for a sequencer request, and voice updates
for continuous pitch, waveform, pulse or envelope changes. A logical lane
is a source-defined byte ID. Keep sample data, oscillator clocks, mixer
configuration and register layouts in the adapter. Avoid triggering the
same sound from both a polled request byte and a cue callback.

For FM synthesis, keep the score and the meaning of each patch input in
the portable source. The adapter maps an input to an operator or group of
operators and sets their frequency ratios, routing and output levels. A
simpler adapter can approximate a patch with a waveform or sample. Select
the patch before the first note, then change modulation while holding the
gate open. The setting persists across commits until changed or reset by
another patch selection.

The [audio example](../../compiler/tests/fixtures/portable_audio.c) records
repeated cues and commands, a zero command, gate edges and a held note
whose modulation changes across commits.
Its [native test](../../compiler/tests/platform_adapters.rs) checks the exact
byte sequence on both targets. Recording only the final volume or gate loses
a retrigger. Test clock and sample output separately in each real adapter.

#### Tile pitch and memory access

```c
#include <cc8b_hw.h>
#define TILE_STRIDE EB_HW_TILE_STRIDE(40u)
```

Select the video layout at build time. The same 40-column request works
with each layout below. Width counts visible cells. Pitch counts all cells
between successive row starts. Multiply by the entry size only when
converting to a byte address.

| Layout | Supported pitch in cells | Selected for 40 columns |
| --- | --- | ---: |
| Packed RAM, default | Requested width | 40 |
| `-DCC8B_VIDEO_C64` or `__C64__` | 40 | 40 |
| `-DCC8B_VIDEO_X16` or `-DCOMMANDER_X16=1` | 32, 64, 128, 256 | 64 |

The [VERA map format](https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2009%20-%20VERA%20Programmer%27s%20Reference.md)
uses two-byte entries. The 40 visible cells occupy 80 bytes of a 128-byte
row. A packed 40×25 source plane still holds 1,000 entries. Walk it with a
40-cell stride. In the destination, advance by `TILE_STRIDE` per row,
or skip `TILE_STRIDE - 40u` cells after each visible span. Existing source
offsets, collision data and template widths continue to refer to packed RAM.

For another layout define `EB_HW_SELECT_TILE_STRIDE(width)` before the
header. Return the smallest supported constant pitch at least as large as
the requested width, or zero if it cannot fit. cc8b checks the result at
compile time even without optimization.

Compute the logical cell once and pass it to each operation. For a row-major
map, check coordinates and the plane extent before computing the offset.
For a rotated or split map, use the source program's own mapping function.
Advance the saved offset in a loop. Avoid repeating address arithmetic across
calls or stores, where the compiler may have to discard earlier expressions.
Keep every observable read in its original order, even at an unchanged cell.

When accessing the same plane several times, save its address too.
`EB_HW_TILE_ADDR(cell)` adds a mapped base once. An existing cell-based
binding gets the cell itself. For a custom mapping define the plane's
`*_ADDR` and supported `*_AT` operations before including the header.
Keep address conversion pure. Bank selection and a device's address latch
belong in the actual accesses. Never pass a tile address to a color operation.
For a single access the ordinary cell-based form is sufficient.

For a direct 16-bit address window define `EB_HW_TILE_BASE` or
`EB_HW_COLOR_BASE`. Each selects both a volatile read and a volatile write.
Choose bases that keep the entire plane within the address space, separate
from linked code, the stack, RAM and the other plane. The linker cannot infer
the size of an arbitrary memory-mapped device. Hosted tests link
`compiler/runtime/memory.c` for a shared byte-addressed arena.
Use custom operations for banked memory, address ports and non-linear devices.
Preserve any readback used by the rules.

```c
#define EB_HW_TILE_BASE  0x8000u
#define EB_HW_COLOR_BASE 0x8800u
#include <cc8b_hw.h>
#define TILE_STRIDE EB_HW_TILE_STRIDE(40u)

void recolor(uint8_t x, uint8_t y, uint8_t palette)
{
    if (x >= 40u || y >= 25u) return;
    uint16_t cell = EB_HW_TILE_OFFSET(x, y, TILE_STRIDE);
    uint16_t address = EB_HW_TILE_ADDR(cell);
    uint8_t tile = EB_HW_TILE_READ_AT(address);
    EB_HW_TILE_WRITE_AT(address, (uint8_t)(tile | 0x80u));
    EB_HW_COLOR_WRITE(cell, palette);
}
```

The [example](../../compiler/tests/fixtures/portable_io.c) selects two device
layouts independently of the CPU. Use `-DPACKED_DISPLAY=1` for the second
layout. The [native tests](../../compiler/tests/platform_adapters.rs) check
ordered transactions and single evaluation of mapped offsets. For a real
port, compare linked sizes after each binding change. Report the change in
RAM separately from instructions emitted for data conversion.

### Video memory transfers

In whole-program C, include [`<cc8b_video.h>`](../../compiler/include/cc8b_video.h)
when the operation is a consecutive write to video memory. The caller uses a
logical destination on every machine.

```c
#include <stdint.h>
#include <cc8b_video.h>

uint8_t row[80];

void draw_row(void)
{
    eb_vram_copy(0u, 0x6000u, row, 80u);
    eb_vram_fill(0u, 0x6050u, 0u, 48u);
}
```

The arguments are a byte bank number, a 16-bit byte offset, a CPU buffer
or fill byte, and a byte count. A bank spans 64 KiB of logical addresses.
The source must stay readable throughout the copy. Each byte goes to the
next video address in increasing order. Arguments are evaluated once.
A zero count still evaluates the arguments and performs no device or source
access. Split long transfers at 255 bytes and at bank boundaries. Passing
256 to an 8-bit count converts it to zero.

For mapped memory, supply `volatile uint8_t *eb_vram_bank(uint8_t bank)`
in the same file. Return the base of the bank containing the requested
range. Only use addresses that fit the actual mapping. For instance, this
host test adapter provides the first 32 KiB of bank zero.

```c
static volatile uint8_t video[32768];
volatile uint8_t *eb_vram_bank(uint8_t bank)
{
    (void)bank;
    return video;
}
```

GCC and Clang use this interface with `-I compiler/include`. The 6502 and
Z80 whole-program compilers also use it by default. For the [X16 hardware
adapter](../x16/VIDEO.md#upload-a-run-from-c) select
`--target 6502 -DCC8B_VIDEO_X16`. Only the adapter knows the device registers.
No bank callback is needed in that configuration.

## Build and use

```sh
cargo build --manifest-path compiler/Cargo.toml
mkdir -p work
cargo run --manifest-path compiler/Cargo.toml -- \
  compiler/examples/byte_kernels.c -o work/byte_kernels.asm --stats
ca65 work/byte_kernels.asm -o work/byte_kernels.o
cargo test --manifest-path compiler/Cargo.toml
```

The compiler executable is `compiler/target/debug/cc8b`; building with
`--release` produces `compiler/target/release/cc8b`.

The compiler itself has no third-party crate dependencies. It emits ca65-format
6502 or 65816 assembly and Pasmo-format Z80 assembly. Native integration tests require
ca65/ld65 and Pasmo respectively, plus GCC and Clang for host comparisons.
The examples include `<stdint.h>` and use `uint8_t`, `uint16_t`, and `int16_t`.
They are ordinary C source files that GCC and Clang can compile unchanged.
Standard interfaces keep their required types (`int main`, `size_t`, and
library argument types); data storage and arithmetic have explicit widths.

`--target 6502` selects the default backend. `--target z80` and `--target 65816`
automatically use the whole-program frontend. Use `-O0` to inspect
unoptimized IR lowering; the normal
optimized path performs the currently implemented safe transformations.
In the default kernel path, `--stats` reports instruction bytes, static instruction
counts, zero-page usage and cycle counts for
branch-free generated functions. Data-dependent paths require execution-based
measurement; no single fixed cycle count is claimed for them.

## Native 65816 target

```sh
make cc8b
mkdir -p work
compiler/target/release/cc8b --target 65816 --link --stats --entry tile_index \
  compiler/examples/byte_kernels.c -o work/tile-65816.bin
```

The aliases `65c816` and `w65c816` select the same CPU. The frontend defines
`__CC8B_65816__` as 1 and reads the `"65816"` section of an embedded profile.
The link manifest identifies this target as `w65c816`.

The ABI uses **bank zero and 16-bit near pointers**. Enter in native
mode with E clear, M and X set, decimal mode clear and the direct page,
data bank and program bank all zero. Keep the stack in page one. Exported
routines take static arguments and return through the result slots recorded
in the manifest. Calls use `JSR` and `RTS`. The loader owns initialization.
Use the explicit byte operations below for data in other banks. Ordinary
C pointers, linked objects and function calls still stay in bank zero.

The backend shares the 6502 allocator, then uses register and flag liveness
to select `STZ`, `BRA`, accumulator increment and decrement, and unindexed
indirect operations. For adjacent word operations on private storage it
widens A once with `REP #$20` and restores byte mode with `SEP #$20`. A
single interval can include copies, arithmetic and logical operations.
Carry flows between the words of a longer sum. Independent additions
and subtractions each initialize carry inside the interval.
Public entry points and calls keep the same register widths.
Interrupt handlers must account for both accumulator widths. A 16-bit
pointer plus an offset must wrap within the bank. The compiler uses indexed
indirect addressing for a nonzero offset only when it can prove the whole
access stays in bounds. Volatile byte transfers remain ordered.

Use `make test-k2` to execute generated code and compare its costs against
handwritten routines. The [Wildbits K2 guide](../../tools/k2/README.md)
covers startup and loading the linked output as a PGZ.

### Banked CPU memory

Pass an 8-bit bank and a 16-bit offset to the intrinsics in
[`cc8b.h`](../../compiler/include/cc8b.h). The following routine copies
a byte from address `$20:C242` to the same offset in bank `$40`.

```c
#include <stdint.h>
#include <cc8b.h>

void copy_byte(void)
{
    uint8_t cell = eb_peek_far(0x20u, 0xc242u);
    eb_poke_far(0x40u, 0xc242u, cell);
}
```

Each call makes one volatile byte access. A discarded read still happens.
Incrementing a `uint16_t` offset past `$FFFF` wraps to zero in the same bank.
Advance the bank explicitly to cross that boundary. The CPU has 24 address
bits, but the board determines which addresses have memory behind them.

With a constant address, the 65816 can use long `LDA` and `STA` directly.
For a computed address, it builds a three-byte pointer in existing direct-page
scratch space. Neither operation changes the data bank register. A constant
bank of zero allows the ordinary near addressing modes.

For GCC or Clang, implement `volatile uint8_t *eb_far_bank(uint8_t bank)` in
the adapter. Return the base of the selected bank and ensure each offset
is valid in that mapping. Map bank zero to the same storage as any near
accesses to those bytes. The header allocates no backing memory.

For a 6502 or Z80 with a banked window, define `CC8B_FAR_MAPPED` before
including `cc8b.h` and supply the same function. It can switch a window
and return its base. Limit offsets to the window's actual size. Without
that binding, cc8b diagnoses a reachable far access on those targets.
The [mapped adapter tests](../../compiler/tests/video.rs) cover both
CPU backends and host compilers.

## Complete native programs

To link just the `tile_index` routine from the bundled
[byte kernels](../../compiler/examples/byte_kernels.c), select it as the entry point.

```sh
mkdir -p work
cargo run --manifest-path compiler/Cargo.toml --bin cc8b -- \
  --whole-program --link -DNDEBUG --entry tile_index \
  compiler/examples/byte_kernels.c work/tile-6502.bin
```

Omit `--link` and select an `.asm` output to use a platform-specific linker.
For 6502 and 65816, `--link` invokes `ca65`, `od65` and `ld65`. For Z80,
the Rust layout and validation layer invokes Pasmo. The flat layout is a
callable core, without a reset handler or OS loader.

```sh
cargo run --manifest-path compiler/Cargo.toml --bin cc8b -- \
  --target z80 --link --entry tile_index \
  compiler/examples/byte_kernels.c work/tile-z80.bin
```

Z80 preserves static argument/result records for exported and address-escaped
functions. Private calls can use register arguments/results and compatible tail
jumps. RAM temporaries are colored by liveness and call frames are overlaid
across disjoint call paths. Register equalities survive proven CFG joins and
loop backedges, with ABI-aware dead-register cleanup. The remaining allocation,
CPU-state reuse and instruction-selection descriptions below refer to the 6502
backend unless stated otherwise. See [Z80.md](Z80.md) for its ABI and limits.

6502 whole-program `-O1` enables [physical register allocation](../internals/REGISTER_ALLOCATION.md).
It combines ABI/flag liveness, eligible local/temporary-byte placement in X/Y,
register values across branches and loops, dead private stores, and
commutative operand selection. Eligible bytes can keep one X/Y home across
branches and loops when the whole live range needs no spills. A CFG constant
pass reuses proven A/X/Y values before the final dead-CPU rounds, which retain
memory and stack effects. A final qualified-global pass can remove repeated
ordinary direct loads while retaining every volatile/unknown observation.
Reserved pointer-cell equalities also survive proven CFG joins and backedges.
`--no-register-allocation` disables these stages while preserving the same C/IR
optimization for controlled comparisons. General spilling, edge copies and
global register-state search remain future work.

Range analysis widens changing bounds on backward edges. A loop guard can
therefore constrain the index inside the loop even after many iterations.
For a private 6502 callee, every direct caller contributes an upper bound
on unsigned byte arguments. A missing bound contributes the full byte range.
These facts can select indexed addressing and byte arithmetic when the
entire product fits. Exported and address-taken functions keep their full
input domain. Caller facts do not discharge source-level proof obligations.

Proven read-only aggregate copies avoid intermediate snapshots. A 6502
caller can also copy a single-use aggregate result from the callee frame
directly into a disjoint local or global. Unknown or volatile destinations
retain the original copy sequence. `--no-aggregate-copy` disables these copy
plans for comparisons, and `-O0` disables them in the CLI.

All whole-program backends can share repeated straight-line instruction
sequences. An applicable [embedded profile](#embedded-profiles) enables
outlining automatically at `-O1`. Use `--outline` to request sharing even
without a profile. Sharing can slow down frequently executed paths.
The extra cost per execution is relative to the original inline sequence,
including its return when present.

| CPU | Ordinary leaf call | Jump to a leaf at a return |
| --- | ---: | ---: |
| 6502 or 65816 | 12 cycles | 3 cycles |
| Z80 | 27 T-states | 10 T-states for JP or 12 for JR |

An ordinary call adds two executed instructions and two bytes of temporary
stack use. A terminal jump adds one instruction and reuses the existing return
address. The compiler checks the stack bound. Reserve the complete target stack
page, including inactive bytes. If a program inspects those bytes, pass
`--no-profile` and omit `--outline` to keep outlining disabled.

All backends can share sequences that contain direct calls. They also
recognize cold switch tables whose cases all resume at one continuation.
Calling the dispatcher once lets a table entry point directly to a callee.
The compiler checks the table entries, incoming edges and available stack
space before using this form.

The 6502 outliner also recognizes indirect accesses through complete
compiler-owned zero-page pointers. It preserves every read and write in
order. After sharing, the backend can place a tail callee immediately
after its caller to eliminate the jump. Relative branches constrain which
routines can move together. A proven flag can replace a remaining absolute
jump with a short branch when the destination is in range.

With outlining enabled, the optimizing 6502 and Z80 backends also compare
an alternative whole program. Private functions with the same control flow
can share one body by passing varying constants as byte arguments. Repeated
regions with closed control flow can become counted loops. Consecutive
constant stores to distinct ordinary bytes can become copies from a shared
read-only pool. Adjacent byte constants in the same ordinary object can
also become a little-endian word store when no access intervenes.

For a call with literal arguments in a profiled hot function, the compiler
can evaluate a private table-driven loop at compile time. This requires
known local values, bounded reads from immutable data and writes at known
offsets in ordinary objects. Volatile operations, calls, unknown values
or exceeding the evaluation limits leave the call intact. The compiler
publishes the writes only after evaluating the complete call. Callers with
dynamic arguments can still use the original function.

The comparison charges expanded code, the pool and alignment to the image.
Both backends reject an alternative that fails verification. The Z80
comparison also rejects any increase in RAM pages. The flat 6502 comparison
rejects a new call-frame spill.

The Z80 backend also tries existing function endings as shared routines,
relaxes jumps again after layout and lifts identical loads from both arms
of a branch. Cold code can jump or call into an existing ending of a hot
function without adding instructions to the hot path. When enough cold
32-bit rotates have the same memory access
pattern, it compares the complete image against one using a shared routine.
This form uses four extra stack bytes and takes 216 T-states compared with
111 inline. Profile-protected routines retain their inline rotates.

The whole-program target uses 8-bit char, 16-bit int/pointers, 32-bit long,
little-endian scalars and one-byte aggregate alignment. Ordinary C structs,
compound literals, aggregate arguments/results, static/local arrays, pointer
arithmetic, direct calls and void returns are supported. Byte/bool bitfields
pack from low to high bits within byte allocation units; signed fields extend
their declared sign bit, bool fields normalize, and writes preserve neighbors.
Object/function macros and conditional preprocessing are implemented in Rust,
with built-in contracts for the supported standard integer headers. Arbitrary
filesystem includes and [floating point](#floating-point) are not yet
implemented. Runtime 64-bit integers, indirect calls, recursion, unions and
variable-length arrays are also unsupported.

When you omit an array bound, the highest element initialized determines
the length. In the following table, the positional value `17` goes into
element 5. Moving back to element 1 leaves the length at six bytes.

```c
static const uint8_t samples[] = { [4] = 13, 17, [1] = 5 };
```

For arrays of structs, setting two fields of one record counts that
record once. After a nested designator, positional values continue through
the remaining fields before moving to the next record. Braces make each
row explicit in a multidimensional table.

Public roots and address-taken functions use static argument/result slots with
exported `__argN`/`__result` symbols. Eligible private calls use A/AX results and
profitable A/AX or A/X/Y argument transport. Frames remain allocated and are
overlaid across disjoint call paths. This ABI is
nonrecursive and nonreentrant: an interrupt cannot reenter a suspended
operation. Entry assumes binary arithmetic mode. Startup must initialize RAM
and reserve the reported zero-page scratch and hardware stack.

### Zero-initialized globals

Use the declaration prefixes from `<cc8b.h>` for writable file-scope state.

```c
#include <cc8b.h>

static CC8B_HOT uint8_t elapsed_ticks;
static CC8B_HOT uint16_t cursor;
static CC8B_BSS uint8_t screen[1024];
```

`CC8B_HOT` requests fast storage for frequently accessed state. A program
must work with the object anywhere in ordinary RAM. `CC8B_ZP` is an
equivalent spelling for code written with 6502 placement in mind.
`CC8B_BSS` identifies bulk storage. Both placement classes accept an
omitted initializer or an all-zero initializer.
cc8b rejects nonzero data, relocations and read-only objects here. The
prefixes expand away under GCC and Clang, where static storage already
starts at zero. Z80 places both groups in ordinary BSS.

Flat 6502 and 65816 builds use `$40` through `$ef` by default. For a board
with a different allocation, pass `--zp-range START..END` to the flat
linker. Both bounds accept decimal or `0x` hex. The end is exclusive, so
`--zp-range 0x40..0xf0` selects the default 176 bytes. Use `0..256` only
when the entire hardware page belongs to the program. Exclude any bytes
reserved for peripherals, firmware or interrupt handlers. The 65816 ABI
still requires a direct page base of zero.

The linker checks the final assembled extent, including any padding
needed to align the segment start. Allow at least 21 bytes for compiler
scratch. `CC8B_HOT` requests space for each whole object in declaration order,
including alignment. A request that does not fit falls back to BSS.
`CC8B_BSS` keeps bulk state out of zero page. After the globals the flat
build places the entire aligned call-frame overlay in the available space
if it fits. This keeps public argument symbols and array offsets intact.
When the overlay does not fit, the compiler prints a zero-page overflow
warning with the required and available byte counts, even without `--stats`.
The link still succeeds with all frames in ordinary RAM. This can increase
both code size and execution time.

The optional `--auto-zp` flag on 6502 and 65816 flat links fills spare
space after budgeting for explicit requests and call frames. It considers
whole, byte-aligned, zero-initialized globals with no placement prefix.
It counts the bytes each emitted access could save, then chooses the
combination with the largest estimated saving. An indexed access such
as `LDA table,Y` still needs an absolute address and earns no saving.
The compiler regenerates the program with that placement and keeps it
only if the code shrinks, the ROM estimate does not grow and no frames
spill. This extra compilation can increase build time.

If the initial frame overlay overflows, `--auto-zp` first tries to recover
space from unused compiler scratch blocks. The linker still needs a window
of at least 21 bytes. The compiler checks every scratch reference in the
new assembly, including helper routines. It accepts the layout only when
all frames fit, code shrinks and the ROM estimate stays within the original
size. Otherwise the original placement and overflow warning remain.
Use the linked symbols and the layout file for zero-page addresses.

Use `CC8B_BSS` for objects that must stay in ordinary RAM. Startup code
must clear the linked zero-page BSS range even if the source declares
no `CC8B_HOT` objects.

For a platform that reserves zero page for other uses, pass `--no-zp-frames`
with `--whole-program --link` and either `--target 6502` or
`--target 65816`. The compiler then selects
instructions for frames in ordinary RAM and omits the overflow warning.
The 21 scratch bytes and any eligible `CC8B_HOT` globals still use zero page.

For a native image, initialize RAM **once before setting entry arguments**.
Load the DATA initializer, clear `bss_bytes` at `bss_origin` and clear
`zero_page_bss_bytes` at `zero_page_bss_origin` when nonempty. Use the
linked JSON manifest. Both cleared regions occupy RAM only. Their contents
add no bytes to either the ROM or the DATA initializer. Leave them intact
between calls. The flat image exports callable functions and relies on its
platform startup for this initialization.

Custom 6502 adapters using `emit_with_profile` or standalone assembly retain
the 21-byte scratch layout and BSS frames. To enable marked globals in a
custom ca65 build, define `CC8B_ZP_GLOBALS`, reserve the reported space and
clear the half-open interval from `__cc8b_zp_bss_start` to
`__cc8b_zp_bss_end`. The Rust flat-image path uses
`emit_flat_with_profile` followed by `c99::link::build`.

### Whole-program optimization

The whole-program optimizer folds constants, removes dead functions/data,
forwards safe local values, propagates scalar ranges and known bits through
control flow, narrows arithmetic, and compacts live storage. Native lowering uses
converged bounds at each address calculation to select direct indexed addressing
for bounded nonvolatile objects and their constant field offsets. The complete
address-use tree must preserve its captured index through every access; all
intervening stores remain barriers. Full pointer arithmetic remains where this
proof does not hold. It also handles branch relaxation. Literal printf specialization,
aggressive inlining and evolutionary search remain kernel-path features;
incompatible CLI options fail explicitly.
`--stats` reports whole-program object totals, native CODE bytes and static
instruction counts for both assembly and linked output. `--link` also reports
actual segment sizes. The Z80 backend lists T-states for straight-line
functions. Measure dynamic paths with native execution tests, including
control flow and any shared routines they execute.

Whole-program sources can include `<eightbit_contracts.h>` (use
`-Icompiler/include` with GCC/Clang):

```c
#include <stdint.h>
#include <eightbit_contracts.h>
uint8_t tile_column(uint16_t pixel) {
    EIGHTBIT_ASSUME(pixel < 224u);
    EIGHTBIT_PROVE(pixel <= 223u);
    return pixel / 8u;
}
```

`ASSUME` supplies a caller precondition; `PROVE` requires the compiler to
establish the predicate. Neither disappears under native `NDEBUG`. Host debug
builds check both with standard `assert`. `EIGHTBIT_ASSERT` is a runtime check
and follows `NDEBUG`. Pure scalar and direct struct-member predicates are
supported; calls, writes, volatile reads and indirect accesses are rejected.
`/*@ assume(...); prove(...); @*/` annotations work in whole-program mode too,
but ordinary host compilers ignore those comments.

Add `--debug-contracts` to check native assumptions that cannot be proved.
Failed checks record the statement ordinal in the exported 16-bit
`__eb_contract_site` slot. The 6502 failure handler loops on BRK and the
Z80 handler loops on HALT. A platform debug handler can report the site.
Proven checks have no runtime cost, and
release assumptions emit no guard or diagnostic storage. Facts describe values
at the check: writes, aliases, calls and loop joins invalidate them as required.
Proof obligations are enforced even at `-O0`; unsupported proofs diagnose.

Bounds on an ordinary local can survive a call when every local access is
direct, no local address escapes and cc8b can bound the writes of the callee
and all the functions it calls. For example, after `if (x >= 100u) return;`,
a call that only updates a known global can preserve the proof that
`x < 100u`. The global itself loses its previous bound. An unknown pointer
write or a volatile read in the caller still invalidates the memory facts
used to discharge source proofs.

## Embedded profiles

Keep the measured choice for each target in the same C file as the functions
it affects. For example, if repeated calls in `tick` cost too much on the
6502 and `emit` dominates the Z80 trace, add this ordinary C comment.

```c
/* cc8b-profile
"6502":
  - "tick"
"z80":
  - "emit"
*/
```

Optimized whole-program builds use the target's profile automatically when
at least one listed function is reachable. Z80 and 65816 always use whole-program
mode. On 6502, select `--whole-program` explicitly. A comment never changes
the kernel ABI. Build the same source for both CPUs with the same entry points.

```sh
mkdir -p work
for cpu in 6502 z80; do
    compiler/target/release/cc8b --whole-program --target "$cpu" \
        --stats --link program.c -o "work/program-$cpu.bin"
done
```

The default balances speed and code size. cc8b keeps repeated instructions
in the listed hot functions to avoid extra calls. In colder functions it can
extract repeated sequences into shared routines when the savings justify
the call and return bytes. Existing calls and tail-call optimizations remain
eligible. GCC and Clang ignore the comment. The profile
supplies no proofs about inputs, branch outcomes or loop bounds.

On 6502 and 65816, mark both a small byte helper and its caller as hot
to let cc8b try inlining repeated calls across a single decision. After
register allocation, cc8b compares the code size and the aligned ROM size
of the complete layouts. It counts the calls that still connect hot
functions. Removing one such call can justify three extra bytes, the size
of a `JSR`. A site inside a loop counts twice, even in nested loops.
For example, eliminating two calls to the same helper, one inside a loop
and one outside, can justify up to nine bytes. The compiler rejects a new
zero-page frame spill. Cold callers can still use the original helper.
Without a profile, the inlining trial must reduce both sizes. Check the
final image and the clocks on your own input trace.

| Whole-program options | Behavior |
| --- | --- |
| Default (`-O1`) | Use the matching profile. If the target or all listed functions are absent, compile as usual. |
| `--outline` | Share code even if no profile applies. Honor any active profile. |
| `--no-profile` | Skip profile parsing and disable automatic outlining. |
| `--no-profile --outline` | Share code without protecting listed functions. |
| `--profile-use` | Require an applicable profile and enable outlining. Fail if the target or all listed functions are absent. |

`-O0` disables automatic profile selection. The explicit `--profile-use` and
`--no-profile` options are mutually exclusive.

Use the YAML subset shown above. Start each target at column one and indent
each `- ` by two spaces. Give C function names, one per line. cc8b scans the
file before conditional preprocessing, so keep the block outside `#if`.
Each target may appear once and each name once per target. Duplicate or
malformed entries cause an error when cc8b reads the profile. For an active
profile, `--stats` reports how many names matched and how many fell outside
the reachable program.

To choose the names, record a representative workload with `--no-profile`.
Replay it on the baseline, `--no-profile --outline` and profiled builds.
Compare linked bytes, executed instructions, and average and worst-case
cycles. Keep the smallest build that meets the timing budget and passes
the same behavior checks.

For an optimized build using ordinary entry points and no extra defines,
the offline example reads a CSV headed `function,code_bytes,self_cycles,target`.
Give one row per symbol, with exclusive cycles for a single target. For
example, `tick,24,17100,6502` means 24 code bytes and 17,100 cycles across all
observed executions. Pass the same entry points as the release build.

```sh
cargo run --release --manifest-path compiler/Cargo.toml --example train_profile -- \
    6502 program.c work/hot-functions.csv boot tick
```

By default the trainer protects functions covering 80% of exclusive time
before pruning. Put `--coverage 68` before the CPU to test 68% instead.
The trainer includes ties at the cutoff. Smaller percentages let more routines
share code. Measure the result, since different choices can expose different
shared sequences.

The example prints a candidate comment to standard output. Review it and
replace that target's section after comparing the new build with the best
known run. If the result is empty, omit that target's section and use `--outline`
to reproduce the size build.

The [offline training procedure](../internals/CODEGEN.md#training-an-embedded-profile)
can remove names that leave assembly unchanged. Keep raw traces in the build
directory. Compiling and running never update the source automatically.

## Kernel optimization and search

Optional evolutionary compilation repeatedly compiles safe scheduling and
commutative-operand choices, retaining the best final machine code:

```sh
cargo run --release --manifest-path compiler/Cargo.toml -- \
  --search size --search-budget 512 --seed 42 --stats \
  compiler/examples/byte_kernels.c -o work/byte_kernels.asm
```

Use `--search speed` to prioritize known cycles. The budget counts backend
evaluations per function, including the ordinary compilation, and may range
from 1 to 100,000. A fixed seed makes the result reproducible. Search retains
the baseline and cannot worsen its chosen ranking. When static cycles are
unknown, speed search falls back to size and prints a notice. `--stats` adds
before/after costs, evaluation counts, and the selected lowering.
This is an initial genetic search over legal compiler choices, not arbitrary
assembly mutation or a guarantee of globally optimal code.
Functions that retain control flow, memory access, or output keep their optimized baseline;
the current genetic genome is restricted to pure scalar SSA.

Reachability defaults to `main`, or all definitions when no `main` exists.
Select callback/library roots explicitly to remove unused definitions:

```sh
cargo run --manifest-path compiler/Cargo.toml -- \
  --entry animate --stats compiler/examples/control_flow.c -o work/animate.asm
```

`--entry` is repeatable. `--keep-all-functions` exports every definition.
Only reachable helpers are inlined, and helpers no longer referenced disappear.

## Kernel tables and mutable arrays

See [compiler/examples/array_kernels.c](../../compiler/examples/array_kernels.c) for a complete ordinary-C
example with tile colors, tone-step tables, and persistent voice state.

```c
#include <stdint.h>
static const uint8_t direction[4] = {1, 2, 4, 8};
static uint16_t counters[4];
uint16_t advance(uint8_t index) {
    counters[index] = counters[index] + direction[index];
    return counters[index];
}
```

Array extents must be explicit positive constants, with at most 65,535 bytes
per object. Initializers use the supported C16 numeric constant expressions;
values outside signed 16-bit decimal range need the `u` suffix. Missing values
are zero-filled. No initializer also means zero-filled static storage. Inferred
extents, local/multidimensional arrays, string initializers, array increment or
compound assignment, decay, and taking array addresses remain unsupported.
Indices retain signedness; negative and out-of-bounds accesses are undefined C,
rejected when known at compile time and diagnosed by the reference interpreter.
Generated code relies on valid indices and adds no runtime bounds-check library.

The backend emits linker-relocated `RODATA` for const tables and `DATA` for
mutable arrays, outside zero-page scratch. Supply those segments in the platform
linker configuration and load initialized DATA into writable memory before the
first call. Word data uses 6502 little-endian order. `--stats` reports initialized
data bytes separately from function instruction bytes. Proven byte offsets use
absolute,Y addressing, including carry across table pages; larger offsets keep
full 16-bit pointer arithmetic. Data is retained only
when referenced by surviving function roots; there is no exported-data ABI yet.
Native globals persist between calls. Each public interpreter execution models
a fresh program initialization, with nested calls sharing its arrays.

## Kernel subset

- Functions returning a byte, unsigned word, or signed 16-bit integer.
- Scalar parameters, scoped local declarations, and definite-assignment checks.
- Fixed-size file-scope `uint8_t`, `uint16_t`, and `int16_t` arrays, with optional
  `static`/`const`, numeric constant initializers, zero-filled tails, and indexed
  loads/stores. Constant expressions also define extents. Ordinary unused reads
  disappear; constant-index reads of const tables fold; unreachable data is removed.
- Assignment and increment/decrement statements; early return expressions.
- `if`/`else`, `while`, `do`/`while`, `for`, `break`, and `continue`.
- Signed/unsigned comparisons, logical negation, and short-circuit `&&`/`||`.
- Forward scalar helper calls, evaluated once and inlined with explicit limits.
- Parentheses, explicit casts, decimal/octal/hex integer literals and `U` suffix.
- Addition, subtraction, multiplication, bitwise operations, shifts, unary
  minus and complement.
- Standard spellings such as `unsigned char`, `unsigned short`, and `int`, plus
  the canonical `uint8_t`, `uint16_t`, and `int16_t` names from `<stdint.h>`.
- Comments and diagnostics with source positions.
- Literal `printf` statements specialized to byte/16-bit output; see
  [RUNTIME.md](RUNTIME.md) for conversions, limits, and the platform output hook.
- Volatile `peek`/`poke`, CPU-native-order `peekw`/`pokew`, and semantic high/low
  byte helpers `peekh`/`peekl`/`pokeh`/`pokel` in one 16-bit address space.
- `addrof(pointer)` / `toptr(address)` conversions with distinct native byte
  pointer types; zero conversion instructions on the 6502, including `-O0`.

Unsupported constructs are errors; they are not silently dropped. The compiler
recognizes the standard type names and its known-header contracts. General
typedef declarations and preprocessing are later milestones. Legacy `byte`,
`word`, and `sword` spellings remain accepted for compatibility, while project
examples and C fixtures use the standard fixed-width names.
Void-return functions, prototypes, compound assignments, and general pointer
operations beyond these byte-pointer conversions are not yet supported.
No 32-bit or floating-point support is linked
by default; these types currently produce explicit diagnostics.

The known headers are `<stdint.h>`, `<stdio.h>`, and `<eightbit.h>` (quoted
forms also work). The first supplies canonical fixed-width names, the second
the supported `printf` contract, and the third memory intrinsics. Hosted memory
definitions are in [the memory header](../../compiler/include/eightbit.h) and
[the host implementation](../../compiler/runtime/memory.c); native code has
an immutable zero base and needs no backing array. High/low helpers take a word
base address and preserve the CPU's byte order. See [RUNTIME.md](RUNTIME.md).

Run the C examples and memory checks with Clang and GNU GCC.

```sh
make test-c
```

## Optimizer contracts in comments

Start with `/*@ prove(index < 128u); @*/` for a compile-time proof after
inlining. If the compiler cannot establish it, check the logic. Use
`/*@ assert(index < 128u); @*/` for a runtime check when a violation should
stop the program. Proven assertions cost nothing. Reserve
`/*@ assume(index < 128u); @*/` for preconditions guaranteed by the caller.
A reachable contradiction in a proof or assumption fails compilation.
For example, a record writer may receive a slot number validated upstream.
An assumption on that slot can bound an indexed store for native register
allocation even when the compiler cannot follow every upstream check.
The bound applies at that point. Replacing the slot invalidates the old
bound, and a branch join must account for every incoming path.

`--debug-contracts` emits guards for unproved assumptions. `--emit-checked-c`
emits an instrumented copy for GCC/Clang, preserving C16 predicate conversions.
Checks use the original values before refined facts become available. Ordinary
C builds continue to ignore the comments. See [CONTRACTS.md](CONTRACTS.md) for
syntax, build modes, supported predicates, and the native failure hook, and
[compiler/examples/contracts.c](../../compiler/examples/contracts.c) for a complete source example.

Range facts also narrow arithmetic while retaining the public word interface.
For example, a word argument constrained below 16 can be multiplied by three
using a byte operation and returned with a zero high byte. Ordinary masks work
without annotations. [compiler/examples/range_kernels.c](../../compiler/examples/range_kernels.c) shows
bounded sums, differences, shifts, and a full-width sum that must keep its carry.

## Loop optimization

Repeated word-index products
can become incremented offsets, and safe invariant calculations move into an
existing loop preheader. Native lowering branches directly on eligible
comparisons and updates single-use local counters in place. Proven byte-sized
comparison operands avoid word comparisons while preserving C's `int` result.

Counted byte fills, copies, and zero-initialized word sums also get competing
register plans. Y holds the counter; the smallest summation plan keeps the high
accumulator byte in X and uses one scratch byte. General CFG lowering remains
candidate zero and handles unsupported shapes. Stable local loads and their
non-widening copies can share storage when no live snapshot crosses a write.
See
[compiler/examples/loop_kernels.c](../../compiler/examples/loop_kernels.c) and the legality restrictions
in [PIPELINE.md](../internals/PIPELINE.md). General CFG register allocation, unrolling, and
broader induction proofs remain work. Invariant setup can cost more on very
short trips, so measured size/cycle comparisons still matter. Dynamic loop
cycles are unknown in static statistics; Fastest uses its size fallback.

## Integer contract

The target model has 8-bit unsigned characters and 16-bit integers/words.
Byte operands undergo C integer promotion before arithmetic. Assignment,
explicit casts, and return conversion are represented explicitly in the IR.
For example, `(a + b) >> 1` must retain the carry when `a` and `b` are bytes.

Unsigned arithmetic wraps at its declared width. Signed overflow, invalid shift
counts, and shifting a negative signed value left are not given invented wrap
semantics. The executable IR specification reports undefined cases so tests
cannot accidentally bless them as correct results. Signed right shift is
documented as arithmetic; conversion to signed 16-bit uses two's-complement
representation on the target.

An ordinary host C compiler commonly has 32-bit `int`. Portable programs must
be defined under both models, using explicit unsigned widths where needed.
Cross-checking only the host's wider arithmetic is insufficient.
Fixed-width declarations alone do not suppress C integer promotions: word
multiplication must select unsigned arithmetic where needed, and wrapping a sum
before a right shift requires an explicit conversion. No code may infer pointer
size from an integer type. Pointers remain pointers, buffer sizes use `size_t`,
and wider numeric state must have a stated range requirement.

## Initial 6502 ABI

Parameters occupy consecutive little-endian bytes at `$20..$3F`. Byte results
return in A; word results return low byte in A and high byte in X. The backend
uses `$40..$EF` for caller-clobbered scratch and reuses slots after their last
use. A, X, Y, and flags other than D are caller-clobbered. C helper calls are currently inlined;
output alone calls the platform's `__eightbit_putchar` hook.
Callers must enter with the decimal flag D clear, and compiled routines return
with D clear. Routine entries emit no `CLD`, including unoptimized code.
Platform startup and adapters entering from decimal-mode code establish binary
mode once. The external output hook may change D, so generated code restores it
immediately after that hook returns.

This is a testable standalone ABI, **not yet an operating-system-specific memory
map**. A C64/X16 program must reserve compatible storage and integrate its linker,
interrupt rules, and calling convention. This initial ABI requires its fixed
zero-page storage. The whole-program flat 6502 linker can move call frames
to ordinary RAM and reports that fallback with a warning.

See [6502 code generation](../internals/CODEGEN.md#6502) for the selection
rules behind the generated assembly.

## Platform integration and remaining work

The compiler emits callable native code. A platform adapter supplies
startup, input, display and audio. The [X16 guide](../x16/README.md) covers
these integration steps. Use the [explorer](EXPLORER.md) to inspect generated
instructions, then profile the linked application on its target.

Further work includes Z80 platform integration, separate object/archive
linking and more aggressive register and address optimization. The CPU
models used for testing stay outside the compiled program.

The earlier scalar/kernel regression baseline recorded 507 test invocations
(twelve CPU-support fixtures in fourteen integration binaries) and 34,553,170
compiled/reference function calls. It includes an ordinary-C oracle, exhaustive byte inputs, word boundaries,
seeded expression generation, every available candidate for the reference
kernels, all byte multiplication constants, both genetic search objectives,
control flow, inlining, tree shaking, every 16-bit signed/unsigned decimal
output against ordinary C, volatile memory operations, both word orders, and
every pointer/address offset. Pointer narrowing regressions cover computed
addresses and shared high/low uses; conversion costs match native identities.
All fourteen scalar and six memory reference routines now match measured
hand-written byte/cycle/scratch costs. A separate word-selection corpus checks
every candidate against original IR, ordinary C, and assembled execution,
including explicit size-versus-speed choices. Array tests add 32,841 native
executions with complete mutable-data snapshots compared against Clang and GCC;
three full-index lookup routines now match their handwritten reference costs.
Proven byte offsets use direct indexed addressing without pointer scratch.
Another 34,539 native checks exercise those paths against paired handwritten
references, including forced page crossings and shared full-word index uses.
Range narrowing covers 1,475,389 native executions, with seven more arithmetic
routines matching handwritten byte/cycle/scratch costs. This covers constrained
word returns, original-width debug guards, byte-shift loops, and scope/mutation
barriers against both host compilers and the original C16 interpreter.
Loop validation covers 11,263 transactions and 81,828 native calls, including
complete memory snapshots, ordered device and self-copy traces, wrapping
recurrences, and zero-trip safety. Every available counted-loop candidate is
checked against independent size, scratch, and cycle models, including actual
branch/table page crossings. Fill and copy match the handwritten code sizes;
the two selected summation plans use fewer bytes and less scratch than those
references. General loops retain further optimization opportunities.
CFG arithmetic selection adds 223,100 source-defined transactions and 1,625,304
native executions, including every available candidate and three independent
handwritten references. The gated multiply-by-three kernel falls from 74 to
49 bytes and from 547 to 71 measured maximum cycles; its hand reference remains
smaller and faster under that milestone's earlier entry convention. With the
binary-mode ABI, those generic/selected costs are 73/48 bytes and 545/69 maximum
cycles. Native tests enter with D clear, reject returns with D set, and verify
external-hook restoration. Explorer tests cover both targets, compilation
options, diagnostics, fixed routes, request limits and source handling.
These checks establish a regression baseline; they do not prove every future C
program correct or make the unfinished frontend complete.
