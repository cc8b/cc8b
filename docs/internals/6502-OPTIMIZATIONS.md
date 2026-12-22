# 6502 and 65816 optimization checklist

Track each [Z80](../../compiler/src/targets/z80/backend) opportunity on both
the NMOS 6502 and native W65C816. Rank candidates by repeated cost in linked
programs. The record and packed-add measurements cover the 6502 only.

## Where to implement and measure

Both targets use [`emit_layout`](../../compiler/src/targets/mos6502/backend/mod.rs)
for byte instruction selection, static frames, register allocation, call
preservation and outlining. File names below refer to that shared backend.
Keep loop proofs and register lifetimes there. The
[65816 selector](../../compiler/src/targets/w65816/mod.rs) then uses liveness
to choose native instructions and accumulator widths. Measure the final
image for each CPU before marking an item complete.

| Shared work | NMOS 6502 checks | Native 65816 checks |
| --- | --- | --- |
| Record indexing and searches | Count page crossings and guard against extra indexed reads of device memory. | Compare against the existing constant multiply in `w65816/scale.rs`. Prove near accesses stay in bank zero or retain explicit 16-bit wraparound. |
| Skipped records and private calls | Count zero-page and absolute spills separately. Verify X and Y against `call_preservation.rs`. | Check the same register lifetimes after `w65816/width.rs`. Count `REP` and `SEP` and require M=X=1 at labels, calls and returns. |
| Outlining, frame layout and dispatch | Charge branch page penalties, stack depth and any loss of zero-page placement. | Recount final bytes and cycles after native branch selection. A new call can break a sequence of wide operations. |

## In priority order

- [ ] **Reuse the scaled index across fields of one record.** See
  [Z80 address reuse](../../compiler/src/targets/z80/backend/recompute.rs)
  and the [typed expression pass](../../compiler/src/targets/z80/cse.rs). In
  `addressing.rs`, `AddressFacts::indexed` already folds constant field offsets.
  Share one proven byte product in Y or a private snapshot across accesses.
  Preserve each load and store in order. Stop at index changes, unproved
  writes, calls, volatile accesses or joins. Check offsets 255 and 256,
  page crossings and aliasing in [addressing_bounds.rs](../../compiler/tests/addressing_bounds.rs).
- [ ] **Fold fixed page bases into scaled byte indices.** Compare indexed
  addressing with seeding the high byte of a zero-page pointer before
  ASL and ROL. Preserve every low-byte carry as in the
  [Z80 fold](../../compiler/src/targets/z80/backend/compact.rs). Test all
  256 indices, page crossings, live N/Z/C, 16-bit wrap and relocations.
  On 65816 compare a native word shift and verify the data bank.
- [ ] **Keep the pointer for a short sequence of field reads.** The
  [Z80 pass](../../compiler/src/targets/z80/backend/walk.rs) walks HL
  instead of copying the pointer into IX. Check whether the shared backend
  can keep a zero-page pointer and step Y between indirect loads. Include
  descending offsets, repeated fields and the cost of preserving live Y,
  N and Z. Reject extra device reads and wraparound at an 8-bit offset
  boundary. On the 65816, verify the index width and data bank after
  instruction selection. After a field test, price the change from the
  offset already in Y on fallthrough. Recheck when moving a private spill
  exposes a redundant pointer reload. Stop at unknown writes or joins.
- [ ] **Reuse a running address for displaced stores.** The
  [Z80 address pass](../../compiler/src/targets/z80/backend/recompute.rs)
  folds repeated saves of an index into differences between offsets of
  the same object. On both MOS targets try a single zero-page base with
  changes to Y, or several absolute operands sharing one index. Preserve
  flags, relocation identity and bus order. Include descending strides
  and page and bank boundaries.
- [ ] **Extract a byte across a word boundary.** When a constant shift
  feeds only a byte cast, the [Z80 selection](../../compiler/src/targets/z80/backend/cast.rs)
  needs just two source bytes. Compare carry propagation with shifting
  the two pieces separately on 6502. On 65816 include the cost of changing
  accumulator width. Check signed operands, boolean casts and concurrent
  uses of the full result against the [execution tests](../../compiler/tests/z80_native.rs).
