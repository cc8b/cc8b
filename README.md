# cc8b

**cc8b lets you use C as a cross-platform assembly language for 8-bit
machines.** You choose which values fit in a byte, how to lay out data in
memory and when to access hardware registers. The compiler chooses the
instructions, CPU registers and addressing modes for each target.

Write the shared logic in one standard `.c` file. Test it on your desktop
with GCC or Clang, then use cc8b to compile the same source to native
**6502**, **65816** or **Z80** code. Keep machine-specific I/O in a small adapter.

We built these tools for **advanced coding agents**. An agent can use
`da8b` to disassemble a program, verify the listing byte for byte with
`as8b`, then translate a routine into C and compile it with `cc8b`.
The [cc8b C skill](skills/cc8b-c/SKILL.md) shows agents how to split
the translation across workers and test each routine against the original.
The [X16 porting skill](skills/port-x16/SKILL.md) guides the agent through
hardware limits, performance measurements and tests of the native port.
The [clean-room notes skill](skills/port-to-clean/SKILL.md) records observed
behavior and original media hashes in a prose-only
[.clean file](skills/port-to-clean/references/format.md). A fresh agent can
use these notes alongside the original media and independent tests.

cc8b optimizes aggressively for both speed and code size. In our
[6502 benchmarks](docs/internals/BENCHMARKS.md#current-results), it matched
the size and cycle counts of all 14 handwritten assembly routines, from
byte arithmetic to 16-bit multiplication and tile addressing.

We started cc8b to bring classic 8-bit software to the Commander X16.
Its 8 MHz CPU and VERA graphics chip make it a good fit for many programs
originally written for the Commodore 64 and similar machines.

## What cc8b is not

cc8b is not a general-purpose C toolchain for 8-bit systems. It implements a
[subset of C](docs/tools/CC8B.md) without a full C standard library or POSIX
environment.

**cc8b deliberately leaves out inline assembly.** Embedding instructions
for one CPU ties the shared C code to that processor. When a platform needs
a special instruction, use or add a [compiler intrinsic](docs/tools/CC8B.md#intrinsics).
The C code names the operation, and each backend chooses how to implement it.

**Do not rely on `<stdlib.h>`, `<stdio.h>` or other runtime libraries in code
you compile with cc8b.** Use fixed-width types from `<stdint.h>` in the shared
code. Keep file access, logging and other platform services in the adapters.

For small 6502 routines, cc8b can [expand certain `printf()` calls](docs/tools/RUNTIME.md#literal-printf-subset)
at compile time. The format string must be a literal, and the target supplies
the character output routine. This feature provides only a small part of
`<stdio.h>`. If your program depends on standard library services, choose a
toolchain that provides them for your target.

## Quick start

Build the tools with Git, Make and stable Rust.

```sh
git clone https://github.com/cc8b/cc8b.git
cd cc8b
make
export PATH="$PWD/compiler/target/release:$PATH"
```

For X16 development, run `make emulator` to install the optional
[emulator and system firmware](tools/x16_compat/README.md) in `emulator/`.
Keep external projects in independent checkouts under `ports/`. Git
ignores both directories. The tools build and test without them.

For the Wildbits K2, `make k2-run` clones the
[Rust emulator](https://github.com/benjcooley/wildbitsk2-emu) into
`emulators/wildbitsk2-emu/` and boots the verified firmware. The checkout
stays independent of cc8b. `make k2-probe` runs a [standalone C example](tools/k2/README.md)
in both CPU modes without downloading firmware.

### Build and test directories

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

## What makes cc8b different?

On an 8-bit CPU, a single extra bit can change the cost of an entire
calculation. Consider this function from the [C examples](compiler/examples/byte_kernels.c).

```c
uint8_t average(uint8_t left, uint8_t right) {
    return (left + right) >> 1;
}
```

If both inputs are 255, the sum is 510. The ninth bit matters. On the
6502, cc8b keeps it in the CPU’s carry flag and rotates it back into the
answer.

```asm
    lda $20
    clc
    adc $21
    ror a
    rts
```

The result is 255. For all 65,536 possible input pairs, cc8b and the
[handwritten version](compiler/tests/fixtures/handwritten_6502.s) take
**7 bytes, 16 cycles and zero scratch bytes**, including the return.

cc8b optimizes at two levels. It follows the values your C program actually
uses, narrows operations where safe and removes unreachable functions.
Then it works with the target’s registers, flags and instruction costs.
For small routines it can try several instruction sequences and compare
their cost. For a complete program, measure the busiest frame on the target
hardware. Memory layout, branches and I/O all affect the result.

When sharing repeated code saves space but slows a hot loop, keep the
[measured choice](docs/tools/CC8B.md#embedded-profiles) in the C file.
A short YAML comment lists the functions to protect on each CPU. Optimized
whole-program builds automatically use a matching profile without a trace
file. Pass `--no-profile` to ignore it. Compare linked bytes and executed
instructions, then check the time budget in 6502 cycles or Z80 T-states.

The compiler is written in Rust, with its own [C subset](docs/tools/CC8B.md),
[optimizer](docs/internals/PIPELINE.md) and native code generators. New
CPU backends can reuse the same C front end. Each platform supplies a
small adapter for its own video, audio, controls and clock.

## Where does the data live?

In the 8-bit programs we port, most data structures are globals.
Display buffers, input flags and timing counters often live at fixed
addresses so routines can access them directly. Use file-scope
`static` objects for state that belongs to one C file. If a routine
always updates the same object, refer to its fields directly. Passing
a pointer to the whole state through every call can cost instructions
and obscure which addresses the compiler can use.

Keep **hot state under 256 bytes**. On a 6502, the counters, flags and
coordinates used most often can then fit in zero page, where many
instructions are shorter and faster. Budget for the space your platform
and compiler already use. A small global alone does not guarantee zero-page
placement. Keep maps, graphics and other bulk data in ordinary memory.

**cc8b generally avoids a software stack for arguments and locals.**
Its whole-program compiler assigns registers or fixed RAM slots at compile
time. If `tick()` calls `move()` and then `draw()`, the two routines can
reuse the same temporary storage. A value in `tick()` that must survive
both calls still needs its own space.

This is why cc8b excludes direct and mutual recursion. A second invocation
could overwrite the first one's live data. An interrupt handler must also
avoid reentering code that uses those slots. The CPU still uses its hardware
stack for return addresses, interrupts and occasional temporary values.
See the [calling convention](docs/tools/CC8B.md#complete-native-programs)
for details.

## Check the quality of generated 8-bit code

**Compile the C back to the source CPU first.** When moving a Z80 program
to the X16, compare cc8b’s Z80 listing with the original Z80 instructions.
An extra pointer load or a word division where a byte sufficed can reveal
a problem in the C translation or a missed compiler optimization. Compare
[the same operation, including callers and helpers](skills/cc8b-c/references/source-comparison.md).
Then measure the 6502 build against the X16’s own time and memory limits.

Use [eightbit-explorer](docs/tools/EXPLORER.md) to see where cc8b can
generate smaller or faster code. After the [quick start](#quick-start), run

```sh
eightbit-explorer
```

Open [127.0.0.1:8765](http://127.0.0.1:8765), load **Byte arithmetic** and
enter `average` under **Entry roots**. Click **Compile**, then switch
**Target** from **NMOS 6502** to **Z80**. Look for how each CPU preserves
the ninth bit. On Z80, a byte add followed by `rra` can recover it from
carry. If cc8b widens both operands first, that gives you a specific
optimization to test against handwritten assembly. Reduce a missed
optimization or incorrect result to a small C case and keep it as a
regression test when you fix the compiler.

## Prove first, then assert

Start with **`EIGHTBIT_PROVE`**. If cc8b can establish the condition at
compile time, the check costs zero bytes at runtime. If the proof fails,
check the logic first. When the condition depends on information the
compiler cannot see, use **`EIGHTBIT_ASSERT`** to check it at runtime.

For a 16 × 16 tile map, check that the index fits in a byte **before**
narrowing it. A check after the cast would miss overflow.

```c
#include <stdint.h>
#include <eightbit_contracts.h>

uint8_t tile_index(uint8_t row, uint8_t column) {
    EIGHTBIT_ASSUME(row < 16u);
    EIGHTBIT_ASSERT(column < 16u);
    uint16_t index = row * 16u + (column & 15u);
    EIGHTBIT_PROVE(index <= UINT8_MAX);
    return (uint8_t)index;
}
```

- **`EIGHTBIT_PROVE(index <= UINT8_MAX)`** fails compilation if cc8b
  cannot prove the bound, even at O0. Remove the row assumption to see
  the proof fail.
- **`EIGHTBIT_ASSERT(column < 16u)`** checks the caller's column at
  runtime. Defining `NDEBUG` removes it. The mask still bounds the column.
- **`EIGHTBIT_ASSUME(row < 16u)`** lets cc8b trust a caller guarantee
  and optimize around it. Use this only when you control the inputs.
  Enable `--debug-contracts` to check unproved assumptions at runtime.

**A false assumption can make desktop and 8-bit builds disagree.**
For example, [`triple_nibble`](compiler/examples/range_kernels.c) promises
`value < 16` in a comment. GCC and Clang ignore the comment and return
300 for an input of 100. The optimized 6502 routine can use one byte
and return 44. A proof that relies on a false promise offers no protection.

Keep predicates free of side effects. Native cc8b retains assumptions and
proofs with `NDEBUG`. With GCC or Clang, add `-Icompiler/include`. All three
macros use standard `assert` on the host and disappear with `NDEBUG`.
Test boundary values on both builds with checks enabled. Use an ordinary
`if` for invalid input the program must handle in release builds.

Paste this example into the explorer, clear **Entry roots**, select **Z80**
and toggle **Debug contracts** between compilations to see the extra row
check. The 6502 explorer uses [comment contracts](docs/tools/CONTRACTS.md).
For the header on 6502, use [`cc8b --whole-program`](docs/tools/CC8B.md#complete-native-programs).

### Measure the effect in the explorer

Load **Contract effects** and choose **View without contracts**. The
explorer recompiles the same source at the same optimization level. The
table shows the difference for each function. Look for the bounds checks
in `checked_column`, the shorter `tile_column` and the unchanged
`wrapped_column`, where a mask already proves the bound.

Load **Checked division · Z80** to see how an assertion can make the
whole program smaller. The check costs instructions, but the compiler
can select a much smaller division routine. Compare the total code bytes
including shared helpers. Use the unchecked listing for inspection only.

## Native ports

The approach works beyond the X16. Start with a detailed disassembly of
the original program binary. Translate its behavior into **one
readable, portable C file**. Give each platform a small adapter for graphics,
sound, input and timing. Now the same program can run on another 8-bit
machine or a modern computer.

**A port runs native code on the destination CPU.** It uses the destination
machine’s own hardware. It needs neither an emulator for the original CPU
nor an FPGA recreation of the original machine.

<p align="center">
  <img src="images/native-port.png" width="640" alt="Native graphics output from an 8-bit port running on the Commander X16.">
  <br>
  <em>A native build compiled with cc8b, captured in the Commander X16 emulator.</em>
</p>

This game builds to any platform. When built for the MAME platform it reproduces the game with an entirely new
rom which **fits into 16K and runs on the same hardware as the original, looks and plays like the original but 
with an entirely different set of instructions/code**.

[Porting workflow](docs/PORTING.md) · [Tool guides](docs/tools/README.md) ·
[Compiler internals](docs/internals/README.md) · [Porting skills](skills/)

## One source, two ways to run it

**On another 8-bit machine**, compile the C for the destination CPU and map
the original hardware operations onto the new machine. A successful port
needs enough CPU cycles per update, usable memory, video bandwidth and
sound capability. Measure the busiest update, including interrupts and
output transfers, to see whether the new machine can keep up.

**On a modern computer**, compile the same C with GCC or Clang and supply
a host adapter. You can step through a routine in a debugger, run a recorded
input sequence, or compare state changes with the original program.

## How a port works

1. **Map the original.** Identify the processors, entry points, memory
   regions and tables. [da8b](docs/tools/DA8B.md) produces raw and annotated
   assembly listings and a routine index. [as8b](docs/tools/DA8B.md#cpu-selection)
   rebuilds the listings so you can compare every byte with the input.
2. **Translate the behavior.** Follow the routines and data in the listing.
   Write the logic in readable, fixed-width C. Keep intentional overflow,
   update order and timing quirks. The tools help you trace and verify the
   program. You decide what the instructions mean and write the C.
3. **Separate the hardware.** For example, a program might write a character
   and a color to display memory. Keep those values in the shared state.
   An 8-bit adapter can update a hardware tile map while a desktop adapter
   draws the same character into a window.
4. **Measure the result.** Replay identical inputs and find the first tick
   where the two runs differ. Inspect costly routines with the
   [compiler explorer](docs/tools/EXPLORER.md).

The [X16 porting guide](docs/x16/README.md) works through a hardware
budget and shows how to test a port with an [optional emulator](tools/x16_compat/README.md).

## Try the toolchain

After the [quick start](#quick-start), try these examples from the repository
root. These commands use only the bundled C source.

```sh
mkdir -p work
cc8b --target 6502 --stats compiler/examples/byte_kernels.c -o work/kernels.asm
cc8b --target 65816 --entry average compiler/examples/byte_kernels.c -o work/average-65816.asm
cc8b --target z80 --entry average compiler/examples/byte_kernels.c -o work/average-z80.asm
da8b --list-targets
```

Look for `_average` in `work/kernels.asm` to see the seven-byte routine
above. The `--stats` output reports which implementation cc8b chose, how
many alternatives it considered and what the result costs.

Without Make, use `cargo build --release --manifest-path compiler/Cargo.toml --bins`.

## What’s included

- [cc8b](docs/tools/CC8B.md) is an optimizing compiler written in Rust for
  a byte-oriented C subset. It generates native 6502, 65816 and Z80 code.
- [da8b and as8b](docs/tools/DA8B.md) handle disassembly and assembly.
  Their processor registry is independent of the C backends. The target
  listing distinguishes implemented processors from planned ones.
- [eightbit-explorer](docs/tools/EXPLORER.md) lets you inspect 6502 or Z80
  assembly in a local browser and compare function sizes before and after
  optimization.
- [Porting guides](docs/README.md) and [skills](skills/) cover hardware
  selection, translation, platform adapters and verification.

## Verification

Run `make check` to type-check the Rust targets, `make test` for the Rust
and Python suites, and `make test-c` to compare the C examples under GCC
and Clang. Full validation also uses Python 3, ca65, ld65, od65 and Pasmo.
The [benchmarks](docs/internals/BENCHMARKS.md) compare generated routines
with handwritten assembly.
