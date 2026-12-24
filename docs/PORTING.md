# Port an 8-bit program

Start with a short, repeatable interaction. For example, move a cursor on a
tile grid and play a tone when it reaches an edge. This tests input, state
updates, screen addressing and the audio clock together.

## 1. Decide whether the hardware fits

Record the original board revision, display orientation, update rate, sound
channels, controls and the scenes with the most work. For the target, calculate
cycles per tick as CPU clock divided by ticks per second. Subtract
interrupts, display transfers and audio service. Time a busy tick on the
target and account for memory banks that cannot be visible together.

A custom character set, grid of color attributes and a few moving sprites
often map well to another tile machine. If a full-screen redraw alone misses
the deadline, try updating changed tiles or measuring a smaller scene first.
If the target still cannot sustain the required update rate, recommend
another machine or agree on a specific compromise before translating more
code. The [X16 guide](x16/README.md) works through a sample budget.

## 2. Get a reference you can test

Identify each CPU, load address, memory window, reset and interrupt entry,
and shared RAM area. Keep this information and the disassembler options with
the source. Generate both numeric and symbolic listings for each image.
The [assembly guide](tools/DA8B.md) walks through this process with a short
program and a table of entry addresses.

Compare the raw listing, annotated listing and function index. Follow jumps,
calls, tables and known entry points. A branch into an operand can be
intentional. Confirm both paths before changing a boundary. A byte-for-byte
assembly round trip proves that the bytes survived. Behavior needs its own
tests.

## 3. Translate a small piece and compare it

Use the [standard port folder](../skills/cc8b-c/SKILL.md#one-c-file-per-port) in the
[application project](README.md#optional-ports). Keep all port behavior in one
portable `.c` file. Use fixed-width types, ordinary C syntax and
[cc8b.h](../compiler/include/cc8b.h). Budget frequently accessed globals
separately from larger arrays, display buffers and compiler scratch. On
6502, account for bank selectors and system use before assigning zero-page
addresses. Check actual target offsets before
sharing state with assembly.

Use the same initial RAM, switch settings and input edges on both sides.
Record the first differing tick and field. Compare timers, counters,
coordinates, sprite priority and sound requests. A deterministic host test
makes that first mismatch easy to reproduce. Check [target layout](reference/README.md#memory-layout)
before comparing raw bytes.

For larger listings, [divide independent routines among agents](../skills/cc8b-c/references/verification.md).
Give each owner a precise memory and register interface. Run each routine
against the reference, then rerun with the real callers after integration.
Enumerate small input domains including flags and initial state. Record
the exact coverage and identify any larger domains tested by sampling.

[Compile back to the original CPU](../skills/cc8b-c/references/source-comparison.md)
when supported. If the source was Z80, compare the generated Z80 with the
annotated listing before evaluating the 6502 build. Look for extra work
introduced by the C representation and reduce missed compiler optimizations
to tests. Verify the destination on its own timing and memory budget.

## 4. Build one complete interaction

Bind the [shared hardware macros](tools/CC8B.md#compile-time-hardware-bindings)
in the platform build. Keep memory maps, setup, device access, interrupt
handlers and packaging under the platform directory. Use the same C file
for every target. Preserve the update rate when the target refresh differs.
[Scale optional effects by capability](../skills/cc8b-c/SKILL.md#scale-presentation-by-capability)
so even two builds for one machine can choose different budgets.

Run the host comparison before packaging the program for the machine.
See [X16 validation](x16/MCP.md) for live checks. Inspect the [generated code](tools/EXPLORER.md) if a routine
misses its budget. Compare equivalent routines and report code, constant
data, RAM, stack and distribution size separately.

## 5. Test the packaged program

Boot the standalone release from an empty directory. Exercise startup,
simultaneous inputs, transitions, reset, exit and a second launch.
Check the heaviest scene for dropped ticks, lost sprites and audio underruns.
Record the exact source revision, target, build command, input trace and
unverified cases in the project README. Distinguish host tests, emulator
measurements and results observed on physical hardware.


Use the [optional switch conventions](../skills/cc8b-c/SKILL.md#optional-fixes-mods-and-test-controls)
for fixes, modifications and test cheats. Verify the default behavior with
all three disabled.

## Porting with an agent

Give the agent the [C skill](../skills/cc8b-c/SKILL.md), the CPU, the load
address and the input you want to verify. For example, with a local 6502
image loaded at `$0300`, ask it to run these commands in a private workspace.

```sh
da8b --target 6502 --origin 0x300 demo.bin -o demo.asm
as8b demo.asm -o copy.bin
cmp demo.bin copy.bin
```

On Windows use `fc.exe /b demo.bin copy.bin` for the byte comparison.
If the files differ, resolve the CPU, load address or data boundaries first.
Keep private images and listings out of the public tree. The
[tool guide](tools/DA8B.md#round-trip-a-program) includes an example you
can generate locally.

Ask the agent to translate one routine, compare the same inputs and
outputs, then integrate it into the port’s single C file. Compile back to
the original CPU when supported. Measure the destination build separately.
The [X16 skill](../skills/port-x16/SKILL.md) covers the hardware budget and
the [clean-room skill](../skills/port-to-clean/SKILL.md) covers independent
behavioral notes.

## One source, two ways to run it

**On another 8-bit machine**, compile the C for the destination CPU and map
the original hardware operations onto the new machine. A successful port
needs enough CPU cycles per update, usable memory, video bandwidth and
sound capability. Measure the busiest update, including interrupts and
output transfers, to see whether the new machine can keep up.

**On a modern computer**, compile the same C with GCC or Clang and supply
a host adapter. You can step through a routine in a debugger, run a recorded
input sequence, or compare state changes with the original program.