- [ ] **Defer field reads until a short-circuit test needs them.**
  Look for a private predicate whose first comparison rejects most
  records. Try inlining the predicate and moving the remaining ordinary
  field loads into the second comparison. Require a valid unchanged
  address and no intervening alias, side effect or device access.
  Compare the extra branch and pointer reloads with eager argument
  setup. In the Donkey Kong replay only 6,196 of 60,058 Y tests reach
  X. Splitting the predicate in C saved 115 clocks per active update on
  6502 and 203 on 65816, but cost 32 on Z80. Measure both hit rates and
  code growth on each target before choosing a lowering.
- [ ] **Advance the offset in counted record loops.** A 32-row sum of
  `p->a + p->b` with `p = &rows[i]` still computes `7*i` on each iteration.
  Adapt Z80 `stride.rs` to compare a running byte offset with recomputation
  and a full pointer. Prove the loop guard and all backedges. Test zero
  trips, early exits, wraparound and any live final index.
- [ ] **Keep the cursor live when a record is skipped.** The
  [Z80 scan pass](../../compiler/src/targets/z80/backend/loop_spills.rs)
  moves private saves and reloads onto the path that processes the record.
  Look for loops where an indexed load and mask leave X or Y intact.
  Test byte guards against zero and one as well as single-bit masks.
  On both CPUs, LDA followed by BEQ can test zero directly. For a test
  against one, price CMP and prove that the changed carry flag is dead.
  Keep a single read even when the guard accesses a device.
  If the cursor advances before the test, keep that increment on both paths.
  Move only private spills past the test. Check the first and last records,
  early returns, aliases, live flags and the final index. Compare ordered
  reads and cycles for all 65,536 activity masks of a 16-record scan.
- [ ] **Use the zero flag to test the end of a counted scan.** Compare
  an ordinary increment and bound test with starting at the negative
  bound and incrementing to zero. Prove the exact trip count, the width
  of the increment and the required exit state. A private counter may
  keep the adjusted value only if every user of the original index is
  known and gets the original value. Check aliases, calls, live flags
  and all exits. Price the conversion separately for sparse and dense
  lists. Converting in both directions on every active record can cost
  more than the removed comparison. The
  [Z80 implementation](../../compiler/src/targets/z80/backend/loop_spills.rs)
  folds the adjustment into an existing offset or recovers the index
  at a return. For 6502, test INX/INY with BNE and indexed addressing
  separately. An adjusted base can add page crossings. On the 65816,
  prove the index width at every increment and check bank boundaries.
  Include first-record hits where setup costs dominate, wraparound
  offsets, early exits and the last value visible to a caller.
- [ ] **Give a hot byte another chance after splitting a loop.** In
  `register_promotion.rs`, use repeated accesses to break size ties. Try
  allocating X or Y again after the record guard shortens a counter's
  lifetime. If argument setup uses the register temporarily, delay the
  transfer from A until the last conflicting use. Check N and Z, argument
  reads and callee writes. Include loops whose pointer already stays in
  registers. Price the resulting code after allocating the shorter
  lifetime. Measure both skipped and active records against
  the [Z80 scan test](../../compiler/tests/z80_promotion.rs).
- [ ] **Track the value a callee leaves in a register.** Extend
  `call_preservation.rs` to distinguish an untouched register from a known
  copy of an input on every return. For example, if a callee copies A into
  Y, prove that every exit retains that byte before reusing it as an
  offset. Check aliases, nested calls, tail exits and 65816 width changes.
  See the [Z80 pointer proof](../../compiler/src/targets/z80/backend/hot_words.rs).
  Measure changes in a helper together with its callers. In a Z80
  experiment, freeing C in an unsigned comparison made the caller choose
  a smaller loop that reloaded its cursor even on skipped records.
- [ ] **Save an index only on paths that overwrite it.** Use the same
  private lifetime proof for register promotion and call preservation as
  the [Z80 stack pass](../../compiler/src/targets/z80/backend/stack_spills.rs).
  Compare a zero-page save with transfers through A on NMOS 6502. On 65816,
  price PHX/PLX or PHY/PLY using the actual index width. Check N and Z on
  restore, caller arguments, stack depth and every exit. Reject a save
  repeated inside a nested loop. Check successive independent walks as
  well as nested ones. Exercise all 256 masks from the
  [call preservation tests](../../compiler/tests/z80_call_preservation.rs).
