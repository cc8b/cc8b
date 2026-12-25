# Optimization inventory

[Compiler guide](../tools/CC8B.md) · [Individual optimizations](#individual-optimizations) ·
[Measuring a change](#measuring-a-change) · [Benchmark results](../PERFORMANCE.md)

The [whole-program optimizer](PIPELINE.md#whole-program-c-path)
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

## What each CPU adds

- **[6502](6502-OPTIMIZATIONS.md#porting-status)** uses
  zero-page slots, keeps values in A, X and Y, and selects indexed or
  indirect addressing. A counted loop can end on the zero flag from its
  last decrement, saving a separate comparison.
- **[65816](../tools/CC8B.md#native-65816-target)** shares the 6502
  allocator and loop optimizations. It can group word operations under
  one switch to a 16-bit accumulator, restore byte mode before calls and
  select native instructions such as `STZ` and `BRA`.
- **[Z80](CODEGEN.md#z80)** keeps pointers and counters in
  register pairs, reuses addresses across field accesses and selects
  instructions such as `DJNZ` for countdowns and `CPIR` for bounded
  searches. A [ROM linker](../tools/Z80.md#size-and-timing) can also
  replace frequent calls with one-byte `RST` instructions in free vectors.

## What you can supply

- **[Bounds](../tools/EXAMPLES.md#prove-first-then-assert)** let the compiler narrow more
  operations. `EIGHTBIT_PROVE` requires a proof, `EIGHTBIT_ASSUME` supplies
  a trusted fact and `EIGHTBIT_ASSERT` can check an unproved condition at
  runtime. Use `EIGHTBIT_ASSUME` only for a guarantee the caller actually
  enforces. A false promise can make optimized code incorrect.
- **[Placement](../tools/CC8B.md#zero-initialized-globals)** lets
  `CC8B_HOT` request zero page on 6502 or direct page on 65816.
  `CC8B_BSS` keeps bulk data in ordinary RAM. Both use ordinary RAM on Z80.
- **[Intrinsics](../tools/CC8B.md#intrinsics)** express operations such as
  packed decimal addition in portable C. The backend selects the instructions
  for each CPU.
- **[Profiles](../tools/CC8B.md#embedded-profiles)** name hot functions
  in a C comment. cc8b can extract repeated instructions into shared
  routines elsewhere while keeping extra calls out of hot loops.
  Compare with `--no-profile` and with `--no-profile --outline` for size.

Small standalone 6502 routines also have a
[kernel optimizer](../tools/CC8B.md#kernel-optimization-and-search).
It compares instruction sequences and can search legal schedules with
`--search size` or `--search speed`. This search is separate from
whole-program compilation.

## Individual optimizations

Expand a group to see each optimization and its Rust implementation.
A number identifies one transformation or instruction choice. A single
pass can make several choices, and the two compilation modes implement
some of the same ideas independently.

<details>
<summary><strong>1–17 · Whole-program simplification and calls</strong></summary>

The compiler can repeat simplification after inlining and contract resolution. It retains observable effects such as volatile accesses.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 1 | [Short-circuit branches](../../compiler/src/c99/frontend/lower.rs) | Branch on logical AND, OR and NOT without building an intermediate Boolean. |
| 2 | [Constant folding](../../compiler/src/c99/opt.rs) | Evaluate operations whose operands are known at compile time. |
| 3 | [Copy propagation](../../compiler/src/c99/opt.rs) | Use the captured source value in place of a redundant copy. |
| 4 | [Truth tests through casts](../../compiler/src/c99/opt.rs) | Test a byte directly when extending it cannot change whether it is zero. |
| 5 | [Expression reuse](../../compiler/src/c99/opt.rs) | Reuse identical pure operations in a block while the input snapshots remain valid. |
| 6 | [Local store forwarding](../../compiler/src/c99/opt.rs) | Satisfy a load from the last known value of a private local. |
| 7 | [Dead local stores](../../compiler/src/c99/opt.rs) | Remove writes to private locals whose contents are never observed. |
| 8 | [Dead calculations](../../compiler/src/c99/opt.rs) | Remove unused values and the chains that produced them, preserving effects. |
| 9 | [Unreachable blocks](../../compiler/src/c99/opt.rs) | Discard control flow that no execution can reach. |
| 10 | [Function reachability](../../compiler/src/c99/opt.rs) | Keep the entry points and the functions reachable from them. |
| 11 | [Data reachability](../../compiler/src/c99/opt.rs) | Discard unreferenced objects while following references in initializers. |
| 12 | [Unused return values](../../compiler/src/c99/opt.rs) | Drop private result computations when all callers discard the result. |
| 13 | [Local storage compaction](../../compiler/src/c99/opt.rs) | Retire unused temporaries and local slots before allocation. |
| 14 | [Small-function inlining](../../compiler/src/c99/inline.rs) | Expand eligible straight-line callees under limits on code growth. |
| 15 | [Argument specialization](../../compiler/src/c99/inline.rs) | Simplify a candidate with known arguments before deciding whether to inline. |
| 16 | [Initializer reuse](../../compiler/src/c99/snapshots.rs) | Keep a single initialization value available across blocks without repeating its effects. |
| 17 | [Deferred field arguments](../../compiler/src/c99/field_args.rs) | Delay a safe field load until the comparison that actually needs it. |

</details>

<details>
<summary><strong>18–34 · Value ranges, bit widths and arithmetic</strong></summary>

The compiler infers facts from types and control flow. Trusted assumptions and successful checks can supply additional bounds.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 18 | [Branch refinement](../../compiler/src/c99/range.rs) | Use the true and false edges of a comparison to tighten operand bounds separately. |
| 19 | [Known bits](../../compiler/src/c99/range.rs) | Track which bits must be zero or one after arithmetic, shifts and masks. |
| 20 | [Loop bounds](../../compiler/src/c99/range.rs) | Combine facts from entry and back edges, then apply the loop guard inside the body. |
| 21 | [Memory facts](../../compiler/src/c99/range.rs) | Track scalar facts for exact storage locations until an alias or write invalidates them. |
| 22 | [Constant results from ranges](../../compiler/src/c99/range.rs) | Replace a pure result with a constant when its only possible value is known. |
| 23 | [Contract elimination](../../compiler/src/c99/range.rs) | Discharge proved predicates and remove the calculations used only to check them. |
| 24 | [Low-byte demand](../../compiler/src/c99/narrow.rs) | Shrink calculations when all consumers discard the upper bytes. |
| 25 | [Range-based narrowing](../../compiler/src/c99/range.rs) | Use narrower arithmetic when bounds show the full result fits. |
| 26 | [Division and shift narrowing](../../compiler/src/c99/range.rs) | Check input bounds before dropping high bytes that could affect the quotient or shifted result. |
| 27 | [Widening product](../../compiler/src/c99/range.rs) | Multiply two proven bytes directly while retaining all 16 product bits. |
| 28 | [Disjoint bit fields](../../compiler/src/c99/range.rs) | Replace addition with OR when no bit position can produce a carry. |
| 29 | [Byte extraction](../../compiler/src/c99/extract.rs) | Read the required byte window of a shifted value without shifting the full word. |
| 30 | [Ordered comparisons](../../compiler/src/c99/ordering.rs) | Reduce relational operators to one comparison by choosing the operand order and branch sense. |
| 31 | [Constant thresholds](../../compiler/src/c99/ordering.rs) | Skip low bytes that cannot change a comparison against a constant boundary. |
| 32 | [Rotate recognition](../../compiler/src/c99/rotate.rs) | Turn complementary unsigned shifts of the same value joined by OR into a rotate. |
| 33 | [Rotate and store](../../compiler/src/c99/rotate_plan.rs) | Write the rotated bytes directly to a suitable destination when overlap permits. |
| 34 | [Outgoing bit](../../compiler/src/c99/rotate_plan.rs) | Use the last carry as the shifted-out bit if it survives every path to the use. |

</details>

<details>
<summary><strong>35–45 · Addresses, memory transfers and loops</strong></summary>

These shared analyses supply candidates to the native backends. A target can decline a candidate when its addressing modes or final costs favor another implementation.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 35 | [Caller bounds](../../compiler/src/c99/copy.rs) | Combine every direct caller’s bounds for an immutable private parameter. |
| 36 | [Saved pointer offsets](../../compiler/src/c99/copy/pointers.rs) | Track which part of a global a pointer in a word local can address. |
| 37 | [Counted pointer bounds](../../compiler/src/c99/copy/induction.rs) | Bound a moving pointer across all loop iterations, including the width of its final access. |
| 38 | [Record strides](../../compiler/src/c99/stride.rs) | Replace a repeated row or record multiplication with a fixed increment. |
| 39 | [Cursor rebasing](../../compiler/src/c99/cursor.rs) | Add a fixed base once before the loop and compensate when the original offset is observed. |
| 40 | [Counted fill](../../compiler/src/c99/loops.rs) | Recognize a countdown storing an invariant byte and lower it as a fill. |
| 41 | [Forward transfer](../../compiler/src/c99/byte_loop.rs) | Select a native byte walk for a fixed copy while preserving forward overlap behavior. |
| 42 | [Port streaming](../../compiler/src/c99/byte_loop.rs) | Write successive source bytes to one fixed volatile data port in order. |
| 43 | [Byte exchanges](../../compiler/src/c99/byte_loop/exchanges.rs) | Combine repeated adjacent swaps into a single forward walk. |
| 44 | [Aggregate copy](../../compiler/src/c99/aggregate_copy.rs) | Omit an intermediate struct or array snapshot when both spans are bounded and disjoint. |
| 45 | [Array loop recovery](../../compiler/src/c99/reroll.rs) | Turn repeated independent assignments into a counted walk over global arrays. |

</details>

<details>
<summary><strong>46–55 · Code size, profiles and final layout</strong></summary>

A matching profile or `--outline` enables code sharing. The additional whole-program comparison for function merging, loop recovery, compile-time calls and constant stores runs on 6502 and Z80. The shared outliner also runs on 65816.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 46 | [Function merging](../../compiler/src/c99/merge.rs) | Give similar private functions a shared body and pass their differing constants as arguments. |
| 47 | [Shared constant offsets](../../compiler/src/c99/merge.rs) | Use one argument for several constants that differ by the same offset across a family of functions. |
| 48 | [Repeated-region folding](../../compiler/src/c99/repetition.rs) | Recover a counted loop from repeated regions with matching internal branches. |
| 49 | [Compile-time calls](../../compiler/src/c99/static_calls.rs) | Evaluate a bounded table-driven call with literal inputs and emit its ordered writes in hot code. |
| 50 | [Constant store pooling](../../compiler/src/c99/initializers.rs) | Replace dense runs of constant stores with a copy from read-only data. |
| 51 | [Paired byte stores](../../compiler/src/c99/initializers.rs) | Write adjacent constants to an ordinary object as a little-endian word. |
| 52 | [Outlining](../../compiler/src/outline.rs) | Extract repeated instruction sequences into a helper when the calls and body together save space. |
| 53 | [Call cost estimation](../../compiler/src/targets/call_weights.rs) | Charge extra calls according to direct callers and enclosing loops. |
| 54 | [Hot-function protection](../../compiler/src/profile.rs) | Exclude profiled hot functions from extraction to keep repeated calls out of busy paths. |
| 55 | [Shared switch return](../../compiler/src/dispatch.rs) | Let cases with a common continuation dispatch straight to their callees and share a return. |

</details>

<details>
<summary><strong>56–76 · 6502 and 65816 addressing and storage</strong></summary>

The native 65816 target uses this backend before it selects 65816 instructions. Each target measures its own layout.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 56 | [Fast globals](../../compiler/src/targets/mos6502/backend/mod.rs) | Put eligible `CC8B_HOT` objects in zero page or direct page when they fit. |
| 57 | [Frame overlay](../../compiler/src/targets/mos6502/backend/mod.rs) | Give disjoint call paths the same RAM slots. |
| 58 | [Return-slot reuse](../../compiler/src/targets/mos6502/backend/mod.rs) | Let a private local that supplies the return value share its result slot. |
| 59 | [Fast call frames](../../compiler/src/targets/mos6502/backend/mod.rs) | Use the remaining zero page or direct page for the complete frame overlay when it fits. |
| 60 | [Slot packing](../../compiler/src/targets/mos6502/backend/frame_slots.rs) | Pack temporary cells after register allocation and compare the result with aligned layouts. |
| 61 | [Delayed loads](../../compiler/src/targets/mos6502/backend/storage.rs) | Read an ordinary operand at its use when intervening stores cannot change it. |
| 62 | [Absolute indexing](../../compiler/src/targets/mos6502/backend/addressing.rs) | Use an absolute base and a byte index for proven in-bounds accesses. |
| 63 | [Indirect indexing](../../compiler/src/targets/mos6502/backend/addressing.rs) | Use a pointer cell and a bounded Y offset instead of adding a displacement to the pointer. |
| 64 | [Scaled field reuse](../../compiler/src/targets/mos6502/backend/addressing/scaled.rs) | Keep a scaled index in Y across reads and writes to several fields. |
| 65 | [Field stepping](../../compiler/src/targets/mos6502/backend/addressing/scaled.rs) | Choose between moving Y and reloading it for the actual sequence of field offsets. |
| 66 | [Private pointer windows](../../compiler/src/targets/mos6502/backend/global_writes.rs) | Use known caller addresses to keep indirect stores from invalidating unrelated pointer cells. |
| 67 | [Pointer reuse](../../compiler/src/targets/mos6502/backend/pointer_flow.rs) | Avoid rebuilding a scratch pointer when both bytes still hold the required address. |
| 68 | [Absolute cursor](../../compiler/src/targets/mos6502/backend/cursor.rs) | Keep a running address in an existing slot instead of adding the same base each trip. |
| 69 | [Stride selection](../../compiler/src/targets/mos6502/backend/stride.rs) | Compare a moving pointer, a byte offset and independent scaled indices for the same traversal. |
| 70 | [Shared index product](../../compiler/src/c99/cse.rs) | Compute a repeated subscript product once for several accesses. |
| 71 | [Relative pointer arguments](../../compiler/src/c99/copy/relative.rs) | Pass a byte offset when every caller supplies a pointer into the same 256-byte window. |
| 72 | [Aggregate result forwarding](../../compiler/src/targets/mos6502/backend/aggregate_copy.rs) | Copy a single-use result straight from a callee frame to disjoint storage. |
| 73 | [Snapshot registers](../../compiler/src/targets/mos6502/backend/snapshot_store.rs) | Keep the ends of a multi-byte snapshot in X and A across the load and store. |
| 74 | [Direct result placement](../../compiler/src/targets/mos6502/backend/result_placement.rs) | Write a sole arithmetic result to its final object or return slot. For commutative operations, keep a computed value in A and use the constant or symbol address as the immediate operand. |
| 75 | [In-place updates](../../compiler/src/targets/mos6502/backend/byte_update.rs) | Update an ordinary scalar at its address without staging a separate load and copy back. |
| 76 | [Descending transfers](../../compiler/src/targets/mos6502/backend/reroll.rs) | Count backward over independent byte streams when that avoids a separate comparison. |

</details>

<details>
<summary><strong>77–102 · 6502 and 65816 registers, calls and control flow</strong></summary>

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 77 | [Register results](../../compiler/src/targets/mos6502/backend/abi.rs) | Return eligible private bytes in A and words in A and X. |
| 78 | [Register arguments](../../compiler/src/targets/mos6502/backend/abi.rs) | Pass eligible private arguments in A, X and Y. A larger argument list can keep its prefix in memory. |
| 79 | [Argument placement](../../compiler/src/targets/mos6502/backend/abi.rs) | Compute an argument directly into its final slot when later expressions cannot disturb it. |
| 80 | [Callee preservation](../../compiler/src/targets/mos6502/backend/call_preservation.rs) | Keep a value across a call when the selected callee and its nested calls leave its registers intact. |
| 81 | [Private spill cleanup](../../compiler/src/targets/mos6502/backend/peephole.rs) | Forward private values and remove redundant stores without touching observable memory. |
| 82 | [Register promotion](../../compiler/src/targets/mos6502/backend/register_promotion.rs) | Keep a private byte in X or Y across branches and loops for its entire live range. |
| 83 | [Local register allocation](../../compiler/src/targets/mos6502/backend/register_alloc.rs) | Use otherwise idle index registers for short-lived byte values. |
| 84 | [Available registers](../../compiler/src/targets/mos6502/backend/register_flow.rs) | Retain register values at a join when the incoming paths agree. |
| 85 | [CPU constant propagation](../../compiler/src/targets/mos6502/backend/register_constants.rs) | Replace an immediate load with a transfer or index step, or omit it if the value and required flags are ready. |
| 86 | [Global reload removal](../../compiler/src/targets/mos6502/backend/register_globals.rs) | Reuse A for a known ordinary global when a subsequent load would return the same byte. |
| 87 | [Operand ordering](../../compiler/src/targets/mos6502/backend/register_select.rs) | Choose which commutative operand to keep in A and which to read from memory. |
| 88 | [Direct index operations](../../compiler/src/targets/mos6502/backend/register_transfers.rs) | Load, store or compare X and Y directly instead of moving through A. |
| 89 | [Transfer cleanup](../../compiler/src/targets/mos6502/backend/register_transfers.rs) | Remove round trips between registers when the flags permit it. |
| 90 | [Flag branches](../../compiler/src/targets/mos6502/backend/register_transfers.rs) | Use zero or sign from a preceding load in place of a redundant comparison. |
| 91 | [Dead register writes](../../compiler/src/targets/mos6502/backend/register_dead.rs) | Delete a CPU calculation only when all its register and flag results are dead. |
| 92 | [Loop rotation](../../compiler/src/targets/mos6502/backend/register_loops.rs) | Move the entry test to the back edge when the first iteration is guaranteed. |
| 93 | [Biased counters](../../compiler/src/targets/mos6502/backend/register_loops.rs) | Offset a private counter so its update sets the exit flag at zero. |
| 94 | [Dense switches](../../compiler/src/targets/mos6502/backend/switch.rs) | Compare the full jump table and dispatcher against a chain of comparisons. |
| 95 | [Shared endings](../../compiler/src/targets/mos6502/backend/suffix.rs) | Redirect cold paths to an existing matching instruction suffix. |
| 96 | [Tail layout](../../compiler/src/targets/mos6502/backend/finish/placement.rs) | Place a tail callee after its caller so control can fall through. |
| 97 | [Branch relaxation](../../compiler/src/targets/mos6502/backend/finish.rs) | Use a relative branch when its final destination is in range. |
| 98 | [Jump threading](../../compiler/src/targets/mos6502/backend/finish.rs) | Bypass eligible jump-only targets while preserving other entries. |
| 99 | [Identical load prefixes](../../compiler/src/targets/mos6502/backend/finish.rs) | Move matching loads ahead of a carry or overflow branch without changing memory access order. |
| 100 | [Shared branch suffixes](../../compiler/src/targets/mos6502/backend/finish.rs) | Move an existing jump so that both paths execute one copy of the common ending. |
| 101 | [Conditional returns](../../compiler/src/targets/mos6502/backend/finish.rs) | Branch to a reachable `RTS` instead of keeping an extra local return. |
| 102 | [Flag-based jumps](../../compiler/src/targets/mos6502/backend/finish.rs) | Replace an absolute jump with a short branch when the flag outcome is known on 6502. |

</details>

<details>
<summary><strong>103–119 · 6502 and 65816 arithmetic and instruction selection</strong></summary>

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 103 | [Byte products](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | Build short constant products with shifts and additions in A. For a full 16-bit square of one unsigned byte, the 6502 speed build shares 256 bytes of read-only data across all sites. `--outline` keeps the multiplication loop. |
| 104 | [Word products](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | Keep the original operand and partial result in registers for multiplication by three or five. |
| 105 | [Power-of-two multiplication](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | Shift the source instead of invoking the multiply helper. |
| 106 | [Power-of-two division](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | Shift unsigned inputs and bias negative signed inputs to truncate toward zero. |
| 107 | [Power-of-two remainder](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | Mask the low bits and correct nonzero negative remainders. |
| 108 | [Widening shifts](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | Use the source width and required destination bytes to avoid unnecessary extension. |
| 109 | [Constant shifts](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | Move whole bytes directly and shift only the remaining bit count. |
| 110 | [Compare and branch](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | Consume comparison flags directly when a branch is the only use. |
| 111 | [Multi-byte comparison](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | Compare high bytes first and stop at the first mismatch. |
| 112 | [Unsigned distance](../../compiler/src/targets/mos6502/backend/register_distance.rs) | Subtract once and use borrow to decide whether to negate the difference. |
| 113 | [Paired arithmetic](../../compiler/src/targets/mos6502/backend/register_pairs.rs) | Keep a pair of input bytes and their results in registers across arithmetic and copy-out. |
| 114 | [In-place rotate](../../compiler/src/targets/mos6502/backend/rotate.rs) | Use memory rotates on eligible ordinary objects and consume the final carry. |
| 115 | [Transfer selection](../../compiler/src/targets/mos6502/backend/aggregate_copy.rs) | Use a short indexed loop for disjoint copies of up to eight bytes and a counted copy for larger transfers. |
| 116 | [Pointer-based outlining](../../compiler/src/targets/mos6502/backend/outline.rs) | Share code that uses complete compiler-owned pointer cells without changing the order of accesses. |
| 117 | [Small copies](../../compiler/src/targets/mos6502/backend/helpers.rs) | Use a byte-count helper when a larger inline copy would cost more and the count fits. |
| 118 | [Page fills](../../compiler/src/targets/mos6502/backend/helpers.rs) | Fill complete pages with Y and use X for a partial tail on 6502. Preserve near-pointer wrapping on 65816. |
| 119 | [Helper selection](../../compiler/src/targets/mos6502/backend/helpers.rs) | Emit only the shared arithmetic routines needed by the selected code. |

</details>

<details>
<summary><strong>120–131 · 65816 native instruction selection</strong></summary>

This stage runs after shared allocation and outlining. Calls, labels and returns retain the expected register widths.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 120 | [Zero stores](../../compiler/src/targets/w65816/mod.rs) | Use `STZ` when the zero in A and the load’s flags are no longer needed. |
| 121 | [Short unconditional branches](../../compiler/src/targets/w65816/mod.rs) | Replace an in-range jump with `BRA` after layout. |
| 122 | [Accumulator increments](../../compiler/src/targets/w65816/mod.rs) | Use `INC A` or `DEC A` for a unit change when the original carry and overflow results are unused. |
| 123 | [Unindexed indirect access](../../compiler/src/targets/w65816/mod.rs) | Remove a zero Y setup by using the native indirect form. |
| 124 | [Accumulator width selection](../../compiler/src/targets/w65816/width.rs) | Group profitable word operations inside one `REP` and `SEP` pair. |
| 125 | [Word copies](../../compiler/src/targets/w65816/width.rs) | Include eligible frame copies in an existing wide interval. |
| 126 | [Word arithmetic](../../compiler/src/targets/w65816/width.rs) | Replace byte pairs with 16-bit arithmetic and propagate carry between words where required. |
| 127 | [Word logic](../../compiler/src/targets/w65816/width.rs) | Combine matching pairs of bytewise logical operations into a single word operation. |
| 128 | [Shifted-byte selection](../../compiler/src/targets/w65816/width.rs) | Use native word shifts and, where profitable, `XBA` to extract a byte. |
| 129 | [Constant scaling](../../compiler/src/targets/w65816/scale.rs) | Replace a multiply loop for a constant with two set bits by a short word calculation. |
| 130 | [Long addressing](../../compiler/src/targets/w65816/far.rs) | Use a 24-bit absolute operand when the entire far address is known. |
| 131 | [Far pointer reuse](../../compiler/src/targets/w65816/far.rs) | Keep a materialized far address across adjacent reads when its backing bytes are intact. |

</details>

<details>
<summary><strong>132–153 · Z80 calls, registers and spills</strong></summary>

Public and address-taken functions retain their external calling convention. The extra native inlining trial requires outlining.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 132 | [Native inlining](../../compiler/src/targets/z80/backend/inline.rs) | Try private callees from the leaves upward and compare the resulting machine code. |
| 133 | [Argument packing](../../compiler/src/targets/z80/backend/abi.rs) | Fit eligible byte and word arguments into registers, retaining a memory prefix for oversized tuples. |
| 134 | [Argument loads](../../compiler/src/targets/z80/backend/arguments.rs) | Feed a run of byte reads directly into the private calling convention. |
| 135 | [Register returns](../../compiler/src/targets/z80/backend/abi.rs) | Pass eligible scalar results in A, HL or DE and HL. |
| 136 | [Small aggregate returns](../../compiler/src/targets/z80/backend/abi.rs) | Compare register delivery of eligible aggregates with the memory result convention. |
| 137 | [Tail calls](../../compiler/src/targets/z80/backend/abi.rs) | Jump to a callee that already returns the representation its caller needs. |
| 138 | [Frame overlay](../../compiler/src/targets/z80/backend/layout.rs) | Place unrelated frames in the same space while separating live caller and callee storage. |
| 139 | [Aggregate isolation](../../compiler/src/targets/z80/backend/layout.rs) | Try separating bulk storage from scalar slots to improve register allocation. |
| 140 | [Frame alignment for sharing](../../compiler/src/targets/z80/backend/share_frames.rs) | Arrange compatible frames so more instructions use identical RAM operands. |
| 141 | [Local value numbering](../../compiler/src/targets/z80/backend/machine.rs) | Reuse a byte or register pair that already contains the desired value. |
| 142 | [Spill lifetime splitting](../../compiler/src/targets/z80/backend/webs.rs) | Separate unrelated values that reuse one physical spill location. |
| 143 | [Byte promotion](../../compiler/src/targets/z80/backend/promote.rs) | Move eligible private bytes to unused registers across control flow. |
| 144 | [Dead word halves](../../compiler/src/targets/z80/backend/promote.rs) | Drop unused halves of private word spills when no wider access needs them. |
| 145 | [Word promotion](../../compiler/src/targets/z80/backend/word_promote.rs) | Keep a complete private word in a free BC, DE or HL pair. |
| 146 | [Short spills](../../compiler/src/targets/z80/backend/local_spills.rs) | Use a free register for a short private lifetime even when other slots must stay in RAM. |
| 147 | [Guarded loop spills](../../compiler/src/targets/z80/backend/loop_spills.rs) | Split a spill around a guarded record loop so the busy path keeps the value in a register. |
| 148 | [Stack spills](../../compiler/src/targets/z80/backend/stack_spills.rs) | Use balanced `PUSH` and `POP` for a final single-use spill when the registers and flags allow it. |
| 149 | [Hot pointers](../../compiler/src/targets/z80/backend/hot_words.rs) | Retain a frequently used private pointer in HL and IX across compatible calls. |
| 150 | [Incoming pointer copies](../../compiler/src/targets/z80/backend/hot_words.rs) | Exploit register copies that agree at every incoming call. |
| 151 | [Callee register effects](../../compiler/src/targets/z80/backend/machine.rs) | Retain caller values only in registers untouched on all paths through the selected callee. |
| 152 | [Predicate fusion](../../compiler/src/targets/z80/backend/predicate.rs) | Fuse a private comparison with the branches that consume its result. |
| 153 | [Mixed-use predicates](../../compiler/src/targets/z80/backend/predicate.rs) | Fuse a frequent test of a profiled predicate while keeping the callable byte result for other users. |

</details>

<details>
<summary><strong>154–181 · Z80 addresses, memory and loops</strong></summary>

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 154 | [Typed value numbering](../../compiler/src/c99/cse.rs) | Try reusing equivalent expressions with the same captured values and compare the emitted code. |
| 155 | [Neighboring subscripts](../../compiler/src/c99/cse/offsets.rs) | Address nearby elements as displacements from a live address. |
| 156 | [Global field reuse](../../compiler/src/targets/z80/globals.rs) | Retain the captured value of an ordinary field when no intervening access can change it. |
| 157 | [Reload elimination](../../compiler/src/targets/z80/backend/reloads.rs) | Reuse a load across branches when all incoming paths supply the same byte. |
| 158 | [Partial loads](../../compiler/src/targets/z80/backend/mod.rs) | Narrow eligible loads when only part of the source is used. |
| 159 | [Dead spill stores](../../compiler/src/targets/z80/backend/machine.rs) | Remove writes to private slots whose previous contents are never read. |
| 160 | [IX addressing](../../compiler/src/targets/z80/backend/indexed.rs) | Capture a repeated pointer base in IX and access fields by signed displacement. |
| 161 | [IX reuse](../../compiler/src/targets/z80/backend/indexed_flow.rs) | Keep an existing base capture across compatible blocks. |
| 162 | [IX window selection](../../compiler/src/targets/z80/backend/indexed_trials.rs) | Compare smaller groups of field accesses against the cleaned HL and IX alternatives. |
| 163 | [Sequential reads](../../compiler/src/targets/z80/backend/walk.rs) | Advance HL through nearby byte reads instead of loading the pointer again. |
| 164 | [Scaled address reuse](../../compiler/src/targets/z80/backend/recompute.rs) | Adjust an available HL to reach a related address instead of repeating the scale and add. |
| 165 | [Page-base folding](../../compiler/src/targets/z80/backend/compact.rs) | Fold a page-aligned base into extension and doubling of a byte index. |
| 166 | [Fixed displacements](../../compiler/src/targets/z80/backend/compact.rs) | Fold an address adjustment into a known base when its arithmetic flags are dead. |
| 167 | [Memory updates](../../compiler/src/targets/z80/backend/update.rs) | Use a direct read-modify-write instruction for a matching byte update. |
| 168 | [Update address reuse](../../compiler/src/targets/z80/backend/update.rs) | Keep the address live for a subsequent operation on the same storage. |
| 169 | [Store runs](../../compiler/src/targets/z80/backend/compact.rs) | Step HL through adjacent absolute stores in their original order. |
| 170 | [Paired constant stores](../../compiler/src/targets/z80/backend/compact.rs) | Use repeated word patterns for adjacent pairs of equal bytes. |
| 171 | [Consecutive transfers](../../compiler/src/c99/copy.rs) | Combine compatible ordered copies into a forward block transfer using `LDIR` where appropriate. |
| 172 | [Packed decimal updates](../../compiler/src/c99/copy/packed.rs) | Fuse packing, decimal addition and unpacking for distinct ordinary bytes of one object. |
| 173 | [Constant fills](../../compiler/src/targets/z80/backend/fill.rs) | Specialize short fills and omit counter conversion for known lengths. |
| 174 | [End-pointer reuse](../../compiler/src/targets/z80/backend/fill.rs) | Use the HL left by a fill instead of adding the length again. |
| 175 | [Strided transfer loops](../../compiler/src/targets/z80/backend/reroll.rs) | Walk a recovered stream with one source and one destination pointer. |
| 176 | [Loop rotation](../../compiler/src/targets/z80/loops/header.rs) | Bypass the initial test when entry is proven and test again on the back edge. |
| 177 | [Pointer strength reduction](../../compiler/src/targets/z80/loops.rs) | Convert repeated strided indexing into a pointer recurrence. |
| 178 | [Record traversal](../../compiler/src/targets/z80/backend/stride.rs) | Reuse an existing pointer slot for a proven record walk. |
| 179 | [Countdown conversion](../../compiler/src/targets/z80/loops.rs) | Use a decrementing loop counter when the original index observations permit it. |
| 180 | [Countdown recovery](../../compiler/src/targets/z80/backend/countdown.rs) | Recover `DJNZ` from a split guarded scan after instruction selection. |
| 181 | [Block search](../../compiler/src/targets/z80/backend/block_search.rs) | Use `CPIR` for a bounded search that distinguishes a final-byte match from exhaustion. |

</details>

<details>
<summary><strong>182–207 · Z80 arithmetic and local instruction selection</strong></summary>

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 182 | [Word shifts](../../compiler/src/targets/z80/backend/mod.rs) | Shift a word in registers instead of repeatedly staging its bytes. |
| 183 | [Shifted high byte](../../compiler/src/targets/z80/backend/mod.rs) | Select the high byte directly where a constant shift exposes it. |
| 184 | [Variable shifts](../../compiler/src/targets/z80/backend/mod.rs) | Keep eligible values and variable shift counts in registers. |
| 185 | [Constant products](../../compiler/src/targets/z80/backend/mod.rs) | Replace suitable constant multiplies with shifts and additions. |
| 186 | [Register rotates](../../compiler/src/targets/z80/backend/rotate.rs) | Rotate eligible values in registers and reuse the outgoing carry. |
| 187 | [Bit insertion](../../compiler/src/targets/z80/backend/shift_in.rs) | Replace a left shift followed by inserting a comparison bit with a rotate through carry. |
| 188 | [Range tests](../../compiler/src/targets/z80/backend/compact.rs) | Replace two unsigned bounds branches to the same destination with a subtract and one comparison. |
| 189 | [Absolute difference](../../compiler/src/targets/z80/backend/compact.rs) | Select a shorter sequence for a compare, conditional swap and subtraction. |
| 190 | [Register exchange](../../compiler/src/targets/z80/backend/compact.rs) | Use `EX DE,HL` instead of copying both bytes when the old source is dead. |
| 191 | [Single-byte loads](../../compiler/src/targets/z80/backend/compact.rs) | Load just the required byte of a private word whose other half is unused. |
| 192 | [Accumulator bypass](../../compiler/src/targets/z80/backend/compact.rs) | Transfer directly between a byte register and indexed memory when A is unnecessary. |
| 193 | [Load retargeting](../../compiler/src/targets/z80/backend/compact.rs) | Load into the eventual consumer’s register without moving the original read. |
| 194 | [Dead half initialization](../../compiler/src/targets/z80/backend/compact.rs) | Remove a zero assignment to a pair half that is immediately overwritten. |
| 195 | [Memory operands](../../compiler/src/targets/z80/backend/compact.rs) | Let the ALU read through HL instead of staging an operand in another register. |
| 196 | [Operand shuffles](../../compiler/src/targets/z80/backend/compact.rs) | Reorder eligible commutative operations and comparisons to remove register moves. |
| 197 | [Indirect pair access](../../compiler/src/targets/z80/backend/compact.rs) | Read or write through BC or DE instead of copying the pointer through HL. |
| 198 | [Register updates](../../compiler/src/targets/z80/backend/immediates.rs) | Increment or decrement the original register directly when the result and flags permit it. |
| 199 | [Word stores](../../compiler/src/targets/z80/backend/immediates.rs) | Use one absolute word store for adjacent low-byte then high-byte writes. |
| 200 | [Post-increment tests](../../compiler/src/targets/z80/backend/compact.rs) | Keep the original value and zero-test behavior while shortening a memory increment or decrement. |
| 201 | [Conditional constants](../../compiler/src/targets/z80/backend/compact.rs) | Use the carry or short conditional paths to select between byte constants. |
| 202 | [Endpoint comparisons](../../compiler/src/targets/z80/backend/compact.rs) | Use an increment or decrement for eligible comparisons against 255 or 1. |
| 203 | [End-bit tests](../../compiler/src/targets/z80/backend/compact.rs) | Rotate the end bit into carry and branch on that flag. |
| 204 | [Stack shuffles](../../compiler/src/targets/z80/backend/compact.rs) | Remove unnecessary pair transfers around a stack spill. |
| 205 | [Sequential equality tests](../../compiler/src/targets/z80/backend/flags.rs) | Replace consecutive comparisons against 1, 2 and up with decrements when A and the affected flags are dead on exit. |
| 206 | [Packed decimal addition](../../compiler/src/targets/z80/backend/mod.rs) | Use `ADD` or `ADC` followed by `DAA` for packed decimal intrinsics. |
| 207 | [Flag reuse](../../compiler/src/targets/z80/backend/flags.rs) | Branch on flags already describing A instead of repeating its zero test. |

</details>

<details>
<summary><strong>208–223 · Z80 control flow and ROM layout</strong></summary>

The final branch pass can retain a longer jump in hot code when it is faster. Restart vectors require explicit free slots in a compatible ROM map.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 208 | [Switch selection](../../compiler/src/targets/z80/backend/switch.rs) | Compare dense dispatch with linear tests including the cost of the table. |
| 209 | [Byte dispatch offsets](../../compiler/src/targets/z80/backend/relative_table.rs) | Encode nearby switch destinations as one-byte offsets. |
| 210 | [Conditional assignments](../../compiler/src/targets/z80/backend/select.rs) | Prepare a register value before a branch and overwrite it only on the other path. |
| 211 | [Common loads](../../compiler/src/targets/z80/backend/hoist.rs) | Move the identical load at the start of both branch arms ahead of the branch. |
| 212 | [Common tails at joins](../../compiler/src/targets/z80/backend/joins.rs) | Emit an identical suffix once at the common successor. |
| 213 | [Conditional returns](../../compiler/src/targets/z80/backend/compact.rs) | Use a conditional return when the other path can discard the prepared result. |
| 214 | [Jump threading](../../compiler/src/targets/z80/backend/thread_jumps.rs) | Bypass blocks whose only action is another private jump. |
| 215 | [Conditional calls](../../compiler/src/targets/z80/backend/finish.rs) | Replace a branch around a single call or tail jump with the corresponding conditional instruction. |
| 216 | [Trampoline removal](../../compiler/src/targets/z80/backend/finish.rs) | Bypass extracted helpers reduced to a single jump when their addresses have no other use. |
| 217 | [Branch shortening](../../compiler/src/targets/z80/backend/finish.rs) | Choose a short relative jump after the final distance is known. |
| 218 | [Fallthrough layout](../../compiler/src/targets/z80/backend/placement.rs) | Place a tail callee next to its caller to remove a jump. |
| 219 | [Routine clustering](../../compiler/src/targets/z80/backend/placement.rs) | Group nearby routines to enable additional short transfers. |
| 220 | [Suffix sharing](../../compiler/src/targets/z80/backend/suffix.rs) | Jump or call into an existing matching routine ending. |
| 221 | [Shared rotates](../../compiler/src/targets/z80/backend/rotate_shared.rs) | Compare repeated cold 32-bit rotates with a single shared routine. |
| 222 | [Restart vectors](../../compiler/src/targets/z80/backend/rom.rs) | With linker-supplied free slots, replace eligible three-byte calls with one-byte `RST` instructions. |
| 223 | [Vector leaf placement](../../compiler/src/targets/z80/backend/rom.rs) | Fit a short leaf directly into an available restart slot to avoid a second jump. |

</details>

<details>
<summary><strong>224–241 · Standalone 6502 kernel optimizer</strong></summary>

The default 6502 kernel path has its own control-flow and scalar optimizers. These entries describe that path separately from `--whole-program`.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 224 | [Entry-point pruning](../../compiler/src/pipeline.rs) | Keep only reachable helpers and referenced arrays in the kernel build. |
| 225 | [Call expansion](../../compiler/src/pipeline.rs) | Inline reachable helper bodies under the kernel compiler’s expansion limits. |
| 226 | [Constant propagation](../../compiler/src/pipeline.rs) | Propagate known scalar results through the control-flow graph. |
| 227 | [Table folding](../../compiler/src/pipeline.rs) | Read an immutable table at compile time when the index is known. |
| 228 | [Branch folding](../../compiler/src/pipeline.rs) | Remove the untaken path of a constant condition. |
| 229 | [Local forwarding](../../compiler/src/pipeline.rs) | Use a known local value directly instead of loading its slot. |
| 230 | [Identity conversions](../../compiler/src/pipeline.rs) | Remove casts that preserve the representation and value. |
| 231 | [Dead locals and values](../../compiler/src/pipeline.rs) | Eliminate unused scalar calculations and unnecessary local stores. |
| 232 | [Block merging](../../compiler/src/pipeline.rs) | Join adjacent blocks linked by a single unconditional edge when safe. |
| 233 | [Empty jump bypass](../../compiler/src/pipeline.rs) | Retarget an edge past an empty jump block. |
| 234 | [Straight-line lowering](../../compiler/src/pipeline.rs) | Flatten eligible control flow to expose pure scalar instruction plans. |
| 235 | [Literal output](../../compiler/src/pipeline.rs) | Expand supported literal formats and precompute constant output bytes. |
| 236 | [Common expressions](../../compiler/src/opt.rs) | Evaluate identical typed scalar expressions once. |
| 237 | [Low-byte arithmetic](../../compiler/src/opt.rs) | Keep arithmetic in one byte where the high result is never used. |
| 238 | [Range narrowing](../../compiler/src/opt/ranges.rs) | Use the proven bounds of word expressions to select byte calculations. |
| 239 | [Byte comparisons](../../compiler/src/opt/comparisons.rs) | Compare byte-valued operands without constructing their zero high bytes. |
| 240 | [Loop-invariant code motion](../../compiler/src/opt/loops.rs) | Move eligible computations out of natural loops when evaluating them early is safe. |
| 241 | [Induction strength reduction](../../compiler/src/opt/induction.rs) | Advance a scaled unsigned word by a constant step while preserving 16-bit wraparound. |

</details>

<details>
<summary><strong>242–265 · Standalone 6502 instruction selection and search</strong></summary>

The final two searches require `--search size` or `--search speed`. The compiler keeps the original candidate in the comparison.

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 242 | [Scratch recycling](../../compiler/src/targets/mos6502/kernel/mod.rs) | Reuse temporary bytes after their last use. |
| 243 | [Carry-preserving average](../../compiler/src/targets/mos6502/kernel/mod.rs) | Feed the ninth bit of a byte sum back through a rotate. |
| 244 | [Scratch allocation](../../compiler/src/targets/mos6502/kernel/control_flow.rs) | Place simultaneously live values in distinct slots and reuse the remaining space. |
| 245 | [Local snapshots](../../compiler/src/targets/mos6502/kernel/control_flow/aliases.rs) | Reuse a local’s fixed slot when no live snapshot crosses a write to that local. |
| 246 | [Expression selection](../../compiler/src/targets/mos6502/kernel/control_flow/expressions.rs) | Apply a scalar instruction plan at the original position of an eligible control-flow expression. |
| 247 | [Counter updates](../../compiler/src/targets/mos6502/kernel/control_flow/loops.rs) | Recognize direct native updates and tests of the loop variable. |
| 248 | [Direct memory access](../../compiler/src/targets/mos6502/kernel/control_flow.rs) | Select absolute operands for fixed addresses and indirect operands for dynamic addresses. |
| 249 | [Direct array indexing](../../compiler/src/targets/mos6502/kernel/control_flow.rs) | Use an indexed operand instead of computing a full pointer when the offset fits. |
| 250 | [Branching return expressions](../../compiler/src/targets/mos6502/kernel/branching.rs) | Choose register plans across the arms of a pure acyclic byte-returning function. |
| 251 | [Counted copies](../../compiler/src/targets/mos6502/kernel/counted.rs) | Choose an indexed loop for a proven counted byte copy. |
| 252 | [Counted fills](../../compiler/src/targets/mos6502/kernel/counted.rs) | Load an invariant fill byte once and reuse it across the stores. |
| 253 | [Index sums](../../compiler/src/targets/mos6502/kernel/counted.rs) | Use registers to accumulate a sequence of loop indices. |
| 254 | [Array sums](../../compiler/src/targets/mos6502/kernel/counted.rs) | Accumulate indexed bytes with a register plan for the running sum. |
| 255 | [Invariant sums](../../compiler/src/targets/mos6502/kernel/counted.rs) | Compare register, hardware-stack and zero-page plans for repeated word addition. |
| 256 | [Accumulator plans](../../compiler/src/targets/mos6502/kernel/selection.rs) | Compare evaluation orders and temporary storage for a scalar expression tree. |
| 257 | [Byte coefficient search](../../compiler/src/targets/mos6502/kernel/selection.rs) | Search for short addition and shift sequences for a constant byte multiplier. |
| 258 | [Constant word products](../../compiler/src/targets/mos6502/kernel/selection/word_multiply.rs) | Select bounded shift and add sequences modulo 65,536. |
| 259 | [Variable word products](../../compiler/src/targets/mos6502/kernel/selection/word_product.rs) | Keep the low accumulator in A during the multiplication loop. |
| 260 | [Word shifts](../../compiler/src/targets/mos6502/kernel/selection/word_shift.rs) | Keep one half in A and the other in one scratch byte. |
| 261 | [Scratch reload elimination](../../compiler/src/targets/mos6502/machine/mod.rs) | Remove a private reload after a store when A is unchanged and N and Z are dead. |
| 262 | [Immediate load reuse](../../compiler/src/targets/mos6502/machine/mod.rs) | Reuse a known register value or step a nearby index constant. |
| 263 | [Carry dataflow](../../compiler/src/targets/mos6502/machine/carry.rs) | Omit `CLC` or `SEC` when all paths already supply the required carry. |
| 264 | [Schedule search](../../compiler/src/targets/mos6502/search.rs) | Try legal instruction schedules for pure scalar functions with an explicit search budget. |
| 265 | [Operand search](../../compiler/src/targets/mos6502/search.rs) | Try swapped commutative operands and retain the best measured size or speed ranking. |

</details>

<details>
<summary><strong>266–360 · Predicates, arrays, native calls and bit operations</strong></summary>

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 266 | [Boolean results](../../compiler/src/c99/frontend/lower.rs) | Reuse the result of a comparison or logical operator in `condition ? 1 : 0`, preserving the type of the conditional expression. |
| 267 | [Bounded indexed writes](../../compiler/src/c99/range.rs) | Keep facts about unrelated memory when every possible destination lies inside one object. Invalidate the full range of bytes the store could change. |
| 268 | [Index bounds across calls](../../compiler/src/targets/mos6502/backend/global_writes.rs) | On 6502 and 65816, retain bounds on unescaped local indices across each call whose transitive writes stay inside their objects. A call with unknown effects still invalidates the bounds on every path through it. |
| 269 | [Constant array offsets](../../compiler/src/targets/mos6502/backend/addressing/scaled.rs) | On 6502 and 65816, fold the fixed part of a subscript into the address of each field. Keep the original arithmetic when a sum or conversion could wrap or another use needs the sum. |
| 270 | [Indexed arithmetic and comparisons](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | On 6502 and 65816, use a bounded array element directly as an arithmetic, bitwise or comparison operand when its only use immediately follows the read. |
| 271 | [Competing array indices](../../compiler/src/targets/mos6502/backend/register_promotion.rs) | Keep a loop index in X when Y is busy. Rewrite each eligible indexed access and reserve X through its last use. Keep the original register when a pointer, branch or live result requires it. |
| 272 | [Index increments and decrements](../../compiler/src/targets/mos6502/backend/register_transfers.rs) | On 6502 and 65816, replace a trip through the accumulator with INX, DEX, INY or DEY when carry and overflow are dead. Restore the byte in A if a later instruction needs it. |
| 273 | [Index bounds across input reads](../../compiler/src/c99/range.rs) | On 6502 and 65816, keep bounds on private local indices while polling a declared volatile input. Preserve every read, discard global memory facts and fall back to a full barrier for unknown addresses. |
| 274 | [Private byte helper inlining](../../compiler/src/targets/mos6502/backend/inline.rs) | On 6502 and 65816, try expanding single-use helpers with branches and early returns. Recheck memory bounds, register allocation and frame placement. Keep the trial only if code and ROM both shrink without introducing a frame spill. |
| 275 | [Conditional byte updates](../../compiler/src/targets/mos6502/backend/register_guards.rs) | Keep a saved byte in A through a flag test on 6502 and 65816. Test a second input in a free index register, or use the sign flag and form a two’s complement directly when the original byte would be reloaded. |
| 276 | [Descending index loops](../../compiler/src/targets/mos6502/backend/register_countdown.rs) | On 6502 and 65816, let DEX or DEY test for the end of a loop with 1 to 128 entries. Check every path for index changes and restore any live result or flags at the exit. |
| 277 | [Bounds on packed fields](../../compiler/src/c99/range.rs) | Combine numeric ranges with known bits for AND, OR and XOR of nonnegative values. Prove that masked or packed indices fit even when the array length is not a power of two. |
| 278 | [Computed row pointers](../../compiler/src/targets/mos6502/backend/global_writes.rs) | On 6502 and 65816, index a computed pointer directly with Y when the whole access fits the object and the byte index. Keep both the pointer and subscript live until the last use. |
| 279 | [Carry insertion](../../compiler/src/targets/mos6502/backend/register_pairs.rs) | On 6502 and 65816, rotate a comparison bit straight into a shifted byte when OR or XOR would insert it. Check that the temporary holding the bit is dead on every exit. |
| 280 | [Single-bit shifts in place](../../compiler/src/targets/mos6502/backend/byte_update.rs) | Shift ordinary 8, 16 and 32-bit objects in place and propagate carry between bytes. Keep volatile reads and writes separate, and preserve sign extension on signed right shifts. |
| 281 | [Private memory shifts](../../compiler/src/targets/mos6502/backend/register_transfers.rs) | After register allocation, fold a load, accumulator shift or rotate, and store into one memory instruction when the byte is private and A is dead. Preserve carry, sign and zero flags. |
| 282 | [Row bounds inside nested loops](../../compiler/src/c99/copy/induction.rs) | Keep the bounds of a private pointer across inner loop iterations when a single assignment reaches every read and no other write or call can change it. |
| 283 | [Word-scaled row addresses](../../compiler/src/c99/stride.rs) | Replace a repeated multiply or left shift of a widened byte counter with a pointer step. Allow inner loops between the address calculation and the outer update while checking every entry and back edge. |
| 284 | [Combining walks with inlining](../../compiler/src/targets/mos6502/backend/stride.rs) | On 6502 and 65816, keep profitable pointer walks in functions that inlining left untouched. Recheck the resulting code size, ROM placement and call frames together. |
| 285 | [Bounded comparisons](../../compiler/src/targets/mos6502/backend/predicates.rs) | On 6502 and 65816, extract a single bit when a range proves it determines the result. For example, `x == 2` needs only a right shift when `x` is between zero and two. |
| 286 | [Boolean results](../../compiler/src/targets/mos6502/backend/predicates.rs) | Use the zero already in the accumulator after comparing equal bytes with XOR or testing a zero value. Load one only on the nonzero path and invert the bit when necessary. |
| 287 | [Inlining hot byte helpers](../../compiler/src/targets/mos6502/backend/inline.rs) | On 6502 and 65816, try inlining repeated calls to a small conditional helper when the profile marks both caller and callee as hot. Keep cold calls intact and check ROM growth and zero-page placement. |
| 288 | [Local bounds across calls](../../compiler/src/c99/range.rs) | Preserve bounds on private local variables when the compiler can bound the writes of a helper and every function it calls. Use those facts for arithmetic narrowing and proof obligations. Invalidate global facts on every call. |
| 289 | [Tests with selected constants](../../compiler/src/c99/selected_tests.rs) | Turn a comparison or bit test with a choice of two byte constants into two immediate tests. Evaluate the input once and preserve the original control flow on both exits. |
| 290 | [Guarded index steps](../../compiler/src/targets/mos6502/backend/register_transfers.rs) | On 6502 and 65816, keep a zero test that reads X or Y and update the index directly on its fallthrough path. Check for other entries, decimal mode and live flags first. |
| 291 | [Stable indices in descending loops](../../compiler/src/targets/mos6502/backend/register_countdown.rs) | Load a private byte into the second index register once before a scan. Verify that the load always runs, its flags are dead and every write in the loop leaves the byte unchanged. |
| 292 | [Pointer ranges at joins](../../compiler/src/c99/range.rs) | When branches select different offsets into the same object, retain the range spanning both. Check the full width of each access and drop the range if it keeps growing around a loop. |
| 293 | [Indexed stores after a choice](../../compiler/src/targets/mos6502/backend/addressing.rs) | Keep an array index available while a forward branch chooses the value to store. Check every incoming edge and reject calls, side effects and paths that could bypass the index calculation. |
| 294 | [Wide constant displacements](../../compiler/src/targets/mos6502/backend/addressing/scaled.rs) | On 6502 and 65816, fold the constant part of a word subscript into the address when the remaining index fits in a byte. Prove that the sum cannot wrap and that the access stays inside the object. |
| 295 | [Register cleanup after calls](../../compiler/src/targets/mos6502/backend/call_preservation.rs) | Recheck transfers and dead instructions after allocating registers with the selected callees’ actual clobbers. Recompute liveness after each edit and preserve all state observed at a trap. |
| 296 | [Descending loops with a memory counter](../../compiler/src/targets/mos6502/backend/register_countdown.rs) | On 6502 and 65816, use DEC and a sign test when a private counter starts in 1 through 128 and the exit returns immediately. Verify every write and call, and preserve all live flags and register values. |
| 297 | [Bounded indirect reads across calls](../../compiler/src/targets/mos6502/backend/global_writes.rs) | On 6502 and 65816, keep a caller’s private bytes in registers when a callee reads a global through a scratch pointer. Require proof that every caller supplies enough space for every access. |
| 298 | [Reuse signs and zero tests across stores](../../compiler/src/targets/mos6502/backend/register_liveness.rs) | On 6502 and 65816, track the registers described by the negative and zero flags through stores. Reuse the flags for branches when every other observable result is preserved. Require binary mode for addition and subtraction. |
| 299 | [Shared array indices](../../compiler/src/targets/mos6502/backend/register_transfers.rs) | Use X directly for consecutive array accesses that would copy X into Y. Require a single path, stable registers and equivalent addressing for every read and write. Preserve their order. |
| 300 | [Updates copied to both indices](../../compiler/src/targets/mos6502/backend/register_transfers.rs) | Use one increment or decrement when both index registers receive the updated byte. Preserve the accumulator when needed and check carry, overflow and decimal mode. |
| 301 | [Move descending tests to the loop end](../../compiler/src/targets/mos6502/backend/register_countdown.rs) | When a register countdown has a known positive length and a single backedge, load the first index directly. Use DEX or DEY followed by BPL for subsequent trips. Verify branch range and preserve the final index and flags if needed. |
| 302 | [Split word subscripts across a pointer and Y](../../compiler/src/targets/mos6502/backend/addressing.rs) | For a proven single-byte access to an ordinary object outside zero page, adjust the pointer’s high byte and let the processor add the low subscript in Y. Keep full pointer arithmetic for volatile, unbounded and multi-byte accesses. |
| 303 | [In-place updates with a following test](../../compiler/src/targets/mos6502/backend/byte_update.rs) | Use the zero flag from a byte update for an immediate branch. After a wider update, read just the low byte if a truncating cast is the only other use. Require ordinary local storage for both cases. |
| 304 | [Compute the address before the stored byte](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | Prepare a bounded indirect destination before the final byte operation so the accumulator holds the result through the store. Verify that neither operand can alias the scratch pointer. |
| 305 | [Round a widened byte with carry](../../compiler/src/c99/extract.rs) | Recognize a half-unit bias followed by a right shift of one to eight places and a byte conversion. The MOS targets use the last discarded bit to round. Z80 keeps the carry from the sum. Require a wide addition and retain all volatile reads. |
| 306 | [Zero-extended operands in bitwise expressions](../../compiler/src/targets/mos6502/backend/addressing.rs) | Keep the source byte live until its only word AND, OR or XOR. Supply the high zero directly. Require an unsigned input with a stable value and preserve captures across calls, writes, volatile reads and control flow. |
| 307 | [Clamp an unsigned difference to zero](../../compiler/src/targets/mos6502/backend/register_distance.rs) | Use the borrow from a byte subtraction to select zero or the result. Accept either branch order and both ways to compare against an immediate threshold. Require binary mode, ordinary reads, one destination, and dead carry and overflow at the join. |
| 308 | [Shift once before a conditional adjustment](../../compiler/src/targets/mos6502/backend/shift_branch.rs) | On 6502 and 65816, branch on the outgoing carry when both arms shift the same private byte and one adjusts the result. |
| 309 | [Consume the shifted bit directly](../../compiler/src/targets/mos6502/backend/shift_branch.rs) | Use carry instead of saving a bit in X or Y and retesting it. Move independent private shifts first when their order is immaterial. |
| 310 | [Inline a single byte product](../../compiler/src/targets/z80/backend/mod.rs) | Emit the Z80 byte multiply loop in place when there is only one product site. Multiple sites can share the helper. |
| 311 | [Indexed short copies within a page](../../compiler/src/targets/mos6502/backend/helpers.rs) | For short NMOS 6502 copies through pointers, use Y when both spans stay on their starting pages. Keep the forward pointer loop for page crossings. With `--outline`, include the indexed path only for a hot caller. |
| 312 | [Step a private counter in memory](../../compiler/src/targets/mos6502/backend/register_transfers.rs) | Select INC or DEC for binary updates of a private MOS byte when A, carry and overflow are dead. |
| 313 | [Strided loop bounds](../../compiler/src/c99/range.rs) | Track the spacing between possible values through joins, arithmetic and loop widening. A loop that starts at zero, adds five and stops before 255 can safely address field four at index 250. |
| 314 | [Keep a descending index on paths that repeat](../../compiler/src/targets/mos6502/backend/register_countdown.rs) | For 6502 and 65816, trace every edge back to the guard. A call on an exit path may overwrite the index. Successful iterations still publish its current value in the private slot. |
| 315 | [Bitwise identities in the accumulator](../../compiler/src/targets/mos6502/backend/peephole.rs) | When widening leaves zero in A for OR or XOR, or all ones for AND, load the other operand directly on 6502 and 65816. Preserve the memory read and all status flags. |
| 316 | [Index a complete bounded record](../../compiler/src/targets/mos6502/backend/aggregate_copy.rs) | When both objects are ordinary, in bounds and disjoint, copy 5 through 256 bytes directly with Y on 6502 and 65816. A full page ends on index wrap. |
| 317 | [Keep bounds across identical casts](../../compiler/src/c99/range.rs) | Treat a numeric cast to the same type as a copy, so a guard can constrain an earlier snapshot. Keep boolean conversions separate. |
| 318 | [Infer scalar return bounds](../../compiler/src/c99/range.rs) | Join all reachable returns after loops converge. Use the result in callers for arithmetic, branches and proofs while preserving the call and its memory effects. |
| 319 | [Preserve truth through conversions](../../compiler/src/c99/opt.rs) | Branch directly on a boolean conversion’s input or on a predicate narrowed to a byte. Keep the converted value for numeric uses and retain truncations that can discard nonzero bits. |
| 320 | [Thread repeated byte tests](../../compiler/src/c99/local_tests.rs) | When every path into a test just assigned the same byte, reuse an existing decision and test the other stored values directly. Check every incoming edge, keep volatile reads and leave store removal to alias analysis. |
| 321 | [Share packed-decimal setup](../../compiler/src/targets/mos6502/backend/helpers.rs) | Pass packed bytes in A and X. Let the low byte and increments enter the same arithmetic routine at different points, while preserving the carry chain and the adjustment for malformed digits. |
| 322 | [Account for shared entry points](../../compiler/src/targets/mos6502/backend/outline.rs) | Treat a balanced fallthrough into an adjacent routine like a tail jump when bounding hardware stack use. Reject gaps, unbalanced pushes and cycles. |
| 323 | [Infer register use inside packed addition](../../compiler/src/targets/mos6502/backend/call_preservation.rs) | Analyze the emitted routine from each entry point and check the entire body for register writes and frame accesses. Keep a live index in Y only when those checks permit it. |
| 324 | [Price the zero-page layout](../../compiler/src/targets/mos6502/backend/selection.rs) | Count the actual globals and frame aliases that fit in zero page when choosing a flat MOS layout. Charge full width for spilled storage and instructions without a short indexed form. |
| 325 | [Compare remaining hot calls](../../compiler/src/targets/mos6502/backend/inline.rs) | Apply the same three-byte budget to single-use and repeated hot calls on 6502 and 65816. Count calls after expanding the bodies and check both code and aligned ROM size. |
| 326 | [Load the opposite index](../../compiler/src/targets/mos6502/backend/register_transfers.rs) | Use `LDX table,Y` or `LDY table,X` for a bounded array read followed by a transfer when A is dead. Preserve the index, the access order and the flags from the loaded byte. |
| 327 | [Cancel matched address offsets](../../compiler/src/targets/mos6502/backend/addressing.rs) | Replace `base + (address - base)` with the word address when the symbols and displacements cancel and the intermediate has a single run-time use. Keep the original bounds facts and stop at checked contracts, effects and control-flow edges. |
| 328 | [Dereference placed global pointers](../../compiler/src/targets/mos6502/backend/mod.rs) | On the 6502 and 65816, use `(pointer),Y` for byte accesses through a stable word in the flat linker’s zero page. Require actual space for both bytes. Keep a snapshot when a wider store could change its own pointer. |
| 329 | [Branch through a conditional test](../../compiler/src/c99/frontend/lower.rs) | When both arms of `?:` are predicates used as a condition, branch directly from the selected arm. Preserve short-circuit evaluation and avoid a temporary integer at the join. |
| 330 | [Retain global bytes across branches](../../compiler/src/targets/mos6502/backend/register_globals.rs) | Reuse A at a join only when every incoming path agrees on the same ordinary byte. For indexed accesses, require proven bounds and the same index register with no intervening change. |
| 331 | [Reuse a callee’s result flags](../../compiler/src/targets/mos6502/backend/call_preservation.rs) | Branch directly on a private byte result when every return path leaves N and Z describing A. Preserve those flags through final 65816 instruction selection. |
| 332 | [Remove redundant flag refreshes](../../compiler/src/targets/mos6502/backend/register_dead.rs) | Drop an identity mask or a transfer to an unused register when retained instructions already set N and Z for the source byte. Keep the operation when a flag or the destination is still needed. |
| 333 | [Direct byte operands](../../compiler/src/targets/mos6502/backend/arithmetic.rs) | Use a single memory operand for an adjacent byte calculation or branch comparison when the other input is a captured frame byte. Preserve the count and order of volatile reads. |
| 334 | [Select operands before promotion](../../compiler/src/targets/mos6502/backend/register_select.rs) | On 6502 and 65816, retain private byte identities across disjoint stores and commute an operation before deciding which locals fit in X and Y. |
| 335 | [Choose X for zero-page arrays](../../compiler/src/targets/mos6502/backend/register_indices.rs) | On 6502 and 65816, exchange X and Y across a loop or branch join when the whole live range permits it. Price the placed instructions before extending caller values across calls. |
| 336 | [Private word and long argument bounds](../../compiler/src/c99/range.rs) | On 6502 and 65816, combine unsigned argument bounds from every caller, including values passed through private functions. A public entry or an unknown input restores the full range. |
| 337 | [Branch on unsigned wrap](../../compiler/src/targets/mos6502/backend/wrap.rs) | On 6502 and 65816, reuse carry for an unsigned sum below either input or a difference above its minuend. Allow packed decimal sums only with a proven bound on the other addend. Require unchanged inputs and preserved carry. |
| 338 | [Carry on conditional paths](../../compiler/src/targets/mos6502/backend/register_forward.rs) | On 6502 and 65816, propagate the distinct carry values on the taken and fallthrough paths of `BCC` and `BCS`. Drop redundant `CLC` or `SEC` only after selecting index and memory steps. |
| 339 | [Direct zero tests](../../compiler/src/c99/opt.rs) | Branch directly on the input of an adjacent zero comparison or logical negation. Preserve numeric uses and recognize both forms in countdown and rotate proofs. |
| 340 | [Flags from object updates](../../compiler/src/targets/mos6502/backend/byte_update.rs) | On 6502 and 65816, use the zero flag from an ordinary byte update when its result controls the next branch. Keep volatile and postfix operations distinct. |
| 341 | [Byte switch recognition](../../compiler/src/c99/switch_plan.rs) | On all three targets, recognize zero cases in any position and single-use promotions of the same captured selector. Check every incoming branch before replacing the chain. |
| 342 | [Switch cost after calls](../../compiler/src/targets/mos6502/backend/call_preservation.rs) | On 6502 and 65816, compare a jump table and its linear chain again after register allocation across calls. Propagate the selected function’s register and flag guarantees. |
| 343 | [Automatic zero-page placement](../../compiler/src/targets/mos6502/backend/auto_page.rs) | For 6502 and 65816 flat links, `--auto-zp` uses the cost of emitted operands to fit whole globals into spare space. Preserve explicit placements and frame capacity, then recompile to check the image cost. |
| 344 | [Shared conditional exits](../../compiler/src/targets/mos6502/backend/finish.rs) | On 6502 and 65816, branch directly to a nearby identical sequence ending in a return or a direct jump. Check the relative range and retain any entry used by other branches or tables. |
| 345 | [Register copies across branches](../../compiler/src/targets/mos6502/backend/register_indices.rs) | On 6502 and 65816, keep a byte in A or reuse an index already in X through branches and loops. Check every incoming definition, register use and live flag before removing a transfer. |
| 346 | [Branch distances after placement](../../compiler/src/targets/mos6502/backend/finish.rs) | On 6502 and 65816, use the actual width of each placed direct-page operand to shorten branches. Recheck jumps after sharing exits and arranging routines. |
| 347 | [Infer repeated calls in loops](../../compiler/src/targets/mos6502/backend/inline.rs) | Without a profile, try expanding a small private byte helper used at several sites when a loop calls it. On 6502 and 65816 keep the trial only if both code and linked size shrink without introducing a frame spill. |
| 348 | [Calls reached through loops](../../compiler/src/targets/call_weights.rs) | When weighing code sharing on 6502, 65816 and Z80, follow calls and tail jumps from loops into helpers. Charge the loop premium once, even across nested loops and cycles. |
| 349 | [Keep a search key in the accumulator](../../compiler/src/targets/mos6502/backend/register_countdown.rs) | In descending 6502 and 65816 searches, retry an equality test with the key still in A. Reload after other paths. Require ordinary loads, a stable key address and proof that swapping operands preserves every live result and flag. |
| 350 | [Keep a page pointer across iterations](../../compiler/src/targets/mos6502/backend/register_pages.rs) | On 6502 and 65816, form a bounded array's base pointer once and increment its high byte on the same edge as the word index. Require an exclusive scratch pair and check every path back to the header. This trades up to three code bytes for less work per element. |
| 351 | [Use a shifted bit for selection](../../compiler/src/targets/mos6502/backend/shift_branch.rs) | When a 6502 or 65816 loop tests an end bit and then shifts the byte, branch on the carry from that shift. Preserve the selected value and check any intervening store, including both bytes of an indirect pointer. |
| 352 | [Adjust both decimal digits from one sum](../../compiler/src/targets/mos6502/backend/helpers.rs) | On 6502 and 65816, share the low-digit test between half carry and digits above nine. Keep the upper correction in X and recover decimal carry with a comparison. |
| 353 | [Avoid taken branch page crossings](../../compiler/src/targets/mos6502/backend/finish/placement.rs) | The NMOS 6502 flat linker aligns code to a page. Swap independent neighboring groups of routines to remove branch penalties without padding. Keep shared exits together and reject any swap that introduces a crossing on another path. |
| 354 | [Keep byte identities past a guard](../../compiler/src/targets/mos6502/backend/register_select.rs) | On 6502 and 65816, keep track of the byte in A along the fallthrough of a conditional branch. Commute a later operation when that removes a reload. Stop at other incoming edges. |
| 355 | [Use a free index for an intervening copy](../../compiler/src/targets/mos6502/backend/register_indices.rs) | On 6502 and 65816, keep a saved value in A and use the freed X or Y for a direct load and store. Preserve memory order and reject the change if the copy needs A afterward. |
| 356 | [Track argument copies on return](../../compiler/src/targets/mos6502/backend/register_forward.rs) | Check every normal return of a 6502 or 65816 callee for a copy of its input byte in X or Y. Reuse private frame values across a call only when the callee cannot access the caller’s frame. |
| 357 | [Recover a counter after a call](../../compiler/src/targets/mos6502/backend/register_countdown.rs) | On 6502 and 65816, keep a descending counter in X or Y when every path back to the loop preserves or restores it. Recheck whether any instruction still reads the frame copy. |
| 358 | [Clear consecutive bytes](../../compiler/src/targets/w65816/mod.rs) | On 65816, replace a zero load and consecutive stores with STZ, including stores indexed by X. Keep the original order and count. Require A and its N and Z flags to be dead after the last store. |
| 359 | [Price hot calls inside loops](../../compiler/src/targets/mos6502/backend/inline.rs) | On 6502 and 65816, allow six bytes for a hot call inside a loop, including nested loops. A call to the same function outside the loop keeps the three-byte budget. Unprofiled builds still require a size reduction. |
| 360 | [Recover zero-page frames](../../compiler/src/targets/mos6502/backend/symbols.rs) | When a 6502 or 65816 frame overlay overflows with `--auto-zp`, retry with only the scratch blocks referenced in the selected assembly. Check the new helper references and keep a smaller image only if the full overlay fits. |

</details>

<details>
<summary><strong>361–371 · Loop entry, register calls and Z80 word operations</strong></summary>

| # | Optimization | What the compiler does |
| ---: | --- | --- |
| 361 | [Rotate long 6502 loop tests](../../compiler/src/targets/mos6502/backend/register_loops.rs) | Recognize both a short exit branch and a branch over a jump to the same exit. Move the test to the end only when the initial counter passes it and the body needs neither N nor Z from the first compare. Preserve the exit for ordinary and biased counters. Keep the long jump until placement resolves the distance. |
| 362 | [Reuse clear carry at loop entry](../../compiler/src/targets/mos6502/backend/register_loops.rs) | A successful unsigned less-than test clears carry. Supply `CLC` on first entry if the body reads carry. Move a leading `CLC` out of the loop only when no other path enters the body and the repeat branch supplies clear carry. |
| 363 | [Keep a local in X or Y](../../compiler/src/targets/mos6502/backend/register_promotion.rs) | After `STA local`, an immediate `TAX` or `TAY` puts the same byte in the chosen register. Allow promotion across that transfer only if the store is its sole predecessor. A join or any intervening instruction prevents this shortcut. |
| 364 | [Load a 6502 call argument directly](../../compiler/src/targets/mos6502/backend/abi.rs) | For a single direct load used only by the next call, load the low byte into A and the optional high byte into X. Require the callee to take exactly those argument bytes in that order. |
| 365 | [Store a register return directly](../../compiler/src/targets/mos6502/backend/abi.rs) | If a matching direct store immediately consumes the entire result once, emit `STA` and, for a word, `STX`. Both bytes are captured before the first write. Preserve low-to-high order for volatile, overlapping and wrapping destinations. |
| 366 | [Prove writes disjoint from frame storage](../../compiler/src/c99/copy.rs) | Use the [final Z80 RAM map](../../compiler/src/targets/z80/backend/mod.rs) for flat images as well as ROMs. Check every possible destination byte of a store or fill against every protected range. An empty map, a possible wrap or an overlap cannot establish disjointness. Keep the write itself and its ordering. |
| 367 | [Retain Z80 spills across unrelated byte updates](../../compiler/src/targets/z80/backend/stack_spills.rs) | For `LD HL,slot` immediately followed by `INC (HL)` or `DEC (HL)`, resolve the exact frame byte. Allow a live spill to cross the update only if the byte misses every byte of the spill. A label, an unknown pointer or an alias blocks the change. |
| 368 | [Compare unsigned Z80 words by borrow](../../compiler/src/targets/z80/backend/mod.rs) | When only the final borrow matters, subtract the low bytes in A, load H without disturbing carry and subtract the high bytes with `SBC`. This preserves HL and works with a register pair or an immediate bound. |
| 369 | [Branch on unequal low bytes](../../compiler/src/targets/z80/backend/mod.rs) | For equality or inequality of two variable words, first load both operands completely. Compare L with E and take the unequal path immediately on a mismatch. Otherwise compare H with D. Both pairs survive either branch. |
| 370 | [Combine constant word displacements](../../compiler/src/targets/z80/backend/mod.rs) | Represent a larger constant subtraction as addition of its 16-bit modular negative. Keep the offset whole until it can cancel or fold into an address. Small steps still use `INC HL` or `DEC HL`. |
| 371 | [Adjust only H for whole pages](../../compiler/src/targets/z80/backend/compact.rs) | After folding, a numeric multiple of 256 leaves L unchanged. Use `INC H` or `DEC H` for one page, or add to H through a free A. Require dead flags and a dead temporary pair. Leave symbolic displacements available for relocation. |

For example, when the branch needs only the unsigned less-than result
of `HL < DE`, the Z80 can keep both inputs intact in 16 T-states.

```asm
    ld a,l
    sub e
    ld a,h      ; LD preserves the low-byte borrow
    sbc a,d     ; carry now means HL < DE
```

This count excludes loading the pairs and branching. Testing the final
zero flag would be wrong for word equality. If the high bytes cancel,
the low bytes can still differ.

The [6502 execution tests](../../compiler/tests/addressing_bounds.rs) cover
long branches, the final index, overlapping returns and a result used
again. The [Z80 execution tests](../../compiler/tests/z80_arithmetic.rs)
check word boundaries, low-byte borrow and reuse of the original operands.
See the [same-source measurements](BENCHMARKS.md#same-source-checks) for
the effects of these changes on linked programs.

Run the execution tests from the repository root.

```sh
cargo test --release --locked --manifest-path compiler/Cargo.toml --test addressing_bounds --test z80_arithmetic
```

</details>

## Measuring a change

Start with the same C, target, entry points and linker layout. Compare
`-O1` with `-O0` to see the overall effect. To isolate one choice, keep
`-O1` and change one [compiler option](../../compiler/src/main.rs). For example,
`--no-register-allocation` works across the native targets.
Use `--no-zp-frames` for linked 6502 and 65816 builds or
`--no-indexed-trials` for the Z80 IX comparison.

Use `--link --stats` to measure the image, then replay the same input on
both builds. Check output, peak time, stack and RAM as well as mean time.
A change in layout can alter page crossings and branch costs elsewhere.
