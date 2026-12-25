# 6502 and 65816 optimization checklist

This log follows optimizations from the [Z80 backend](../../compiler/src/targets/z80/backend)
to the NMOS 6502 and native W65C816. The regression measurements use the same
C and inputs on each compiler revision. The [experiments](#experiments-kept-out-of-the-backend)
section records why some approaches remain outside the compiler.

## Where to implement and measure

Both targets use [`emit_layout`](../../compiler/src/targets/mos6502/backend/mod.rs)
for byte instruction selection, static frames, register allocation, call
preservation and outlining. File names below refer to that shared backend.
The typed loop proofs are in the C front end. The shared backend uses
them during register allocation and selection. The
[65816 selector](../../compiler/src/targets/w65816/mod.rs) then uses liveness
to choose native instructions and accumulator widths. Measure the final
image separately for each CPU.

| Shared work | NMOS 6502 checks | Native 65816 checks |
| --- | --- | --- |
| Record indexing and searches | Count page crossings and guard against extra indexed reads of device memory. | Compare against the existing constant multiply in `w65816/scale.rs`. Prove near accesses stay in bank zero or retain explicit 16-bit wraparound. |
| Skipped records and private calls | Count zero-page and absolute spills separately. Verify X and Y against `call_preservation.rs`. | Check the same register lifetimes after `w65816/width.rs`. Count `REP` and `SEP` and require M=X=1 at labels, calls and returns. |
| Outlining, frame layout and dispatch | Charge branch page penalties, stack depth and any loss of zero-page placement. | Recount final bytes and cycles after native branch selection. A new call can break a sequence of wide operations. |

## Reproducible comparisons

The table compares the compiler at `24ac07f` and `c5fc678` with identical
C inputs. Each cell gives linked code bytes / mean clocks per call.
The fixture counts are independent of any particular game replay.

| Operation | 6502 before | 6502 after | 65816 before | 65816 after |
| --- | ---: | ---: | ---: | ---: |
| Two updates of a seven-byte record | 107 / 173 | 42 / 68 | 107 / 173 | 42 / 68 |
| Guarded scan, 23-byte stride | 124 / 3,824 | 81 / 899 | 113 / 3,774 | 75 / 851 |
| Guarded scan, 16-byte stride | 103 / 1,455 | 81 / 894 | 92 / 1,405 | 75 / 846 |
| First accepted match in three arrays | 65 / 659.68 | 48 / 395.36 | 61 / 657.68 | 48 / 395.36 |
| First accepted task among 16 records | 166 / 1,359.06 | 134 / 975.08 | 206 / 1,787.86 | 132 / 973.08 |

The [field test](../../compiler/tests/support/record_fields.rs) tries every
byte index. The [scan](../../compiler/tests/support/record_scan.rs) and
[search](../../compiler/tests/support/parallel_search.rs) each exercise
65,536 cases. Both runners check the results and ordered memory accesses.
The search peak fell from 704 and 702 clocks to 430 on both CPUs.
The separate [task selector](../../compiler/tests/fixtures/task_selection.c)
calls a four-argument predicate and returns early on a hit. Its
[test harness](../../compiler/tests/support/task_selection.rs) checks every
activity mask and the ordered reads through the first hit. Peak cost fell
from 2,605 to 1,858 clocks on 6502 and from 3,612 to 1,856 on 65816.

The [nested call test](../../compiler/tests/fixtures/record_arguments.c)
also compares a computed subscript with an explicit pointer increment.
The first and last record starts are 255 bytes apart. The final field
is 271 bytes from the first record. Both loop forms have identical costs
on each target. The totals include 256 calls and all their nested calls.

| Frame layout | Linked bytes | Total clocks |
| --- | ---: | ---: |
| 6502 zero page | 122 | 321,185 |
| 6502 main RAM | 152 | 365,107 |
| 65816 direct page | 121 | 321,185 |

Run the current regression checks from the repository root with the
6502 assembler and linker on PATH.

```sh
cargo test --locked --manifest-path compiler/Cargo.toml --test addressing_bounds --release -- --nocapture
cargo build --locked --manifest-path compiler/Cargo.toml --release --bin cc8b
CC8B="$PWD/compiler/target/release/cc8b" cargo test --locked --manifest-path tools/k2/Cargo.toml --release --test compiler -- --ignored --nocapture
```

For a historical comparison use the same test sources with both compiler
builds. Record costs before applying today's size and cycle ceilings. Keep
all result, access, stack and status checks enabled. The 6502 harness links
the Rust library directly. The 65816 harness uses the executable in `CC8B`.

## Porting status

### Addressing and loops

- [x] **Scaled record fields.** Share the product across reads and writes.
  [Scaled addressing](../../compiler/src/targets/mos6502/backend/addressing/scaled.rs)
  keeps a bounded byte in Y and accounts for the ninth product bit.
  The proof covers each field's full width, including page crossings.
  Choose between stepping Y and reloading it by looking at actual field
  displacements in access order, including gaps and backward steps.
- [x] **Displaced stores and indirect reads.** Use fixed operands with a
  common index or a zero-page pointer and a bounded Y displacement.
  Prove the two pointer bytes independently of the object they address.
  The [indirect-index fixture](../../compiler/tests/fixtures/indirect_index.c)
  checks access order and the boundary between a byte and a word offset.
- [x] **Copy and fill cursors.** Use a running address for bounded buffer
  walks and forward parameter copies. Preserve overlapping forward-copy
  semantics. A counter that can be zero must retain the pretest.
- [x] **Counted record loops.** The shared [walk analysis](../../compiler/src/c99/stride.rs)
  identifies the induction variable and the only update. The MOS
  [stride selector](../../compiler/src/targets/mos6502/backend/stride.rs)
  prices a pointer and a byte offset with the same loop exits. An
  [explicit cursor](../../compiler/src/c99/copy/induction.rs) can use
  the same byte update when all observations lie inside its proven range.
  Seed the offset once and advance at entry to each executed trip. Keep
  the full pointer for a guard or exit that observes the final value.
- [x] **Skipped records and zero-flag termination.** Rotate the test
  only after proving that the loop is entered. Use a biased counter only
  when every read has the original logical value. Keep increments on
  skipped paths. The [loop selector](../../compiler/src/targets/mos6502/backend/register_loops.rs)
  checks the full control flow, observations and flags.
- [x] **Long loop exits and carry.** Recognize a branch over an exit
  jump as well as a short branch. Preserve the exit label and the first
  iteration's carry. A leading `CLC` can move before the loop only if
  every later entry comes from a carry-clear branch. Check the
  [long-loop test](../../compiler/tests/addressing_bounds.rs) for every
  column write and the final index.
- [x] **Repeated definitions of X or Y.** The
  [register allocator](../../compiler/src/targets/mos6502/backend/register_promotion.rs)
  can keep a private byte in the index register when `STA local` is
  followed immediately by `TAX` or `TAY` with no other path into the
  transfer. A second predecessor makes the two values uncertain.
- [x] **Parallel searches and retries.** Consider an X or Y home before
  folding the first index reload, then retry after register forwarding.
  Keep first-match order, early exits and the original byte wraparound.
  Both MOS targets use indexed loads with ordinary branches. Disabling
  the early index pass in the replay added six bytes and about 58 clocks
  per active update on each CPU.
- [x] **Deferred predicate fields.** The [typed pass](../../compiler/src/c99/field_args.rs)
  can delay ordinary fields until the second comparison when the address
  remains valid and the value cannot change. Volatile, unbounded and
  aliasing paths keep the original accesses.

### Byte operations and branches

- [x] **Packing disjoint fields.** The shared [range analysis](../../compiler/src/c99/range.rs)
  can replace a word addition with OR when no bit can be set in both
  operands. For example, `8u * block + (item & 7u)` cannot carry. The
  [packed field tests](../../compiler/tests/fixtures/packed_fields.c)
  exercise both operand orders and a branch that allows bit 3 to overlap.
  That branch still needs the addition.
- [x] **Byte extraction.** Share the two-byte window needed by a narrowed
  constant shift. Preserve other uses of the full result and distinguish
  numeric narrowing from a truth-value conversion. See
  [shift demand](../../compiler/tests/shift_demand.rs).
- [x] **Indexed ALU operands and equality.** The [instruction selector](../../compiler/src/targets/mos6502/backend/register_select.rs)
  can consume a captured operand directly and reuse A for a comparison.
  Reversing the comparison needs dead ordering flags and a dead displaced
  accumulator. The operand may be read only once.
- [x] **Unsigned byte distance.** The [distance pass](../../compiler/src/targets/mos6502/backend/register_distance.rs)
  performs one subtraction, then corrects the borrow path. The execution
  tests cover both input orders and all 65,536 pairs.
- [x] **Conditional returns and known zero.** Final placement can share
  a reachable return. [Register constant propagation](../../compiler/src/targets/mos6502/backend/register_constants.rs)
  tracks known bytes on the equal edge of BEQ or BNE. Other predecessors
  must agree. BIT, flag restores and NMOS decimal arithmetic cannot prove
  that A is zero. Loads still require dead N and Z before deletion.

### Calls, frames and code sharing

- [x] **Adjacent argument loads and result stores.** When the private
  calling convention already uses A or A/X, omit a temporary for a
  single-use direct load before a call or a matching store just after it.
  Check the input and output independently. Keep low-byte-first access
  even when a word wraps at `$FFFF`. The
  [call tests](../../compiler/tests/addressing_bounds.rs) cover overlap,
  volatile order and later uses of the return value.
- [x] **Argument placement.** Capture eligible single-use expressions
  directly in their final argument slots. Recompute the static frames
  before resolving aliases. Preserve public and address-escaped signatures.
  The [private ABI](../../compiler/src/targets/mos6502/backend/abi.rs)
  can pass the last two byte arguments in X and A when the prefix
  stays in memory. This leaves Y available for indexed access.
  The [relative argument pass](../../compiler/src/c99/copy/relative.rs)
  represents an immutable private pointer with one byte only if every
  caller proves the same object and a span of at most 255. A full pointer
  observation reconstructs the word using the relocatable base.
- [x] **Frame placement.** [Pack temporary cells](../../compiler/src/targets/mos6502/backend/frame_slots.rs)
  after register allocation and before binding call operands. Compare
  compact layouts with the aligned spacing that helps outlining. Check
  the final zero-page or direct-page budget. For a flat link, a frame overflow emits
  a warning and places frames in main RAM. `--no-zp-frames` requests main RAM.
- [x] **Preserved registers.** Summarize the [selected callee bodies](../../compiler/src/targets/mos6502/backend/call_preservation.rs) in
  reverse call order. Unknown instructions and writes on any path veto
  preservation. Retaining a value across an indirect access also requires
  an independent proof that the address cannot reach the caller's frame.
  A known argument store can preserve an index and branch facts. The
  proof must exclude both an alias and a clobber of the pointer itself.
- [x] **Repeated calls and predicate splits.** The [call weights](../../compiler/src/targets/call_weights.rs)
  account for loops and direct callers when pricing an extra JSR and
  RTS. Include the cost of separating a comparison from its branch
  when sharing a suffix or extracting a helper.
  Measure after final layout, including the stack and width transitions.


## Experiments kept out of the backend

These were separate trials on a 39,502-update arcade replay with 13,122
active updates. Each delta compares a trial with its own starting build.
Each measured opportunity depends on the surrounding passes.
The individual savings are not additive. The compiler uses proofs for correctness regardless of frequency.

| Approach | Observation and decision |
| --- | --- |
| Inline a profiled byte predicate in a loop before register allocation | An early IR trial lost a byte cursor and introduced pointer spills. Against the same profiles it added 103 bytes and 105.70 clocks on 6502, and 146 bytes and 149.38 clocks on 65816. Test after allocation and charge for longer branches before changing the shared backend. |
| Reuse the zero flag after a byte call | Both default builds had 18 sites where `TAX` or `TAY` followed `JSR` immediately before `BEQ` or `BNE`. The transfers cost a total of 14.06 clocks per active update on each CPU (0.31%). This is an upper bound before proving the index dead and Z consistent with A on every return. Defer a separate pass. |
| Reuse an argument register that still holds a private byte after a call | Applying the Z80 rule in the shared MOS register analysis saved seven bytes and 1.42 clocks per active update on 6502. On 65816 it saved six bytes but cost 0.09 clocks. Keep the existing call summaries and promotion passes. |
| Import an input byte from a different register on return | Only one of 248 observed 6502 call and reload pairs suggested a reuse, worth under two clocks per active update. None of 244 native cases did. Keep the proven unchanged-register rule. |
| Save an index only on clobbering paths | In the scan of unchanged index reloads after calls, the best site cost about 2.6 clocks per active update before paying for a save and restore. Prefer promotion when the callee preserves the index. Reconsider when a hot loop can pay for the save outside the loop. |
| Split unrelated register lifetimes across blocks | A trial grouping definitions by reaching reads saved three bytes and two clocks per active update on 6502. Retain local allocation and the two promotion opportunities. |
| Force identical frame offsets for outlining | Exact matching saved 103 and 124 bytes in size builds but cost 81 and 71 clocks per active update respectively. Keep the compact allocator and charge the actual frame extent. |
| Encode switch destinations relative to a common base | Of five tables, only the six- and eight-entry cases spanned at most 255 bytes. Even before placement constraints the extra address addition leaves little space to recover. Keep the low and high tables. |
| Use `PHA` and `PLA` for a final single-use spill | Only four short, balanced cases qualified. The size trial saved eight bytes on 6502 and seven on 65816. With byte registers and an aligned direct page, a store and load take six clocks against seven for the stack pair. Keep the frame slot. |

## Historical measurements

The following measurements describe earlier builds. Retain their input
distributions and machine assumptions when comparing alternative lowerings.
The tables above give the updated results for the shared MOS fixtures.

### Record access probe

```c
typedef unsigned char u8;
typedef struct { u8 a, b, c, d, e, f, g; } Record;
Record rows[32];
void bench(u8 i) {
    i &= 31;
    rows[i].a = rows[i].b + rows[i].c;
    rows[i].d = rows[i].e + rows[i].f;
}
```

Compile with `--target 6502 --whole-program --link -O1 --no-profile --entry bench`.
For the second source, insert `Record *p = &rows[i];` after masking and use
`p->` for each field. In this baseline the direct form scaled six times. Outlining moved
the multiply into a helper called six times. The pointer form scaled once.

| Source | CODE bytes | Cycles | CODE with `--outline` | Cycles with `--outline` |
| --- | ---: | ---: | ---: | ---: |
| Direct fields | 107 | 173 | 86 | 245 |
| Local pointer | 65 | 107 | 65 | 107 |

py65 ran each image for all 256 input bytes with rows at `$0200` and code
at `$0300`. Each run checked all 224 array bytes and the return stack pointer.
Cycles include `RTS`. These figures compare two ways to write the same C
operation. A compiler change still needs a separate before-and-after test.

A historical Donkey Kong Jr. production build provides a larger test. With one
local pointer per active record in eight routines, the same 6502 compiler
linked 30,683 bytes versus 33,704 for repeated subscripts. Both links kept
759 constant bytes, 1,832 BSS bytes and 156 bytes of zero page. All 37,828
host snapshots matched. Mean campaign play cost fell from 20,241 to 12,227
cycles over 18,271 ticks. Power-on grew by 446 cycles from page crossings.
Use both source forms when testing the pass. Check the cost of initialization
as well as gameplay and retain the original access order.

### Guarded record scan baseline

Use the C selector and input generator in
[`task_selection_preserves_record_reads_and_early_returns`](../../compiler/tests/z80_promotion.rs).
Link `--whole-program --link -O1 --no-profile --entry run` with the
16 records at `$0200` and code at `$0300`. All 65,536 activity masks
returned the expected index or 255 on each CPU. The cycle counts include
the return from `run` and exclude the caller.

| CPU | Linked bytes | Mean clocks | Peak clocks |
| --- | ---: | ---: | ---: |
| Z80 | 112 | 2,468.12 | 5,125 |
| 6502 | 166 | 1,359.06 | 2,605 |
| 65816 | 206 | 1,787.86 | 3,612 |

The earlier 6502 build advanced Y between adjacent reads. The native
build recomputed the address four times, alternating accumulator widths.
Both copied private slots into call arguments. The current tests cover
the same access order after narrowing the cursor and placing arguments.

### Parallel array search baseline

Use [the three-array search](../../compiler/tests/z80_promotion.rs)
(`search_retains_the_key_across_misses_and_matched_records`) with the
same link options and origins as the guarded scan. Sweep all 65,536
key and value pairs. Each image returned the first match or 21.

| CPU | Linked bytes | Mean clocks | Peak clocks |
| --- | ---: | ---: | ---: |
| Z80 with `--no-block-search` | 62 | 1,619.96 | 1,795 |
| Z80 | 75 | 645.87 | 1,030 |
| 6502 | 65 | 659.68 | 704 |
| 65816 | 61 | 657.68 | 702 |

The scalar Z80 loop keeps the key in B and compares against `(HL)`.
CPIR improved 65,532 inputs and cost more on four. Most keys in this
fixture are absent. The baseline MOS builds used indexed loads but reloaded
Y before each coordinate and incremented a memory slot on a miss.

For a second workload, use the 48-byte case from
[`bounded_searches_read_only_the_prefix_through_the_first_accepted_key`](../../compiler/tests/z80_promotion.rs).
Set the minimum to 100. Try all 256 keys and each first accepted index
from 0 through 48 inclusive, with 48 indicating a miss. Give earlier
records weight 99 and the remaining records weight 100. Vary how often
an earlier record matches the key but fails the weight test. Each row
reports mean clocks over 12,544 calls to `run` in mode 2.

| Earlier matching keys | Z80 scalar | Z80 CPIR | 6502 | 65816 |
| --- | ---: | ---: | ---: | ---: |
| None | 1,977.02 | 839.29 | 780.51 | 778.51 |
| Every third, starting at zero | 2,443.31 | 2,279.78 | 872.10 | 870.10 |
| All | 3,321.02 | 4,989.65 | 1,044.51 | 1,042.51 |

If every key matches, the Z80 pays setup again after every rejected
record. A compile-time proof of the loop bounds establishes correctness.
Profitability depends on the data.

### Two-coordinate bounds test

Use the C function and inputs from
[`unsigned_byte_distances_share_the_subtraction_after_c_lowering`](../../compiler/tests/z80_arithmetic.rs)
with the same link options as the record scan. The 65,536 cases exercise
both the early exit and the second coordinate. Each CPU returned the same
answers. The call from the harness is excluded on all three CPUs.

| CPU | Bytes | Mean clocks | Peak | Bytes with `--outline` | Mean clocks | Peak |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Z80 | 51 | 198.58 | 222 | 46 | 164.55 | 183 |
| 6502 | 92 | 100.37 | 112 | 88 | 100.37 | 112 |
| 65816 | 90 | 100.37 | 112 | 86 | 100.37 | 112 |

On Z80, folding a load into SUB before removing redundant reads prevented
inlining. Check both configurations when evaluating a change to pass order.
Compare clocks within each CPU since clock rates and bus timing differ.

## Related 6502 passes

- [x] `register_flow.rs` and `register_pairs.rs` handle private byte pairs.
  `register_transfers.rs` removes redundant register round trips.
- [x] `outline.rs` shares cold call setup and blocks with internal calls,
  folds terminal calls and checks emitted stack depth. An earlier link-only
  trial with 13 groups and 113 sites reduced CODE from 24,862 to 24,687 bytes.
- [x] `finish.rs` handles common loads across carry or overflow tests,
  jump threading and known short branches. `finish/placement.rs` orders
  whole routines for tail fallthrough.
- [x] `switch.rs` and [dispatch.rs](../../compiler/src/dispatch.rs) share
  a return path for eligible handlers in closed, cold switch tables.

## Packed-add reference

For two byte pairs in absolute RAM, read both left fields, then both right
fields, then write the two outputs. Each sum wraps independently. This
straight-line reference assumes X and Y are free and decimal mode is clear.

```asm
    lda left
    ldx left+1
    clc
    adc right
    tay
    txa
    clc
    adc right+1
    sty out
    sta out+1
    rts
```

| Kernel including return | Bytes | Instructions | Cycles |
| --- | ---: | ---: | ---: |
| Original experiment before pair fusion | 45 | 21 | 70 |
| Pair fusion and handwritten reference | 23 | 11 | 38 |

[register_pairs.rs](../../compiler/tests/register_pairs.rs) checks the
generated bytes against the reference and exercises 65,536 input pairs,
including flags and ordered reads and writes.

## Acceptance checks

Use the same C, inputs and host oracle for `--target 6502` and `--target 65816`.
Run each linked image on its own CPU model. Extend the
[6502 tests](../../compiler/tests/register_promotion.rs) and run them through
Cargo. Use `make test-k2` for the [65816 execution tests](../../tools/k2/tests/compiler.rs).
Require matching results, observable access order and ABI exit state. Include
[near-pointer boundary cases](../../tools/k2/tests/compiler/near.rs) and
keep explicit [far byte accesses](../../tools/k2/tests/compiler/far.rs) ordered.

For each CPU, compare output with the pass disabled, enabled without
outlining, size-first and with a freshly trained target profile. Count final
linked bytes, static instructions, dynamic instructions, cycles including
page crossings, peak stack and RAM. Compare host snapshots, input traces,
all memory guards and interrupt-driven timing on the target. Retain only
[profile hints that change the release assembly](CODEGEN.md#training-an-embedded-profile).