- [ ] **Reduce address arithmetic in searches over parallel byte arrays.**
  Try one running X or Y index with a fixed base per array in `addressing.rs`.
  Prove the bounds of every array separately. Keep short-circuit reads in
  order and stop on the first match. Test empty ranges, duplicate matches,
  misses, a match at the last byte and a live exit index. Check offsets
  255 and 256 before replacing a word offset with a byte. The
  [Z80 loop pass](../../compiler/src/targets/z80/backend/recompute.rs)
  keeps a zero-extended index through each backedge. Verify that an 8-bit
  step on the 65816 still wraps at 256 after width selection.
- [ ] **Keep the search index in Y across retries.** The
  [Z80 block search](../../compiler/src/targets/z80/backend/block_search.rs)
  skips mismatches with CPIR. On the 6502 and 65816, try INY and CPY
  with one indexed read per key. Return the index with TYA. Only omit
  the initial bound check when a first iteration is certain. Require
  an invariant base, a private loop entry and a dead or restored Y on
  exit. Check page crossings and both index widths. Measure rare and
  frequent rejections by the secondary test separately.
- [ ] **Shorten conditional zero returns.** Compare branching to a
  shared zero return with branching around a local RTS. An LDA of zero
  preserves carry but changes N and Z. Check which flags the branch and
  continuation read, prove A dead on the continuation and account for
  branch reach and page crossings. On the 65816 check accumulator width.
  Exercise equal operands and both extremes of unsigned byte order.
- [ ] **Fold a temporary into an indexed ALU operand.** Check for a dead
  byte temporary where CMP or another byte operation can read the source
  directly. Preserve the operand order, carry input and all live flags.
  Price page crossings and reject extra device reads. On 65816 verify
  both the accumulator width and the addressing bank. Measure whether a
  freed register removes a spill over the entire loop.
- [ ] **Use the operand already in the accumulator for equality.** For a
  [Z80 comparison](../../compiler/src/targets/z80/backend/compact.rs)
  with only Z live, reversing the comparison can eliminate two transfers.
  Check for the equivalent CMP, CPX or CPY on both targets. Preserve the
  load order, reject live N or C and check the destination register on
  both edges. Confirm operand widths before substituting a 65816 compare.
- [ ] **Compute unsigned byte distance with a single subtraction.** Look
  for a shared subtraction after conditional exchange as in the
  [Z80 fold](../../compiler/src/targets/z80/backend/compact.rs). In binary
  mode, try SEC and SBC, then BCS over `EOR #$ff` and `ADC #1`. The
  borrow path enters ADC with carry clear. Prove the operand and scratch
  lifetimes, preserve ordered reads and reject live carry or overflow.
  Verify M=1 on the 65816. Test all byte pairs, including differences
  above 127, and compare both branch costs.
- [ ] **Reuse a known zero accumulator on a taken branch.** A BEQ can
  remove LDA #0 only if Z describes the whole active accumulator and
  all live output flags agree. Reject other incoming paths, fallthrough,
  address-taken labels and Z from unrelated instructions such as BIT.
  Check widths across REP and SEP. See the
  [Z80 edge checks](../../compiler/src/targets/z80/backend/flags.rs).
- [ ] **Price repeated subroutine calls in the outliner.** Use the
  [shared planner](../../compiler/src/outline.rs) to decline low savings
  before reserving overlapping sites. A near JSR and RTS cost 12 cycles
  together on both CPUs. Price each extra round trip, including calls
  outside loops. Apply the same cost when a later pass shares a suffix.
  Count incoming calls and tail jumps to ordinary C functions as well
  as extracted helpers. Use one level of callers to avoid expanding the
  call graph recursively. Test a shared address calculation that ends in
  an extra load, with a shorter returning helper available as a donor.
  Measure backedges, tail jumps, zero-page access and page crossings on
  actual links before choosing a threshold. For equal placement scores,
  prefer the alternative with fewer transfers, as in the
  [Z80 restart allocator](../../compiler/src/targets/z80/backend/rom.rs).
  Compare whole sequences with single instructions and reprice the
  surviving sites after every overlapping selection. Apply the loop and
  caller estimates at final placement too. Price the 6502 or 65816 call
  form and any bank transition using the actual linked instructions.
