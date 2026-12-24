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

Browse the [optimization inventory](#optimization-inventory),
[full list by pass and CPU](#individual-optimizations) and
[Z80 ROM comparison](#z80-rom-comparison). In our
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

The compiler is written in Rust, with its own [C subset](docs/tools/CC8B.md),
[optimizer](docs/internals/PIPELINE.md) and native code generators. New
CPU backends can reuse the same C front end. Each platform supplies a
small adapter for its own video, audio, controls and clock.

## Optimization inventory

The [whole-program optimizer](docs/internals/PIPELINE.md#whole-program-c-path)
runs on Z80 and 65816, and on 6502 with `--whole-program`. It starts at
the entry points you select. These optimizations work from ordinary C.

| Where the cost is | What cc8b does automatically |
| --- | --- |
| Unused code and data | Follow calls and references from the entry points. Remove unreachable functions, tables, branches and unused calculations. |
| Repeated work | Fold constants, reuse expressions, forward known values and remove redundant private stores. Inline small helpers and simplify again with the caller’s arguments. |
| Wide arithmetic | Track ranges and known bits through branches and loops. Use byte operations when the result permits it. Keep the carry or full product when higher bits matter. |
| Constant arithmetic | Turn unsigned division and remainder by powers of two into shifts and masks. Choose short shift and add sequences for constant products. |
| Shifts and masks | Recognize rotates, extract just the bytes a result needs and combine disjoint bit fields without a carry chain. |
| Arrays and structs | Share a scaled index across fields. Replace repeated address calculations with an indexed access or a pointer increment when bounds permit. |
| Loops | Recognize counted scans, copies and fills. Reuse counters and addresses across iterations, including paths that skip a record. |
| Calls and RAM | Pass eligible private arguments and results in registers. Keep live values across calls when the callee preserves them. Reuse RAM for temporaries and call frames whose lifetimes cannot overlap. |
| Branches and ROM | Branch directly on flags, remove redundant jumps and shorten branches after layout. Turn eligible final calls into jumps and share switch dispatch code. |

A store through a pointer can invalidate a cached value. A volatile read
can trigger hardware. The compiler has to account for both before it
reuses a load or changes the order of accesses.

### What each CPU adds

- **[6502](docs/internals/6502-OPTIMIZATIONS.md#porting-status)** uses
  zero-page slots, keeps values in A, X and Y, and selects indexed or
  indirect addressing. A counted loop can end on the zero flag from its
  last decrement, saving a separate comparison.
- **[65816](docs/tools/CC8B.md#native-65816-target)** shares the 6502
  allocator and loop optimizations. It can group word operations under
  one switch to a 16-bit accumulator, restore byte mode before calls and
  select native instructions such as `STZ` and `BRA`.
- **[Z80](docs/internals/CODEGEN.md#z80)** keeps pointers and counters in
  register pairs, reuses addresses across field accesses and selects
  instructions such as `DJNZ` for countdowns and `CPIR` for bounded
  searches. A [ROM linker](docs/tools/Z80.md#size-and-timing) can also
  replace frequent calls with one-byte `RST` instructions in free vectors.

### What you can supply

- **[Bounds](#prove-first-then-assert)** let the compiler narrow more
  operations. `EIGHTBIT_PROVE` requires a proof, `EIGHTBIT_ASSUME` supplies
  a trusted fact and `EIGHTBIT_ASSERT` checks a condition at runtime.
- **[Placement](docs/tools/CC8B.md#zero-initialized-globals)** lets
  `CC8B_HOT` request zero page on 6502 or direct page on 65816.
  `CC8B_BSS` keeps bulk data in ordinary RAM. Both use ordinary RAM on Z80.
- **[Intrinsics](docs/tools/CC8B.md#intrinsics)** express operations such as
  packed decimal addition in portable C. The backend selects the instructions
  for each CPU.
- **[Profiles](docs/tools/CC8B.md#embedded-profiles)** name hot functions
  in a C comment. cc8b can extract repeated instructions into shared
  routines elsewhere while keeping extra calls out of hot loops.
  Compare with `--no-profile` and with `--no-profile --outline` for size.

Small standalone 6502 routines also have a
[kernel optimizer](docs/tools/CC8B.md#kernel-optimization-and-search).
It compares instruction sequences and can search legal schedules with
`--search size` or `--search speed`. This search is separate from
whole-program compilation.

### Individual optimizations

Expand a group to see each optimization and its Rust implementation.
A number identifies one transformation or instruction choice. A single
pass can make several choices, and the two compilation modes implement
some of the same ideas independently.

<details>
<summary><strong>1–17 · Whole-program simplification and calls</strong></summary>

The compiler can repeat simplification after inlining and contract resolution. It retains observable effects such as volatile accesses.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 1 | [Short-circuit branches](compiler/src/c99/frontend/lower.rs) | Branch on logical AND, OR and NOT without building an intermediate Boolean. |
| 2 | [Constant folding](compiler/src/c99/opt.rs) | Evaluate operations whose operands are known at compile time. |
| 3 | [Copy propagation](compiler/src/c99/opt.rs) | Use the captured source value in place of a redundant copy. |
| 4 | [Truth tests through casts](compiler/src/c99/opt.rs) | Test a byte directly when extending it cannot change whether it is zero. |
| 5 | [Expression reuse](compiler/src/c99/opt.rs) | Reuse identical pure operations in a block while the input snapshots remain valid. |
| 6 | [Local store forwarding](compiler/src/c99/opt.rs) | Satisfy a load from the last known value of a private local. |
| 7 | [Dead local stores](compiler/src/c99/opt.rs) | Remove writes to private locals whose contents are never observed. |
| 8 | [Dead calculations](compiler/src/c99/opt.rs) | Remove unused values and the chains that produced them, preserving effects. |
| 9 | [Unreachable blocks](compiler/src/c99/opt.rs) | Discard control flow that no execution can reach. |
| 10 | [Function reachability](compiler/src/c99/opt.rs) | Keep the entry points and the functions reachable from them. |
| 11 | [Data reachability](compiler/src/c99/opt.rs) | Discard unreferenced objects while following references in initializers. |
| 12 | [Unused return values](compiler/src/c99/opt.rs) | Drop private result computations when all callers discard the result. |
| 13 | [Local storage compaction](compiler/src/c99/opt.rs) | Retire unused temporaries and local slots before allocation. |
| 14 | [Small-function inlining](compiler/src/c99/inline.rs) | Expand eligible straight-line callees under limits on code growth. |
| 15 | [Argument specialization](compiler/src/c99/inline.rs) | Simplify a candidate with known arguments before deciding whether to inline. |
| 16 | [Initializer reuse](compiler/src/c99/snapshots.rs) | Keep a single initialization value available across blocks without repeating its effects. |
| 17 | [Deferred field arguments](compiler/src/c99/field_args.rs) | Delay a safe field load until the comparison that actually needs it. |

</details>

<details>
<summary><strong>18–34 · Value ranges, bit widths and arithmetic</strong></summary>

The compiler infers facts from types and control flow. Trusted assumptions and successful checks can supply additional bounds.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 18 | [Branch refinement](compiler/src/c99/range.rs) | Use the true and false edges of a comparison to tighten operand bounds separately. |
| 19 | [Known bits](compiler/src/c99/range.rs) | Track which bits must be zero or one after arithmetic, shifts and masks. |
| 20 | [Loop bounds](compiler/src/c99/range.rs) | Combine facts from entry and back edges, then apply the loop guard inside the body. |
| 21 | [Memory facts](compiler/src/c99/range.rs) | Track scalar facts for exact storage locations until an alias or write invalidates them. |
| 22 | [Constant results from ranges](compiler/src/c99/range.rs) | Replace a pure result with a constant when its only possible value is known. |
| 23 | [Contract elimination](compiler/src/c99/range.rs) | Discharge proved predicates and remove the calculations used only to check them. |
| 24 | [Low-byte demand](compiler/src/c99/narrow.rs) | Shrink calculations when all consumers discard the upper bytes. |
| 25 | [Range-based narrowing](compiler/src/c99/range.rs) | Use narrower arithmetic when bounds show the full result fits. |
| 26 | [Division and shift narrowing](compiler/src/c99/range.rs) | Check input bounds before dropping high bytes that could affect the quotient or shifted result. |
| 27 | [Widening product](compiler/src/c99/range.rs) | Multiply two proven bytes directly while retaining all 16 product bits. |
| 28 | [Disjoint bit fields](compiler/src/c99/range.rs) | Replace addition with OR when no bit position can produce a carry. |
| 29 | [Byte extraction](compiler/src/c99/extract.rs) | Read the required byte window of a shifted value without shifting the full word. |
| 30 | [Ordered comparisons](compiler/src/c99/ordering.rs) | Reduce relational operators to one comparison by choosing the operand order and branch sense. |
| 31 | [Constant thresholds](compiler/src/c99/ordering.rs) | Skip low bytes that cannot change a comparison against a constant boundary. |
| 32 | [Rotate recognition](compiler/src/c99/rotate.rs) | Turn complementary unsigned shifts of the same value joined by OR into a rotate. |
| 33 | [Rotate and store](compiler/src/c99/rotate_plan.rs) | Write the rotated bytes directly to a suitable destination when overlap permits. |
| 34 | [Outgoing bit](compiler/src/c99/rotate_plan.rs) | Use the last carry as the shifted-out bit if it survives every path to the use. |

</details>

<details>
<summary><strong>35–45 · Addresses, memory transfers and loops</strong></summary>

These shared analyses supply candidates to the native backends. A target can decline a candidate when its addressing modes or final costs favor another implementation.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 35 | [Caller bounds](compiler/src/c99/copy.rs) | Combine every direct caller’s bounds for an immutable private parameter. |
| 36 | [Saved pointer offsets](compiler/src/c99/copy/pointers.rs) | Track which part of a global a pointer in a word local can address. |
| 37 | [Counted pointer bounds](compiler/src/c99/copy/induction.rs) | Bound a moving pointer across all loop iterations, including the width of its final access. |
| 38 | [Record strides](compiler/src/c99/stride.rs) | Replace a repeated row or record multiplication with a fixed increment. |
| 39 | [Cursor rebasing](compiler/src/c99/cursor.rs) | Add a fixed base once before the loop and compensate when the original offset is observed. |
| 40 | [Counted fill](compiler/src/c99/loops.rs) | Recognize a countdown storing an invariant byte and lower it as a fill. |
| 41 | [Forward transfer](compiler/src/c99/byte_loop.rs) | Select a native byte walk for a fixed copy while preserving forward overlap behavior. |
| 42 | [Port streaming](compiler/src/c99/byte_loop.rs) | Write successive source bytes to one fixed volatile data port in order. |
| 43 | [Byte exchanges](compiler/src/c99/byte_loop/exchanges.rs) | Combine repeated adjacent swaps into a single forward walk. |
| 44 | [Aggregate copy](compiler/src/c99/aggregate_copy.rs) | Omit an intermediate struct or array snapshot when both spans are bounded and disjoint. |
| 45 | [Array loop recovery](compiler/src/c99/reroll.rs) | Turn repeated independent assignments into a counted walk over global arrays. |

</details>

<details>
<summary><strong>46–55 · Code size, profiles and final layout</strong></summary>

A matching profile or `--outline` enables code sharing. The additional whole-program comparison for function merging, loop recovery, compile-time calls and constant stores runs on 6502 and Z80. The shared outliner also runs on 65816.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 46 | [Function merging](compiler/src/c99/merge.rs) | Give similar private functions a shared body and pass their differing constants as arguments. |
| 47 | [Shared constant offsets](compiler/src/c99/merge.rs) | Use one argument for several constants that differ by the same offset across a family of functions. |
| 48 | [Repeated-region folding](compiler/src/c99/repetition.rs) | Recover a counted loop from repeated regions with matching internal branches. |
| 49 | [Compile-time calls](compiler/src/c99/static_calls.rs) | Evaluate a bounded table-driven call with literal inputs and emit its ordered writes in hot code. |
| 50 | [Constant store pooling](compiler/src/c99/initializers.rs) | Replace dense runs of constant stores with a copy from read-only data. |
| 51 | [Paired byte stores](compiler/src/c99/initializers.rs) | Write adjacent constants to an ordinary object as a little-endian word. |
| 52 | [Outlining](compiler/src/outline.rs) | Extract repeated instruction sequences into a helper when the calls and body together save space. |
| 53 | [Call cost estimation](compiler/src/targets/call_weights.rs) | Charge extra calls according to direct callers and enclosing loops. |
| 54 | [Hot-function protection](compiler/src/profile.rs) | Exclude profiled hot functions from extraction to keep repeated calls out of busy paths. |
| 55 | [Shared switch return](compiler/src/dispatch.rs) | Let cases with a common continuation dispatch straight to their callees and share a return. |

</details>

<details>
<summary><strong>56–76 · 6502 and 65816 addressing and storage</strong></summary>

The native 65816 target uses this backend before it selects 65816 instructions. Each target measures its own layout.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 56 | [Fast globals](compiler/src/targets/mos6502/backend/mod.rs) | Put eligible `CC8B_HOT` objects in zero page or direct page when they fit. |
| 57 | [Frame overlay](compiler/src/targets/mos6502/backend/mod.rs) | Give disjoint call paths the same RAM slots. |
| 58 | [Return-slot reuse](compiler/src/targets/mos6502/backend/mod.rs) | Let a private local that supplies the return value share its result slot. |
| 59 | [Fast call frames](compiler/src/targets/mos6502/backend/mod.rs) | Use the remaining zero page or direct page for the complete frame overlay when it fits. |
| 60 | [Slot packing](compiler/src/targets/mos6502/backend/frame_slots.rs) | Pack temporary cells after register allocation and compare the result with aligned layouts. |
| 61 | [Delayed loads](compiler/src/targets/mos6502/backend/storage.rs) | Read an ordinary operand at its use when intervening stores cannot change it. |
| 62 | [Absolute indexing](compiler/src/targets/mos6502/backend/addressing.rs) | Use an absolute base and a byte index for proven in-bounds accesses. |
| 63 | [Indirect indexing](compiler/src/targets/mos6502/backend/addressing.rs) | Use a pointer cell and a bounded Y offset instead of adding a displacement to the pointer. |
| 64 | [Scaled field reuse](compiler/src/targets/mos6502/backend/addressing/scaled.rs) | Keep a scaled index in Y across reads and writes to several fields. |
| 65 | [Field stepping](compiler/src/targets/mos6502/backend/addressing/scaled.rs) | Choose between moving Y and reloading it for the actual sequence of field offsets. |
| 66 | [Private pointer windows](compiler/src/targets/mos6502/backend/global_writes.rs) | Use known caller addresses to keep indirect stores from invalidating unrelated pointer cells. |
| 67 | [Pointer reuse](compiler/src/targets/mos6502/backend/pointer_flow.rs) | Avoid rebuilding a scratch pointer when both bytes still hold the required address. |
| 68 | [Absolute cursor](compiler/src/targets/mos6502/backend/cursor.rs) | Keep a running address in an existing slot instead of adding the same base each trip. |
| 69 | [Stride selection](compiler/src/targets/mos6502/backend/stride.rs) | Compare a moving pointer, a byte offset and independent scaled indices for the same traversal. |
| 70 | [Shared index product](compiler/src/c99/cse.rs) | Compute a repeated subscript product once for several accesses. |
| 71 | [Relative pointer arguments](compiler/src/c99/copy/relative.rs) | Pass a byte offset when every caller supplies a pointer into the same 256-byte window. |
| 72 | [Aggregate result forwarding](compiler/src/targets/mos6502/backend/aggregate_copy.rs) | Copy a single-use result straight from a callee frame to disjoint storage. |
| 73 | [Snapshot registers](compiler/src/targets/mos6502/backend/snapshot_store.rs) | Keep the ends of a multi-byte snapshot in X and A across the load and store. |
| 74 | [Direct result placement](compiler/src/targets/mos6502/backend/result_placement.rs) | Write a sole arithmetic result to its final object or return slot. For commutative operations, keep a computed value in A and use the constant or symbol address as the immediate operand. |
| 75 | [In-place updates](compiler/src/targets/mos6502/backend/byte_update.rs) | Update an ordinary scalar at its address without staging a separate load and copy back. |
| 76 | [Descending transfers](compiler/src/targets/mos6502/backend/reroll.rs) | Count backward over independent byte streams when that avoids a separate comparison. |

</details>

<details>
<summary><strong>77–102 · 6502 and 65816 registers, calls and control flow</strong></summary>

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 77 | [Register results](compiler/src/targets/mos6502/backend/abi.rs) | Return eligible private bytes in A and words in A and X. |
| 78 | [Register arguments](compiler/src/targets/mos6502/backend/abi.rs) | Pass eligible private arguments in A, X and Y. A larger argument list can keep its prefix in memory. |
| 79 | [Argument placement](compiler/src/targets/mos6502/backend/abi.rs) | Compute an argument directly into its final slot when later expressions cannot disturb it. |
| 80 | [Callee preservation](compiler/src/targets/mos6502/backend/call_preservation.rs) | Keep a value across a call when the selected callee and its nested calls leave its registers intact. |
| 81 | [Private spill cleanup](compiler/src/targets/mos6502/backend/peephole.rs) | Forward private values and remove redundant stores without touching observable memory. |
| 82 | [Register promotion](compiler/src/targets/mos6502/backend/register_promotion.rs) | Keep a private byte in X or Y across branches and loops for its entire live range. |
| 83 | [Local register allocation](compiler/src/targets/mos6502/backend/register_alloc.rs) | Use otherwise idle index registers for short-lived byte values. |
| 84 | [Available registers](compiler/src/targets/mos6502/backend/register_flow.rs) | Retain register values at a join when the incoming paths agree. |
| 85 | [CPU constant propagation](compiler/src/targets/mos6502/backend/register_constants.rs) | Replace an immediate load with a transfer or index step, or omit it if the value and required flags are ready. |
| 86 | [Global reload removal](compiler/src/targets/mos6502/backend/register_globals.rs) | Reuse A for a known ordinary global when a subsequent load would return the same byte. |
| 87 | [Operand ordering](compiler/src/targets/mos6502/backend/register_select.rs) | Choose which commutative operand to keep in A and which to read from memory. |
| 88 | [Direct index operations](compiler/src/targets/mos6502/backend/register_transfers.rs) | Load, store or compare X and Y directly instead of moving through A. |
| 89 | [Transfer cleanup](compiler/src/targets/mos6502/backend/register_transfers.rs) | Remove round trips between registers when the flags permit it. |
| 90 | [Flag branches](compiler/src/targets/mos6502/backend/register_transfers.rs) | Use zero or sign from a preceding load in place of a redundant comparison. |
| 91 | [Dead register writes](compiler/src/targets/mos6502/backend/register_dead.rs) | Delete a CPU calculation only when all its register and flag results are dead. |
| 92 | [Loop rotation](compiler/src/targets/mos6502/backend/register_loops.rs) | Move the entry test to the back edge when the first iteration is guaranteed. |
| 93 | [Biased counters](compiler/src/targets/mos6502/backend/register_loops.rs) | Offset a private counter so its update sets the exit flag at zero. |
| 94 | [Dense switches](compiler/src/targets/mos6502/backend/switch.rs) | Compare the full jump table and dispatcher against a chain of comparisons. |
| 95 | [Shared endings](compiler/src/targets/mos6502/backend/suffix.rs) | Redirect cold paths to an existing matching instruction suffix. |
| 96 | [Tail layout](compiler/src/targets/mos6502/backend/finish/placement.rs) | Place a tail callee after its caller so control can fall through. |
| 97 | [Branch relaxation](compiler/src/targets/mos6502/backend/finish.rs) | Use a relative branch when its final destination is in range. |
| 98 | [Jump threading](compiler/src/targets/mos6502/backend/finish.rs) | Bypass eligible jump-only targets while preserving other entries. |
| 99 | [Identical load prefixes](compiler/src/targets/mos6502/backend/finish.rs) | Move matching loads ahead of a carry or overflow branch without changing memory access order. |
| 100 | [Shared branch suffixes](compiler/src/targets/mos6502/backend/finish.rs) | Move an existing jump so that both paths execute one copy of the common ending. |
| 101 | [Conditional returns](compiler/src/targets/mos6502/backend/finish.rs) | Branch to a reachable `RTS` instead of keeping an extra local return. |
| 102 | [Flag-based jumps](compiler/src/targets/mos6502/backend/finish.rs) | Replace an absolute jump with a short branch when the flag outcome is known on 6502. |

</details>

<details>
<summary><strong>103–119 · 6502 and 65816 arithmetic and instruction selection</strong></summary>

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 103 | [Byte products](compiler/src/targets/mos6502/backend/arithmetic.rs) | Build short constant products with shifts and additions in A. |
| 104 | [Word products](compiler/src/targets/mos6502/backend/arithmetic.rs) | Keep the original operand and partial result in registers for multiplication by three or five. |
| 105 | [Power-of-two multiplication](compiler/src/targets/mos6502/backend/arithmetic.rs) | Shift the source instead of invoking the multiply helper. |
| 106 | [Power-of-two division](compiler/src/targets/mos6502/backend/arithmetic.rs) | Shift unsigned inputs and bias negative signed inputs to truncate toward zero. |
| 107 | [Power-of-two remainder](compiler/src/targets/mos6502/backend/arithmetic.rs) | Mask the low bits and correct nonzero negative remainders. |
| 108 | [Widening shifts](compiler/src/targets/mos6502/backend/arithmetic.rs) | Use the source width and required destination bytes to avoid unnecessary extension. |
| 109 | [Constant shifts](compiler/src/targets/mos6502/backend/arithmetic.rs) | Move whole bytes directly and shift only the remaining bit count. |
| 110 | [Compare and branch](compiler/src/targets/mos6502/backend/arithmetic.rs) | Consume comparison flags directly when a branch is the only use. |
| 111 | [Multi-byte comparison](compiler/src/targets/mos6502/backend/arithmetic.rs) | Compare high bytes first and stop at the first mismatch. |
| 112 | [Unsigned distance](compiler/src/targets/mos6502/backend/register_distance.rs) | Subtract once and use borrow to decide whether to negate the difference. |
| 113 | [Paired arithmetic](compiler/src/targets/mos6502/backend/register_pairs.rs) | Keep a pair of input bytes and their results in registers across arithmetic and copy-out. |
| 114 | [In-place rotate](compiler/src/targets/mos6502/backend/rotate.rs) | Use memory rotates on eligible ordinary objects and consume the final carry. |
| 115 | [Transfer selection](compiler/src/targets/mos6502/backend/aggregate_copy.rs) | Use a short indexed loop for disjoint copies of up to eight bytes and a counted copy for larger transfers. |
| 116 | [Pointer-based outlining](compiler/src/targets/mos6502/backend/outline.rs) | Share code that uses complete compiler-owned pointer cells without changing the order of accesses. |
| 117 | [Small copies](compiler/src/targets/mos6502/backend/helpers.rs) | Use a byte-count helper when a larger inline copy would cost more and the count fits. |
| 118 | [Page fills](compiler/src/targets/mos6502/backend/helpers.rs) | Fill complete pages with Y and use X for a partial tail on 6502. Preserve near-pointer wrapping on 65816. |
| 119 | [Helper selection](compiler/src/targets/mos6502/backend/helpers.rs) | Emit only the shared arithmetic routines needed by the selected code. |

</details>

<details>
<summary><strong>120–131 · 65816 native instruction selection</strong></summary>

This stage runs after shared allocation and outlining. Calls, labels and returns retain the expected register widths.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 120 | [Zero stores](compiler/src/targets/w65816/mod.rs) | Use `STZ` when the zero in A and the load’s flags are no longer needed. |
| 121 | [Short unconditional branches](compiler/src/targets/w65816/mod.rs) | Replace an in-range jump with `BRA` after layout. |
| 122 | [Accumulator increments](compiler/src/targets/w65816/mod.rs) | Use `INC A` or `DEC A` for a unit change when the original carry and overflow results are unused. |
| 123 | [Unindexed indirect access](compiler/src/targets/w65816/mod.rs) | Remove a zero Y setup by using the native indirect form. |
| 124 | [Accumulator width selection](compiler/src/targets/w65816/width.rs) | Group profitable word operations inside one `REP` and `SEP` pair. |
| 125 | [Word copies](compiler/src/targets/w65816/width.rs) | Include eligible frame copies in an existing wide interval. |
| 126 | [Word arithmetic](compiler/src/targets/w65816/width.rs) | Replace byte pairs with 16-bit arithmetic and propagate carry between words where required. |
| 127 | [Word logic](compiler/src/targets/w65816/width.rs) | Combine matching pairs of bytewise logical operations into a single word operation. |
| 128 | [Shifted-byte selection](compiler/src/targets/w65816/width.rs) | Use native word shifts and, where profitable, `XBA` to extract a byte. |
| 129 | [Constant scaling](compiler/src/targets/w65816/scale.rs) | Replace a multiply loop for a constant with two set bits by a short word calculation. |
| 130 | [Long addressing](compiler/src/targets/w65816/far.rs) | Use a 24-bit absolute operand when the entire far address is known. |
| 131 | [Far pointer reuse](compiler/src/targets/w65816/far.rs) | Keep a materialized far address across adjacent reads when its backing bytes are intact. |

</details>

<details>
<summary><strong>132–153 · Z80 calls, registers and spills</strong></summary>

Public and address-taken functions retain their external calling convention. The extra native inlining trial requires outlining.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 132 | [Native inlining](compiler/src/targets/z80/backend/inline.rs) | Try private callees from the leaves upward and compare the resulting machine code. |
| 133 | [Argument packing](compiler/src/targets/z80/backend/abi.rs) | Fit eligible byte and word arguments into registers, retaining a memory prefix for oversized tuples. |
| 134 | [Argument loads](compiler/src/targets/z80/backend/arguments.rs) | Feed a run of byte reads directly into the private calling convention. |
| 135 | [Register returns](compiler/src/targets/z80/backend/abi.rs) | Pass eligible scalar results in A, HL or DE and HL. |
| 136 | [Small aggregate returns](compiler/src/targets/z80/backend/abi.rs) | Compare register delivery of eligible aggregates with the memory result convention. |
| 137 | [Tail calls](compiler/src/targets/z80/backend/abi.rs) | Jump to a callee that already returns the representation its caller needs. |
| 138 | [Frame overlay](compiler/src/targets/z80/backend/layout.rs) | Place unrelated frames in the same space while separating live caller and callee storage. |
| 139 | [Aggregate isolation](compiler/src/targets/z80/backend/layout.rs) | Try separating bulk storage from scalar slots to improve register allocation. |
| 140 | [Frame alignment for sharing](compiler/src/targets/z80/backend/share_frames.rs) | Arrange compatible frames so more instructions use identical RAM operands. |
| 141 | [Local value numbering](compiler/src/targets/z80/backend/machine.rs) | Reuse a byte or register pair that already contains the desired value. |
| 142 | [Spill lifetime splitting](compiler/src/targets/z80/backend/webs.rs) | Separate unrelated values that reuse one physical spill location. |
| 143 | [Byte promotion](compiler/src/targets/z80/backend/promote.rs) | Move eligible private bytes to unused registers across control flow. |
| 144 | [Dead word halves](compiler/src/targets/z80/backend/promote.rs) | Drop unused halves of private word spills when no wider access needs them. |
| 145 | [Word promotion](compiler/src/targets/z80/backend/word_promote.rs) | Keep a complete private word in a free BC, DE or HL pair. |
| 146 | [Short spills](compiler/src/targets/z80/backend/local_spills.rs) | Use a free register for a short private lifetime even when other slots must stay in RAM. |
| 147 | [Guarded loop spills](compiler/src/targets/z80/backend/loop_spills.rs) | Split a spill around a guarded record loop so the busy path keeps the value in a register. |
| 148 | [Stack spills](compiler/src/targets/z80/backend/stack_spills.rs) | Use balanced `PUSH` and `POP` for a final single-use spill when the registers and flags allow it. |
| 149 | [Hot pointers](compiler/src/targets/z80/backend/hot_words.rs) | Retain a frequently used private pointer in HL and IX across compatible calls. |
| 150 | [Incoming pointer copies](compiler/src/targets/z80/backend/hot_words.rs) | Exploit register copies that agree at every incoming call. |
| 151 | [Callee register effects](compiler/src/targets/z80/backend/machine.rs) | Retain caller values only in registers untouched on all paths through the selected callee. |
| 152 | [Predicate fusion](compiler/src/targets/z80/backend/predicate.rs) | Fuse a private comparison with the branches that consume its result. |
| 153 | [Mixed-use predicates](compiler/src/targets/z80/backend/predicate.rs) | Fuse a frequent test of a profiled predicate while keeping the callable byte result for other users. |

</details>

<details>
<summary><strong>154–181 · Z80 addresses, memory and loops</strong></summary>

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 154 | [Typed value numbering](compiler/src/c99/cse.rs) | Try reusing equivalent expressions with the same captured values and compare the emitted code. |
| 155 | [Neighboring subscripts](compiler/src/c99/cse/offsets.rs) | Address nearby elements as displacements from a live address. |
| 156 | [Global field reuse](compiler/src/targets/z80/globals.rs) | Retain the captured value of an ordinary field when no intervening access can change it. |
| 157 | [Reload elimination](compiler/src/targets/z80/backend/reloads.rs) | Reuse a load across branches when all incoming paths supply the same byte. |
| 158 | [Partial loads](compiler/src/targets/z80/backend/mod.rs) | Narrow eligible loads when only part of the source is used. |
| 159 | [Dead spill stores](compiler/src/targets/z80/backend/machine.rs) | Remove writes to private slots whose previous contents are never read. |
| 160 | [IX addressing](compiler/src/targets/z80/backend/indexed.rs) | Capture a repeated pointer base in IX and access fields by signed displacement. |
| 161 | [IX reuse](compiler/src/targets/z80/backend/indexed_flow.rs) | Keep an existing base capture across compatible blocks. |
| 162 | [IX window selection](compiler/src/targets/z80/backend/indexed_trials.rs) | Compare smaller groups of field accesses against the cleaned HL and IX alternatives. |
| 163 | [Sequential reads](compiler/src/targets/z80/backend/walk.rs) | Advance HL through nearby byte reads instead of loading the pointer again. |
| 164 | [Scaled address reuse](compiler/src/targets/z80/backend/recompute.rs) | Adjust an available HL to reach a related address instead of repeating the scale and add. |
| 165 | [Page-base folding](compiler/src/targets/z80/backend/compact.rs) | Fold a page-aligned base into extension and doubling of a byte index. |
| 166 | [Fixed displacements](compiler/src/targets/z80/backend/compact.rs) | Fold an address adjustment into a known base when its arithmetic flags are dead. |
| 167 | [Memory updates](compiler/src/targets/z80/backend/update.rs) | Use a direct read-modify-write instruction for a matching byte update. |
| 168 | [Update address reuse](compiler/src/targets/z80/backend/update.rs) | Keep the address live for a subsequent operation on the same storage. |
| 169 | [Store runs](compiler/src/targets/z80/backend/compact.rs) | Step HL through adjacent absolute stores in their original order. |
| 170 | [Paired constant stores](compiler/src/targets/z80/backend/compact.rs) | Use repeated word patterns for adjacent pairs of equal bytes. |
| 171 | [Consecutive transfers](compiler/src/c99/copy.rs) | Combine compatible ordered copies into a forward block transfer using `LDIR` where appropriate. |
| 172 | [Packed decimal updates](compiler/src/c99/copy/packed.rs) | Fuse packing, decimal addition and unpacking for distinct ordinary bytes of one object. |
| 173 | [Constant fills](compiler/src/targets/z80/backend/fill.rs) | Specialize short fills and omit counter conversion for known lengths. |
| 174 | [End-pointer reuse](compiler/src/targets/z80/backend/fill.rs) | Use the HL left by a fill instead of adding the length again. |
| 175 | [Strided transfer loops](compiler/src/targets/z80/backend/reroll.rs) | Walk a recovered stream with one source and one destination pointer. |
| 176 | [Loop rotation](compiler/src/targets/z80/loops/header.rs) | Bypass the initial test when entry is proven and test again on the back edge. |
| 177 | [Pointer strength reduction](compiler/src/targets/z80/loops.rs) | Convert repeated strided indexing into a pointer recurrence. |
| 178 | [Record traversal](compiler/src/targets/z80/backend/stride.rs) | Reuse an existing pointer slot for a proven record walk. |
| 179 | [Countdown conversion](compiler/src/targets/z80/loops.rs) | Use a decrementing loop counter when the original index observations permit it. |
| 180 | [Countdown recovery](compiler/src/targets/z80/backend/countdown.rs) | Recover `DJNZ` from a split guarded scan after instruction selection. |
| 181 | [Block search](compiler/src/targets/z80/backend/block_search.rs) | Use `CPIR` for a bounded search that distinguishes a final-byte match from exhaustion. |

</details>

<details>
<summary><strong>182–207 · Z80 arithmetic and local instruction selection</strong></summary>

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 182 | [Word shifts](compiler/src/targets/z80/backend/mod.rs) | Shift a word in registers instead of repeatedly staging its bytes. |
| 183 | [Shifted high byte](compiler/src/targets/z80/backend/mod.rs) | Select the high byte directly where a constant shift exposes it. |
| 184 | [Variable shifts](compiler/src/targets/z80/backend/mod.rs) | Keep eligible values and variable shift counts in registers. |
| 185 | [Constant products](compiler/src/targets/z80/backend/mod.rs) | Replace suitable constant multiplies with shifts and additions. |
| 186 | [Register rotates](compiler/src/targets/z80/backend/rotate.rs) | Rotate eligible values in registers and reuse the outgoing carry. |
| 187 | [Bit insertion](compiler/src/targets/z80/backend/shift_in.rs) | Replace a left shift followed by inserting a comparison bit with a rotate through carry. |
| 188 | [Range tests](compiler/src/targets/z80/backend/compact.rs) | Replace two unsigned bounds branches to the same destination with a subtract and one comparison. |
| 189 | [Absolute difference](compiler/src/targets/z80/backend/compact.rs) | Select a shorter sequence for a compare, conditional swap and subtraction. |
| 190 | [Register exchange](compiler/src/targets/z80/backend/compact.rs) | Use `EX DE,HL` instead of copying both bytes when the old source is dead. |
| 191 | [Single-byte loads](compiler/src/targets/z80/backend/compact.rs) | Load just the required byte of a private word whose other half is unused. |
| 192 | [Accumulator bypass](compiler/src/targets/z80/backend/compact.rs) | Transfer directly between a byte register and indexed memory when A is unnecessary. |
| 193 | [Load retargeting](compiler/src/targets/z80/backend/compact.rs) | Load into the eventual consumer’s register without moving the original read. |
| 194 | [Dead half initialization](compiler/src/targets/z80/backend/compact.rs) | Remove a zero assignment to a pair half that is immediately overwritten. |
| 195 | [Memory operands](compiler/src/targets/z80/backend/compact.rs) | Let the ALU read through HL instead of staging an operand in another register. |
| 196 | [Operand shuffles](compiler/src/targets/z80/backend/compact.rs) | Reorder eligible commutative operations and comparisons to remove register moves. |
| 197 | [Indirect pair access](compiler/src/targets/z80/backend/compact.rs) | Read or write through BC or DE instead of copying the pointer through HL. |
| 198 | [Register updates](compiler/src/targets/z80/backend/immediates.rs) | Increment or decrement the original register directly when the result and flags permit it. |
| 199 | [Word stores](compiler/src/targets/z80/backend/immediates.rs) | Use one absolute word store for adjacent low-byte then high-byte writes. |
| 200 | [Post-increment tests](compiler/src/targets/z80/backend/compact.rs) | Keep the original value and zero-test behavior while shortening a memory increment or decrement. |
| 201 | [Conditional constants](compiler/src/targets/z80/backend/compact.rs) | Use the carry or short conditional paths to select between byte constants. |
| 202 | [Endpoint comparisons](compiler/src/targets/z80/backend/compact.rs) | Use an increment or decrement for eligible comparisons against 255 or 1. |
| 203 | [End-bit tests](compiler/src/targets/z80/backend/compact.rs) | Rotate the end bit into carry and branch on that flag. |
| 204 | [Stack shuffles](compiler/src/targets/z80/backend/compact.rs) | Remove unnecessary pair transfers around a stack spill. |
| 205 | [Sequential equality tests](compiler/src/targets/z80/backend/flags.rs) | Replace consecutive comparisons against 1, 2 and up with decrements when A and the affected flags are dead on exit. |
| 206 | [Packed decimal addition](compiler/src/targets/z80/backend/mod.rs) | Use `ADD` or `ADC` followed by `DAA` for packed decimal intrinsics. |
| 207 | [Flag reuse](compiler/src/targets/z80/backend/flags.rs) | Branch on flags already describing A instead of repeating its zero test. |

</details>

<details>
<summary><strong>208–223 · Z80 control flow and ROM layout</strong></summary>

The final branch pass can retain a longer jump in hot code when it is faster. Restart vectors require explicit free slots in a compatible ROM map.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 208 | [Switch selection](compiler/src/targets/z80/backend/switch.rs) | Compare dense dispatch with linear tests including the cost of the table. |
| 209 | [Byte dispatch offsets](compiler/src/targets/z80/backend/relative_table.rs) | Encode nearby switch destinations as one-byte offsets. |
| 210 | [Conditional assignments](compiler/src/targets/z80/backend/select.rs) | Prepare a register value before a branch and overwrite it only on the other path. |
| 211 | [Common loads](compiler/src/targets/z80/backend/hoist.rs) | Move the identical load at the start of both branch arms ahead of the branch. |
| 212 | [Common tails at joins](compiler/src/targets/z80/backend/joins.rs) | Emit an identical suffix once at the common successor. |
| 213 | [Conditional returns](compiler/src/targets/z80/backend/compact.rs) | Use a conditional return when the other path can discard the prepared result. |
| 214 | [Jump threading](compiler/src/targets/z80/backend/thread_jumps.rs) | Bypass blocks whose only action is another private jump. |
| 215 | [Conditional calls](compiler/src/targets/z80/backend/finish.rs) | Replace a branch around a single call or tail jump with the corresponding conditional instruction. |
| 216 | [Trampoline removal](compiler/src/targets/z80/backend/finish.rs) | Bypass extracted helpers reduced to a single jump when their addresses have no other use. |
| 217 | [Branch shortening](compiler/src/targets/z80/backend/finish.rs) | Choose a short relative jump after the final distance is known. |
| 218 | [Fallthrough layout](compiler/src/targets/z80/backend/placement.rs) | Place a tail callee next to its caller to remove a jump. |
| 219 | [Routine clustering](compiler/src/targets/z80/backend/placement.rs) | Group nearby routines to enable additional short transfers. |
| 220 | [Suffix sharing](compiler/src/targets/z80/backend/suffix.rs) | Jump or call into an existing matching routine ending. |
| 221 | [Shared rotates](compiler/src/targets/z80/backend/rotate_shared.rs) | Compare repeated cold 32-bit rotates with a single shared routine. |
| 222 | [Restart vectors](compiler/src/targets/z80/backend/rom.rs) | With linker-supplied free slots, replace eligible three-byte calls with one-byte `RST` instructions. |
| 223 | [Vector leaf placement](compiler/src/targets/z80/backend/rom.rs) | Fit a short leaf directly into an available restart slot to avoid a second jump. |

</details>

<details>
<summary><strong>224–241 · Standalone 6502 kernel optimizer</strong></summary>

The default 6502 kernel path has its own control-flow and scalar optimizers. These entries describe that path separately from `--whole-program`.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 224 | [Entry-point pruning](compiler/src/pipeline.rs) | Keep only reachable helpers and referenced arrays in the kernel build. |
| 225 | [Call expansion](compiler/src/pipeline.rs) | Inline reachable helper bodies under the kernel compiler’s expansion limits. |
| 226 | [Constant propagation](compiler/src/pipeline.rs) | Propagate known scalar results through the control-flow graph. |
| 227 | [Table folding](compiler/src/pipeline.rs) | Read an immutable table at compile time when the index is known. |
| 228 | [Branch folding](compiler/src/pipeline.rs) | Remove the untaken path of a constant condition. |
| 229 | [Local forwarding](compiler/src/pipeline.rs) | Use a known local value directly instead of loading its slot. |
| 230 | [Identity conversions](compiler/src/pipeline.rs) | Remove casts that preserve the representation and value. |
| 231 | [Dead locals and values](compiler/src/pipeline.rs) | Eliminate unused scalar calculations and unnecessary local stores. |
| 232 | [Block merging](compiler/src/pipeline.rs) | Join adjacent blocks linked by a single unconditional edge when safe. |
| 233 | [Empty jump bypass](compiler/src/pipeline.rs) | Retarget an edge past an empty jump block. |
| 234 | [Straight-line lowering](compiler/src/pipeline.rs) | Flatten eligible control flow to expose pure scalar instruction plans. |
| 235 | [Literal output](compiler/src/pipeline.rs) | Expand supported literal formats and precompute constant output bytes. |
| 236 | [Common expressions](compiler/src/opt.rs) | Evaluate identical typed scalar expressions once. |
| 237 | [Low-byte arithmetic](compiler/src/opt.rs) | Keep arithmetic in one byte where the high result is never used. |
| 238 | [Range narrowing](compiler/src/opt/ranges.rs) | Use the proven bounds of word expressions to select byte calculations. |
| 239 | [Byte comparisons](compiler/src/opt/comparisons.rs) | Compare byte-valued operands without constructing their zero high bytes. |
| 240 | [Loop-invariant code motion](compiler/src/opt/loops.rs) | Move eligible computations out of natural loops when evaluating them early is safe. |
| 241 | [Induction strength reduction](compiler/src/opt/induction.rs) | Advance a scaled unsigned word by a constant step while preserving 16-bit wraparound. |

</details>

<details>
<summary><strong>242–265 · Standalone 6502 instruction selection and search</strong></summary>

The final two searches require `--search size` or `--search speed`. The compiler keeps the original candidate in the comparison.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 242 | [Scratch recycling](compiler/src/targets/mos6502/kernel/mod.rs) | Reuse temporary bytes after their last use. |
| 243 | [Carry-preserving average](compiler/src/targets/mos6502/kernel/mod.rs) | Feed the ninth bit of a byte sum back through a rotate. |
| 244 | [Scratch allocation](compiler/src/targets/mos6502/kernel/control_flow.rs) | Place simultaneously live values in distinct slots and reuse the remaining space. |
| 245 | [Local snapshots](compiler/src/targets/mos6502/kernel/control_flow/aliases.rs) | Reuse a local’s fixed slot when no live snapshot crosses a write to that local. |
| 246 | [Expression selection](compiler/src/targets/mos6502/kernel/control_flow/expressions.rs) | Apply a scalar instruction plan at the original position of an eligible control-flow expression. |
| 247 | [Counter updates](compiler/src/targets/mos6502/kernel/control_flow/loops.rs) | Recognize direct native updates and tests of the loop variable. |
| 248 | [Direct memory access](compiler/src/targets/mos6502/kernel/control_flow.rs) | Select absolute operands for fixed addresses and indirect operands for dynamic addresses. |
| 249 | [Direct array indexing](compiler/src/targets/mos6502/kernel/control_flow.rs) | Use an indexed operand instead of computing a full pointer when the offset fits. |
| 250 | [Branching return expressions](compiler/src/targets/mos6502/kernel/branching.rs) | Choose register plans across the arms of a pure acyclic byte-returning function. |
| 251 | [Counted copies](compiler/src/targets/mos6502/kernel/counted.rs) | Choose an indexed loop for a proven counted byte copy. |
| 252 | [Counted fills](compiler/src/targets/mos6502/kernel/counted.rs) | Load an invariant fill byte once and reuse it across the stores. |
| 253 | [Index sums](compiler/src/targets/mos6502/kernel/counted.rs) | Use registers to accumulate a sequence of loop indices. |
| 254 | [Array sums](compiler/src/targets/mos6502/kernel/counted.rs) | Accumulate indexed bytes with a register plan for the running sum. |
| 255 | [Invariant sums](compiler/src/targets/mos6502/kernel/counted.rs) | Compare register, hardware-stack and zero-page plans for repeated word addition. |
| 256 | [Accumulator plans](compiler/src/targets/mos6502/kernel/selection.rs) | Compare evaluation orders and temporary storage for a scalar expression tree. |
| 257 | [Byte coefficient search](compiler/src/targets/mos6502/kernel/selection.rs) | Search for short addition and shift sequences for a constant byte multiplier. |
| 258 | [Constant word products](compiler/src/targets/mos6502/kernel/selection/word_multiply.rs) | Select bounded shift and add sequences modulo 65,536. |
| 259 | [Variable word products](compiler/src/targets/mos6502/kernel/selection/word_product.rs) | Keep the low accumulator in A during the multiplication loop. |
| 260 | [Word shifts](compiler/src/targets/mos6502/kernel/selection/word_shift.rs) | Keep one half in A and the other in one scratch byte. |
| 261 | [Scratch reload elimination](compiler/src/targets/mos6502/machine/mod.rs) | Remove a private reload after a store when A is unchanged and N and Z are dead. |
| 262 | [Immediate load reuse](compiler/src/targets/mos6502/machine/mod.rs) | Reuse a known register value or step a nearby index constant. |
| 263 | [Carry dataflow](compiler/src/targets/mos6502/machine/carry.rs) | Omit `CLC` or `SEC` when all paths already supply the required carry. |
| 264 | [Schedule search](compiler/src/targets/mos6502/search.rs) | Try legal instruction schedules for pure scalar functions with an explicit search budget. |
| 265 | [Operand search](compiler/src/targets/mos6502/search.rs) | Try swapped commutative operands and retain the best measured size or speed ranking. |

</details>

<details>
<summary><strong>266–359 · Predicates, arrays, native calls and bit operations</strong></summary>

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 266 | [Boolean results](compiler/src/c99/frontend/lower.rs) | Reuse the result of a comparison or logical operator in `condition ? 1 : 0`, preserving the type of the conditional expression. |
| 267 | [Bounded indexed writes](compiler/src/c99/range.rs) | Keep facts about unrelated memory when every possible destination lies inside one object. Invalidate the full range of bytes the store could change. |
| 268 | [Index bounds across calls](compiler/src/targets/mos6502/backend/global_writes.rs) | On 6502 and 65816, retain bounds on unescaped local indices across each call whose transitive writes stay inside their objects. A call with unknown effects still invalidates the bounds on every path through it. |
| 269 | [Constant array offsets](compiler/src/targets/mos6502/backend/addressing/scaled.rs) | On 6502 and 65816, fold the fixed part of a subscript into the address of each field. Keep the original arithmetic when a sum or conversion could wrap or another use needs the sum. |
| 270 | [Indexed arithmetic and comparisons](compiler/src/targets/mos6502/backend/arithmetic.rs) | On 6502 and 65816, use a bounded array element directly as an arithmetic, bitwise or comparison operand when its only use immediately follows the read. |
| 271 | [Competing array indices](compiler/src/targets/mos6502/backend/register_promotion.rs) | Keep a loop index in X when Y is busy. Rewrite each eligible indexed access and reserve X through its last use. Keep the original register when a pointer, branch or live result requires it. |
| 272 | [Index increments and decrements](compiler/src/targets/mos6502/backend/register_transfers.rs) | On 6502 and 65816, replace a trip through the accumulator with INX, DEX, INY or DEY when carry and overflow are dead. Restore the byte in A if a later instruction needs it. |
| 273 | [Index bounds across input reads](compiler/src/c99/range.rs) | On 6502 and 65816, keep bounds on private local indices while polling a declared volatile input. Preserve every read, discard global memory facts and fall back to a full barrier for unknown addresses. |
| 274 | [Private byte helper inlining](compiler/src/targets/mos6502/backend/inline.rs) | On 6502 and 65816, try expanding single-use helpers with branches and early returns. Recheck memory bounds, register allocation and frame placement. Keep the trial only if code and ROM both shrink without introducing a frame spill. |
| 275 | [Conditional byte updates](compiler/src/targets/mos6502/backend/register_guards.rs) | Keep a saved byte in A through a flag test on 6502 and 65816. Test a second input in a free index register, or use the sign flag and form a two’s complement directly when the original byte would be reloaded. |
| 276 | [Descending index loops](compiler/src/targets/mos6502/backend/register_countdown.rs) | On 6502 and 65816, let DEX or DEY test for the end of a loop with 1 to 128 entries. Check every path for index changes and restore any live result or flags at the exit. |
| 277 | [Bounds on packed fields](compiler/src/c99/range.rs) | Combine numeric ranges with known bits for AND, OR and XOR of nonnegative values. Prove that masked or packed indices fit even when the array length is not a power of two. |
| 278 | [Computed row pointers](compiler/src/targets/mos6502/backend/global_writes.rs) | On 6502 and 65816, index a computed pointer directly with Y when the whole access fits the object and the byte index. Keep both the pointer and subscript live until the last use. |
| 279 | [Carry insertion](compiler/src/targets/mos6502/backend/register_pairs.rs) | On 6502 and 65816, rotate a comparison bit straight into a shifted byte when OR or XOR would insert it. Check that the temporary holding the bit is dead on every exit. |
| 280 | [Single-bit shifts in place](compiler/src/targets/mos6502/backend/byte_update.rs) | Shift ordinary 8, 16 and 32-bit objects in place and propagate carry between bytes. Keep volatile reads and writes separate, and preserve sign extension on signed right shifts. |
| 281 | [Private memory shifts](compiler/src/targets/mos6502/backend/register_transfers.rs) | After register allocation, fold a load, accumulator shift or rotate, and store into one memory instruction when the byte is private and A is dead. Preserve carry, sign and zero flags. |
| 282 | [Row bounds inside nested loops](compiler/src/c99/copy/induction.rs) | Keep the bounds of a private pointer across inner loop iterations when a single assignment reaches every read and no other write or call can change it. |
| 283 | [Word-scaled row addresses](compiler/src/c99/stride.rs) | Replace a repeated multiply or left shift of a widened byte counter with a pointer step. Allow inner loops between the address calculation and the outer update while checking every entry and back edge. |
| 284 | [Combining walks with inlining](compiler/src/targets/mos6502/backend/stride.rs) | On 6502 and 65816, keep profitable pointer walks in functions that inlining left untouched. Recheck the resulting code size, ROM placement and call frames together. |
| 285 | [Bounded comparisons](compiler/src/targets/mos6502/backend/predicates.rs) | On 6502 and 65816, extract a single bit when a range proves it determines the result. For example, `x == 2` needs only a right shift when `x` is between zero and two. |
| 286 | [Boolean results](compiler/src/targets/mos6502/backend/predicates.rs) | Use the zero already in the accumulator after comparing equal bytes with XOR or testing a zero value. Load one only on the nonzero path and invert the bit when necessary. |
| 287 | [Inlining hot byte helpers](compiler/src/targets/mos6502/backend/inline.rs) | On 6502 and 65816, try inlining repeated calls to a small conditional helper when the profile marks both caller and callee as hot. Keep cold calls intact and check ROM growth and zero-page placement. |
| 288 | [Local bounds across calls](compiler/src/c99/range.rs) | Preserve bounds on private local variables when the compiler can bound the writes of a helper and every function it calls. Use those facts for arithmetic narrowing and proof obligations. Invalidate global facts on every call. |
| 289 | [Tests with selected constants](compiler/src/c99/selected_tests.rs) | Turn a comparison or bit test with a choice of two byte constants into two immediate tests. Evaluate the input once and preserve the original control flow on both exits. |
| 290 | [Guarded index steps](compiler/src/targets/mos6502/backend/register_transfers.rs) | On 6502 and 65816, keep a zero test that reads X or Y and update the index directly on its fallthrough path. Check for other entries, decimal mode and live flags first. |
| 291 | [Stable indices in descending loops](compiler/src/targets/mos6502/backend/register_countdown.rs) | Load a private byte into the second index register once before a scan. Verify that the load always runs, its flags are dead and every write in the loop leaves the byte unchanged. |
| 292 | [Pointer ranges at joins](compiler/src/c99/range.rs) | When branches select different offsets into the same object, retain the range spanning both. Check the full width of each access and drop the range if it keeps growing around a loop. |
| 293 | [Indexed stores after a choice](compiler/src/targets/mos6502/backend/addressing.rs) | Keep an array index available while a forward branch chooses the value to store. Check every incoming edge and reject calls, side effects and paths that could bypass the index calculation. |
| 294 | [Wide constant displacements](compiler/src/targets/mos6502/backend/addressing/scaled.rs) | On 6502 and 65816, fold the constant part of a word subscript into the address when the remaining index fits in a byte. Prove that the sum cannot wrap and that the access stays inside the object. |
| 295 | [Register cleanup after calls](compiler/src/targets/mos6502/backend/call_preservation.rs) | Recheck transfers and dead instructions after allocating registers with the selected callees’ actual clobbers. Recompute liveness after each edit and preserve all state observed at a trap. |
| 296 | [Descending loops with a memory counter](compiler/src/targets/mos6502/backend/register_countdown.rs) | On 6502 and 65816, use DEC and a sign test when a private counter starts in 1 through 128 and the exit returns immediately. Verify every write and call, and preserve all live flags and register values. |
| 297 | [Bounded indirect reads across calls](compiler/src/targets/mos6502/backend/global_writes.rs) | On 6502 and 65816, keep a caller’s private bytes in registers when a callee reads a global through a scratch pointer. Require proof that every caller supplies enough space for every access. |
| 298 | [Reuse signs and zero tests across stores](compiler/src/targets/mos6502/backend/register_liveness.rs) | On 6502 and 65816, track the registers described by the negative and zero flags through stores. Reuse the flags for branches when every other observable result is preserved. Require binary mode for addition and subtraction. |
| 299 | [Shared array indices](compiler/src/targets/mos6502/backend/register_transfers.rs) | Use X directly for consecutive array accesses that would copy X into Y. Require a single path, stable registers and equivalent addressing for every read and write. Preserve their order. |
| 300 | [Updates copied to both indices](compiler/src/targets/mos6502/backend/register_transfers.rs) | Use one increment or decrement when both index registers receive the updated byte. Preserve the accumulator when needed and check carry, overflow and decimal mode. |
| 301 | [Move descending tests to the loop end](compiler/src/targets/mos6502/backend/register_countdown.rs) | When a register countdown has a known positive length and a single backedge, load the first index directly. Use DEX or DEY followed by BPL for subsequent trips. Verify branch range and preserve the final index and flags if needed. |
| 302 | [Split word subscripts across a pointer and Y](compiler/src/targets/mos6502/backend/addressing.rs) | For a proven single-byte access to an ordinary object outside zero page, adjust the pointer’s high byte and let the processor add the low subscript in Y. Keep full pointer arithmetic for volatile, unbounded and multi-byte accesses. |
| 303 | [In-place updates with a following test](compiler/src/targets/mos6502/backend/byte_update.rs) | Use the zero flag from a byte update for an immediate branch. After a wider update, read just the low byte if a truncating cast is the only other use. Require ordinary local storage for both cases. |
| 304 | [Compute the address before the stored byte](compiler/src/targets/mos6502/backend/arithmetic.rs) | Prepare a bounded indirect destination before the final byte operation so the accumulator holds the result through the store. Verify that neither operand can alias the scratch pointer. |
| 305 | [Round a widened byte with carry](compiler/src/c99/extract.rs) | Recognize a half-unit bias followed by a right shift of one to eight places and a byte conversion. The MOS targets use the last discarded bit to round. Z80 keeps the carry from the sum. Require a wide addition and retain all volatile reads. |
| 306 | [Zero-extended operands in bitwise expressions](compiler/src/targets/mos6502/backend/addressing.rs) | Keep the source byte live until its only word AND, OR or XOR. Supply the high zero directly. Require an unsigned input with a stable value and preserve captures across calls, writes, volatile reads and control flow. |
| 307 | [Clamp an unsigned difference to zero](compiler/src/targets/mos6502/backend/register_distance.rs) | Use the borrow from a byte subtraction to select zero or the result. Accept either branch order and both ways to compare against an immediate threshold. Require binary mode, ordinary reads, one destination, and dead carry and overflow at the join. |
| 308 | [Shift once before a conditional adjustment](compiler/src/targets/mos6502/backend/shift_branch.rs) | On 6502 and 65816, branch on the outgoing carry when both arms shift the same private byte and one adjusts the result. |
| 309 | [Consume the shifted bit directly](compiler/src/targets/mos6502/backend/shift_branch.rs) | Use carry instead of saving a bit in X or Y and retesting it. Move independent private shifts first when their order is immaterial. |
| 310 | [Inline a single byte product](compiler/src/targets/z80/backend/mod.rs) | Emit the Z80 byte multiply loop in place when there is only one product site. Multiple sites can share the helper. |
| 311 | [Indexed short copies within a page](compiler/src/targets/mos6502/backend/helpers.rs) | For short NMOS 6502 copies through pointers, use Y when both spans stay on their starting pages. Keep the forward pointer loop for page crossings. With `--outline`, include the indexed path only for a hot caller. |
| 312 | [Step a private counter in memory](compiler/src/targets/mos6502/backend/register_transfers.rs) | Select INC or DEC for binary updates of a private MOS byte when A, carry and overflow are dead. |
| 313 | [Strided loop bounds](compiler/src/c99/range.rs) | Track the spacing between possible values through joins, arithmetic and loop widening. A loop that starts at zero, adds five and stops before 255 can safely address field four at index 250. |
| 314 | [Keep a descending index on paths that repeat](compiler/src/targets/mos6502/backend/register_countdown.rs) | For 6502 and 65816, trace every edge back to the guard. A call on an exit path may overwrite the index. Successful iterations still publish its current value in the private slot. |
| 315 | [Bitwise identities in the accumulator](compiler/src/targets/mos6502/backend/peephole.rs) | When widening leaves zero in A for OR or XOR, or all ones for AND, load the other operand directly on 6502 and 65816. Preserve the memory read and all status flags. |
| 316 | [Index a complete bounded record](compiler/src/targets/mos6502/backend/aggregate_copy.rs) | When both objects are ordinary, in bounds and disjoint, copy 5 through 256 bytes directly with Y on 6502 and 65816. A full page ends on index wrap. |
| 317 | [Keep bounds across identical casts](compiler/src/c99/range.rs) | Treat a numeric cast to the same type as a copy, so a guard can constrain an earlier snapshot. Keep boolean conversions separate. |
| 318 | [Infer scalar return bounds](compiler/src/c99/range.rs) | Join all reachable returns after loops converge. Use the result in callers for arithmetic, branches and proofs while preserving the call and its memory effects. |
| 319 | [Preserve truth through conversions](compiler/src/c99/opt.rs) | Branch directly on a boolean conversion’s input or on a predicate narrowed to a byte. Keep the converted value for numeric uses and retain truncations that can discard nonzero bits. |
| 320 | [Thread repeated byte tests](compiler/src/c99/local_tests.rs) | When every path into a test just assigned the same byte, reuse an existing decision and test the other stored values directly. Check every incoming edge, keep volatile reads and leave store removal to alias analysis. |
| 321 | [Share packed-decimal setup](compiler/src/targets/mos6502/backend/helpers.rs) | Pass packed bytes in A and X. Let the low byte and increments enter the same arithmetic routine at different points, while preserving the carry chain and the adjustment for malformed digits. |
| 322 | [Account for shared entry points](compiler/src/targets/mos6502/backend/outline.rs) | Treat a balanced fallthrough into an adjacent routine like a tail jump when bounding hardware stack use. Reject gaps, unbalanced pushes and cycles. |
| 323 | [Infer register use inside packed addition](compiler/src/targets/mos6502/backend/call_preservation.rs) | Analyze the emitted routine from each entry point and check the entire body for register writes and frame accesses. Keep a live index in Y only when those checks permit it. |
| 324 | [Price the zero-page layout](compiler/src/targets/mos6502/backend/selection.rs) | Count the actual globals and frame aliases that fit in zero page when choosing a flat MOS layout. Charge full width for spilled storage and instructions without a short indexed form. |
| 325 | [Compare remaining hot calls](compiler/src/targets/mos6502/backend/inline.rs) | On 6502 and 65816, count calls between profiled hot functions after inlining. Allow three bytes per eliminated call, weighted by loop use. Check both code and aligned ROM size. |
| 326 | [Load the opposite index](compiler/src/targets/mos6502/backend/register_transfers.rs) | Use `LDX table,Y` or `LDY table,X` for a bounded array read followed by a transfer when A is dead. Preserve the index, the access order and the flags from the loaded byte. |
| 327 | [Cancel matched address offsets](compiler/src/targets/mos6502/backend/addressing.rs) | Replace `base + (address - base)` with the word address when the symbols and displacements cancel and the intermediate has a single run-time use. Keep the original bounds facts and stop at checked contracts, effects and control-flow edges. |
| 328 | [Dereference placed global pointers](compiler/src/targets/mos6502/backend/mod.rs) | On the 6502 and 65816, use `(pointer),Y` for byte accesses through a stable word in the flat linker’s zero page. Require actual space for both bytes. Keep a snapshot when a wider store could change its own pointer. |
| 329 | [Branch through a conditional test](compiler/src/c99/frontend/lower.rs) | When both arms of `?:` are predicates used as a condition, branch directly from the selected arm. Preserve short-circuit evaluation and avoid a temporary integer at the join. |
| 330 | [Retain global bytes across branches](compiler/src/targets/mos6502/backend/register_globals.rs) | Reuse A at a join only when every incoming path agrees on the same ordinary byte. For indexed accesses, require proven bounds and the same index register with no intervening change. |
| 331 | [Reuse a callee’s result flags](compiler/src/targets/mos6502/backend/call_preservation.rs) | Branch directly on a private byte result when every return path leaves N and Z describing A. Preserve those flags through final 65816 instruction selection. |
| 332 | [Remove redundant flag refreshes](compiler/src/targets/mos6502/backend/register_dead.rs) | Drop an identity mask or a transfer to an unused register when retained instructions already set N and Z for the source byte. Keep the operation when a flag or the destination is still needed. |
| 333 | [Direct byte operands](compiler/src/targets/mos6502/backend/arithmetic.rs) | Use a single memory operand for an adjacent byte calculation or branch comparison when the other input is a captured frame byte. Preserve the count and order of volatile reads. |
| 334 | [Select operands before promotion](compiler/src/targets/mos6502/backend/register_select.rs) | On 6502 and 65816, retain private byte identities across disjoint stores and commute an operation before deciding which locals fit in X and Y. |
| 335 | [Choose X for zero-page arrays](compiler/src/targets/mos6502/backend/register_indices.rs) | On 6502 and 65816, exchange X and Y across a loop or branch join when the whole live range permits it. Price the placed instructions before extending caller values across calls. |
| 336 | [Private word and long argument bounds](compiler/src/c99/range.rs) | On 6502 and 65816, combine unsigned argument bounds from every caller, including values passed through private functions. A public entry or an unknown input restores the full range. |
| 337 | [Branch on unsigned wrap](compiler/src/targets/mos6502/backend/wrap.rs) | On 6502 and 65816, reuse carry for an unsigned sum below either input or a difference above its minuend. Allow packed decimal sums only with a proven bound on the other addend. Require unchanged inputs and preserved carry. |
| 338 | [Carry on conditional paths](compiler/src/targets/mos6502/backend/register_forward.rs) | On 6502 and 65816, propagate the distinct carry values on the taken and fallthrough paths of `BCC` and `BCS`. Drop redundant `CLC` or `SEC` only after selecting index and memory steps. |
| 339 | [Direct zero tests](compiler/src/c99/opt.rs) | Branch directly on the input of an adjacent zero comparison or logical negation. Preserve numeric uses and recognize both forms in countdown and rotate proofs. |
| 340 | [Flags from object updates](compiler/src/targets/mos6502/backend/byte_update.rs) | On 6502 and 65816, use the zero flag from an ordinary byte update when its result controls the next branch. Keep volatile and postfix operations distinct. |
| 341 | [Byte switch recognition](compiler/src/c99/switch_plan.rs) | On all three targets, recognize zero cases in any position and single-use promotions of the same captured selector. Check every incoming branch before replacing the chain. |
| 342 | [Switch cost after calls](compiler/src/targets/mos6502/backend/call_preservation.rs) | On 6502 and 65816, compare a jump table and its linear chain again after register allocation across calls. Propagate the selected function’s register and flag guarantees. |
| 343 | [Automatic zero-page placement](compiler/src/targets/mos6502/backend/auto_page.rs) | For 6502 and 65816 flat links, `--auto-zp` uses the cost of emitted operands to fit whole globals into spare space. Preserve explicit placements and frame capacity, then recompile to check the image cost. |
| 344 | [Shared conditional exits](compiler/src/targets/mos6502/backend/finish.rs) | On 6502 and 65816, branch directly to a nearby identical sequence ending in a return or a direct jump. Check the relative range and retain any entry used by other branches or tables. |
| 345 | [Register copies across branches](compiler/src/targets/mos6502/backend/register_indices.rs) | On 6502 and 65816, keep a byte in A or reuse an index already in X through branches and loops. Check every incoming definition, register use and live flag before removing a transfer. |
| 346 | [Branch distances after placement](compiler/src/targets/mos6502/backend/finish.rs) | On 6502 and 65816, use the actual width of each placed direct-page operand to shorten branches. Recheck jumps after sharing exits and arranging routines. |
| 347 | [Infer repeated calls in loops](compiler/src/targets/mos6502/backend/inline.rs) | Without a profile, try expanding a small private byte helper used at several sites when a loop calls it. On 6502 and 65816 keep the trial only if both code and linked size shrink without introducing a frame spill. |
| 348 | [Calls reached through loops](compiler/src/targets/call_weights.rs) | When weighing code sharing on 6502, 65816 and Z80, follow calls and tail jumps from loops into helpers. Charge the loop premium once, even across nested loops and cycles. |
| 349 | [Keep a search key in the accumulator](compiler/src/targets/mos6502/backend/register_countdown.rs) | In descending 6502 and 65816 searches, retry an equality test with the key still in A. Reload after other paths. Require ordinary loads, a stable key address and proof that swapping operands preserves every live result and flag. |
| 350 | [Keep a page pointer across iterations](compiler/src/targets/mos6502/backend/register_pages.rs) | On 6502 and 65816, form a bounded array's base pointer once and increment its high byte on the same edge as the word index. Require an exclusive scratch pair and check every path back to the header. This trades up to three code bytes for less work per element. |
| 351 | [Use a shifted bit for selection](compiler/src/targets/mos6502/backend/shift_branch.rs) | When a 6502 or 65816 loop tests an end bit and then shifts the byte, branch on the carry from that shift. Preserve the selected value and check any intervening store, including both bytes of an indirect pointer. |
| 352 | [Adjust both decimal digits from one sum](compiler/src/targets/mos6502/backend/helpers.rs) | On 6502 and 65816, keep the original sum in X and save carry once. Share the low-digit test between half carry and digits above nine, then apply the upper correction using the saved carry. |
| 353 | [Avoid taken branch page crossings](compiler/src/targets/mos6502/backend/finish/placement.rs) | The NMOS 6502 flat linker aligns code to a page. Swap independent neighboring groups of routines to remove branch penalties without padding. Keep shared exits together and reject any swap that introduces a crossing on another path. |
| 354 | [Keep byte identities past a guard](compiler/src/targets/mos6502/backend/register_select.rs) | On 6502 and 65816, keep track of the byte in A along the fallthrough of a conditional branch. Commute a later operation when that removes a reload. Stop at other incoming edges. |
| 355 | [Use a free index for an intervening copy](compiler/src/targets/mos6502/backend/register_indices.rs) | On 6502 and 65816, keep a saved value in A and use the freed X or Y for a direct load and store. Preserve memory order and reject the change if the copy needs A afterward. |
| 356 | [Track argument copies on return](compiler/src/targets/mos6502/backend/register_forward.rs) | Check every normal return of a 6502 or 65816 callee for a copy of its input byte in X or Y. Reuse private frame values across a call only when the callee cannot access the caller’s frame. |
| 357 | [Recover a counter after a call](compiler/src/targets/mos6502/backend/register_countdown.rs) | On 6502 and 65816, keep a descending counter in X or Y when every path back to the loop preserves or restores it. Recheck whether any instruction still reads the frame copy. |
| 358 | [Clear consecutive bytes](compiler/src/targets/w65816/mod.rs) | On 65816, replace a zero load and consecutive stores with STZ, including stores indexed by X. Keep the original order and count. Require A and its N and Z flags to be dead after the last store. |
| 359 | [Price hot calls inside loops](compiler/src/targets/mos6502/backend/inline.rs) | On 6502 and 65816, allow six bytes for a hot call inside a loop, including nested loops. A call to the same function outside the loop keeps the three-byte budget. Unprofiled builds still require a size reduction. |

</details>

### Measuring a change

Start with the same C, target, entry points and linker layout. Compare
`-O1` with `-O0` to see the overall effect. To isolate one choice, keep
`-O1` and change one [compiler option](compiler/src/main.rs). For example,
`--no-register-allocation` works across the native targets.
Use `--no-zp-frames` for linked 6502 and 65816 builds or
`--no-indexed-trials` for the Z80 IX comparison.

Use `--link --stats` to measure the image, then replay the same input on
both builds. Check output, peak time, stack and RAM as well as mean time.
A change in layout can alter page crossings and branch costs elsewhere.

### How close is cc8b to handwritten assembly?

In the 6502 kernel tests, cc8b matched all
[14 arithmetic routines](docs/internals/BENCHMARKS.md#current-results)
and [six memory routines](compiler/tests/memory_reference.rs) in code size
and measured cycle range. Other tests show why it pays to check both.

| 6502 operation | cc8b bytes / cycles | Handwritten bytes / cycles |
| --- | ---: | ---: |
| [Sum the indices of a counted loop](compiler/tests/loops.rs) | 29 / 24–5,503 | 34 / 28–6,656 |
| [Copy up to 255 bytes](compiler/tests/fixtures/loops_handwritten_6502.s) | 22 / 19–4,527 | 22 / 19–4,352 |
| [Multiply two bytes into a word](docs/internals/BENCHMARKS.md#exact-byte-by-byte-products) | 32 / 152–192 | 30 / 155–195 |
| [Sum two bytes through a pointer](compiler/tests/pointer_reuse.rs) | 54 / 80–82 | 30 / 48–50 |

The first two rows use the kernel compiler. The last two use
`--whole-program`. The copy timings include page crossings in the linked
image. The handwritten table starts on a page boundary. In the pointer
example, `(uint16_t)p[4] + p[6]`, hand code saves 24 bytes and 32 cycles.
See the [Z80 ROM comparison](#z80-rom-comparison) for complete programs.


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

### Z80 ROM comparison

Two C ports fit the original **16,384-byte program ROM** and used fewer
Z80 T-states per active update on average. We replayed the same inputs
against each original and its C translation built with
[cc8b at `9df355b`](https://github.com/cc8b/cc8b/commit/9df355b503ee7482c60ed289303582e89386d58b).

| Game | cc8b bytes | Free bytes | Active updates | Original mean | cc8b mean | Fewer T-states |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pac-Man | 15,364 | 1,020 | 8,796 | 16,272 | 15,612 | 4.06% |
| Donkey Kong | 16,313 | 71 | 13,122 | 12,359 | 11,273 | 8.79% |

Sizes include the board adapter, vectors and constant data before padding.
Graphics and sound ROMs are separate. Both builds use target profiles.
The ports and original ROMs live outside this repository.

**How much did the C tell the compiler?** We rebuilt Donkey Kong with
the same C tokens and the same compiler. Removing its 30 trusted bounds
and its profile produced a 17,756-byte diagnostic image averaging 14,763
T-states. Restoring the bounds alone brought it to 16,166 bytes and
11,433 T-states. The profile spent another 147 bytes to reduce the mean
by 160 T-states and the peak by 413.

Pac-Man’s busiest active update took 30,361 T-states against 29,054
in the original. Donkey Kong’s took 20,874 against 20,956. Both stayed
below 50,688 T-states on every active update tested. These results depend
on the C translation, data layout and inputs. They do not establish a
speed advantage for every program.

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