- [ ] **Keep inexpensive comparisons close to their branches.** Measure
  CMP, CPX, CPY and BIT followed by a conditional branch before extracting
  a helper. Apply the same check to suffix sharing. Compare the saved
  bytes with the size of the tests at all split sites, as in the
  [Z80 outliner](../../compiler/src/targets/z80/backend/outline.rs).
  Check 65816 operand widths and count any additional mode changes.
- [ ] **Evaluate argument placement across the caller and callee.** Price
  both sides of private calls in `abi.rs`, including any extra moves needed
  to free X or Y for indexing. Keep the public calling convention fixed.
  In Z80 experiments a register order that saved 20 bytes on tile routines
  cost 62 bytes on movement and collision routines. Compare complete links
  before adopting a different order.
- [ ] **Split independent register lifetimes across blocks.** `register_alloc.rs`
  handles local ranges. `register_promotion.rs` groups all references to one
  frame byte. Count rejected promotions where separate reaching definitions
  could use X and Y independently, as in Z80 `webs.rs`. Join definitions
  reaching a common read. Check entry values, loop backedges and call clobbers.
- [ ] **Measure frame placement opportunities before outlining.** Count
  repeated cold sequences that differ only by a frame displacement. If
  material, try Z80 `share_frames.rs` placement hints in `mod.rs::layout_frames`.
  Recompile with disjoint active frames and require exact operands in
  `outline.rs`. Check for new zero-page spills and compare final ROM and stack use.
- [ ] **Count dense switches with nearby targets.** `switch.rs` emits low
  and high address tables. Compare Z80 `relative_table.rs` with byte offsets
  from one base. Charge the extra address arithmetic against one byte per
  entry. Recheck all spans after placement and test page crossings, flags
  and every indirect successor.
- [ ] **Use the stack for a final single-use accumulator spill.** Compare
  absolute `STA / LDA` at 6 bytes and 8 cycles with `PHA / PLA` at 2 bytes
  and 7 cycles. A zero-page pair already takes 6 cycles. Require a private
  cell, a single entry and exit, balanced nesting and no stack observers.
  Preserve N and Z. Recheck `outline.rs::stack_required` with IRQ headroom.

## Record access probe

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
`p->` for each field. The direct form scales six times. Outlining moves
the multiply into a helper called six times. The pointer form scales once.

| Source | CODE bytes | Cycles | CODE with `--outline` | Cycles with `--outline` |
| --- | ---: | ---: | ---: | ---: |
| Direct fields | 107 | 173 | 86 | 245 |
| Local pointer | 65 | 107 | 65 | 107 |

py65 ran each image for all 256 input bytes with rows at `$0200` and code
at `$0300`. Each run checked all 224 array bytes and the return stack pointer.
Cycles include `RTS`. These figures compare two ways to write the same C
operation. A compiler change still needs a separate before-and-after test.

The Donkey Kong Jr. production wrapper provides a larger test. With one
local pointer per active record in eight routines, the same 6502 compiler
linked 30,683 bytes versus 33,704 for repeated subscripts. Both links kept
759 constant bytes, 1,832 BSS bytes and 156 bytes of zero page. All 37,828
host snapshots matched. Mean campaign play cost fell from 20,241 to 12,227
cycles over 18,271 ticks. Power-on grew by 446 cycles from page crossings.
Use both source forms when testing the pass. Check the cost of initialization
as well as gameplay and retain the original access order.

## Guarded record scan baseline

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

The 6502 advances Y for the four adjacent byte reads. The 65816
recomputes the address four times, switching accumulator width before
and after each addition. Try retaining the indexed reads through native
width selection. On both CPUs the four arguments still pass through
private slots before copying to the callee. Check aliasing, ordered reads
and every exit from the scan before forwarding them directly.

## Parallel array search baseline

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
fixture are absent. The 6502 and 65816 already use indexed loads. They
reload Y before each coordinate and increment a memory slot on a miss.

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

## Two-coordinate bounds test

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

## Already covered on 6502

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
