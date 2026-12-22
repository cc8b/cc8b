# How cc8b selects machine instructions

These notes trace the original [6502 kernel](../tools/CC8B.md) optimizations
and the [Z80 backend](../tools/Z80.md) for whole programs. For the shared
stages and the order of the passes, see the [pipeline](PIPELINE.md).
Measurements below describe specific revisions of the compiler.

## Shared decisions and measurement

Both whole-program backends normalize ordered comparisons after evaluating
the C operands. For example, `x <= 0x11ff` and `0x11ff >= x` compare the high
byte of a 16-bit unsigned `x` against `0x12`. At the largest representable
threshold the compiler reverses the operands to avoid incrementing the bound.
Signed comparisons bias the high byte. Volatile reads keep their original order.

The C front end adds the offsets of consecutive embedded fields before
emitting address arithmetic. For `p->cell.sample` both targets get one
displacement from `p`. Each `->` starts a new pointer base, so
`link->target->cell.sample` still loads `target` once. Each field inherits
its containing object's qualifiers.

An active [profile](../tools/CC8B.md#embedded-profiles) or `--outline`
enables outlining. After register and branch selection, the pass ranks runs
of up to 32 instructions by net byte savings, accounting for each call, shared body,
return and removable terminal return. Overlaps are removed before committing
a group. Each CPU supplies its own eligibility rules and stack checks.

Use three measures for each candidate.

1. Count encoded bytes, including required helpers and dispatch data.
2. Count static instructions separately from dynamic instructions executed.
3. Compare cycles on the same inputs. Include taken paths, page penalties,
   block repeats, helper calls and returns. Use T-states for the Z80. Convert
   to elapsed time with each target's clock and account for system stalls.

A smaller program can execute more instructions per frame. The
[`outline_cost` test](../../compiler/tests/outline_cost.rs) runs four entry
points on every byte value and checks the order of volatile accesses. In
this fixture each outlined path calls a shared leaf and jumps to a shared
return sequence. These totals include all 1,024 calls.

| CPU | CODE bytes, default → outlined | Instructions executed | CPU time |
| --- | ---: | ---: | ---: |
| 6502 | 124 → 82 | 10,240 → 13,312 | 37,196 → 52,556 cycles |
| Z80 | 184 → 97 | 15,360 → 18,432 | 179,836 → 217,724 T-states |

Each call executes three extra instructions on either CPU. The time cost
is 15 cycles on the 6502 and 37 T-states on the Z80. Run
`cargo test --release --manifest-path compiler/Cargo.toml --test outline_cost -- --nocapture`
to repeat the measurement. The separate `ordered_bounds` test checks branch
decisions and materialized values against host C compilers.

### Training an embedded profile

The compiler consumes a [small YAML comment](../tools/CC8B.md#embedded-profiles).
The default balances code size against measured execution time. A target's
list protects its expensive paths from extra calls while allowing sharing
elsewhere. The trainer uses a coverage heuristic. It cannot guarantee a frame
deadline or the globally smallest binary. Train offline for each CPU.

1. Build with `--no-profile` and omit `--outline` to keep previous hints
   out of the training run. Replay a fixed representative input.
   Sum time at executed instruction addresses by owning function. Charge
   each callee its own instructions and count every loop iteration. Exclude
   the test harness. Give `eightbit_c::profile::Profile::train` one
   `(&str, u64)` pair per reachable function with its name and exclusive
   cycles or T-states.
2. Training selects the largest contributors until they cover at least 80%
   of measured time by default, including all ties at the cutoff.
   `Profile::train_for_coverage` and the offline trainer's `--coverage N`
   accept whole percentages from 1 to 100. This supplies a starting point.
   Compare the resulting image with ordinary size and speed
   builds on the same inputs. Verify outputs, peak time and space limits.
3. Call `Profile::reduce` with a closure that renders the complete assembly
   for each proposed profile. Enable outlining and use the backend's
   `emit_with_profile`. On Z80, trials can also clone the same unoutlined
   `NativeOutput` and call `outlined`. A change in one function can affect
   sharing elsewhere. Reduction drops names in sorted order when assembly
   stays identical and repeats until no single name can be dropped.
   This local test provides no guarantee of a globally shortest list.
4. Copy the winning `profile.yaml(target)` text into the comment. Rebuild
   from that source alone and compare the linked bytes with the chosen
   image. Recheck on a separate input trace before accepting the change.

### Interpreting branch costs

[`profile::control::report`](../../compiler/src/profile/control.rs) emits
separate diagnostic YAML keyed by executed branch addresses. It counts
direct branches and jumps, including Z80 `DJNZ` and repeated `LDIR`/`LDDR`
steps. Calls, returns and indirect transfers have no rows. `self_cycles`
is the time spent on the instruction itself across both outcomes. For
example, a 6502 BNE taken twice across a page and then falling through
costs 4 + 4 + 2 cycles.

A taken backward or self edge within CODE also has `span_instructions` and
`span_cycles`. These sum all observed executions from the destination
through the branch, inclusive. A span can include unrelated entries,
overlap another span or omit callees elsewhere. Use it to locate expensive
loops. Never add span totals together to estimate runtime. Keep these
address-dependent measurements with the exact binary they describe.

## Consecutive byte transfers

The [whole-program loop selector](../../compiler/src/c99/byte_loop.rs) checks
the unsigned bounds, induction variable, address expressions, memory effects,
object extents and control-flow edges before either backend skips a loop.
It restores the final counter if used. A forward overlapping copy can read
bytes it just wrote, so preserving direction matters. On 6502 only disjoint
copies or fills of up to 128 bytes can count down with `DEX / BPL`. A fixed
volatile output port always gets exactly one unindexed store per iteration.
A sequence of writes to one port cannot become a block copy.

For `for (i = 0u; i < 16u; ++i) dst[i] = src[i];` with a local byte index
and disjoint arrays, [the test](../../compiler/tests/byte_loop.rs) compares
linked machine bytes with hand encodings. Costs include the return and
assume no page crossings.

| CPU | Code bytes | Executed instructions | Time |
| --- | ---: | ---: | ---: |
| 6502 indexed loop | 12 | 66 | 231 cycles |
| Z80 block transfer | 12 | 20 | 371 T-states |

The [video memory operations](../tools/CC8B.md#video-memory-transfers)
preserve argument snapshots and block memory forwarding across a transfer.
The X16 backend selects an absolute indexed load for a known buffer or a
zero-page indirect load for a runtime pointer. Constant-size copies compare
Y with the byte count. Variable-size copies count down in X while Y walks
the source. Fills reuse the accumulator. A single byte needs no loop.

For word subscripts, both backends can fold a constant bias into the linked
base address. The 6502 can compute a single-use address directly in zero
page. The Z80 can eliminate a second register-pair operation when the old
pair and flags are dead. See the [6502](../../compiler/tests/relocated_index.rs)
and [Z80](../../compiler/tests/z80_combine.rs) comparisons.

## 6502

See the [6502 optimization checklist](6502-OPTIMIZATIONS.md) for measured
follow-ups to the Z80 passes.

The current passes establish a correctness baseline: constant folding, typed
common-expression elimination, dead-value elimination, low-byte-demand narrowing,
and bounded scratch reuse. Narrowing only applies when every live consumer
discards the upper byte; shifts and shared high-bit uses remain conservative.
Optimization must preserve the result for every defined source input.
The target-independent IR allows these proofs and tests to be reused by Z80.

The CFG path adds executable-edge constant propagation, branch folding, local
value forwarding, same-type SSA copy propagation, dead locals/values,
linear-block merging, and bounded inlining.
A verifier checks types and dominance before and after the pipeline. Liveness
across branches and loop back edges controls reuse of temporary zero-page slots.
These are initial passes; full loop optimization and alias analysis are pending.

The separate structured assembly stage tracks registers, flags, private memory,
and control effects. Initial rules remove duplicate decimal clears, duplicate
private stores, and redundant private reloads only when their N/Z flag effects
are unobservable. Instructions are optimized before assembly text is emitted.
Register-constant tracking also removes redundant immediate loads when their
N/Z effects are equivalent or dead, and uses one-byte X/Y steps for proven
adjacent constants. Those register facts stop at control-flow boundaries;
memory accesses are never removed by those rules.

A separate bounded carry analysis follows branches and loops to remove `CLC`
or `SEC` only when every incoming path already supplies that flag value.
`BCC`/`BCS` refine each edge, and byte comparisons with zero prove carry set.
Function entries and calls supply unknown carry; arithmetic, shifts and `PLP`
discard carry facts. The analysis reaches a fixed point before rewriting, so a
loop backedge cannot justify removing a setup needed on the first iteration.
Ambiguous control flow stays unchanged. It does not yet infer carry from
register ranges. See [compiler/examples/carry_kernels.c](../../compiler/examples/carry_kernels.c), also
available in the local explorer as **Carry across branches**.

Optimized memory lowering reuses existing address slots and returns single-use
terminal reads directly in A/X. Dynamic word returns preserve read order with
one balanced hardware-stack byte. All six measured memory kernels now match
the independent hand-written routines in bytes, cycles, and scratch.

Bounded instruction selection compares alternative accumulator expression plans,
evaluation orders, and direct word-register sequences. Byte multiplication by a
constant searches the finite coefficient ring for double/add/subtract sequences.
Word constants use bounded binary/signed-digit chains, with fused multiply/add
and byte-only plans for multiples of 256. Variable word products keep the low
accumulator in A, and word shifts keep one half in A and one in scratch. These
are competing pure-scalar candidates; byte truncations remain barriers, and
unsupported expression shapes keep the generic lowering.
Candidates retain C conversion and carry semantics. Size and speed selection
are separate objectives, and the generic lowering remains available for tests.

The same scalar selector also supplies alternatives for individual arithmetic
instructions inside CFG functions. Each instruction reads its already stored
operands at its original execution point, so branches, assertions, local writes
and device effects keep their ordering. Temporary storage and internal labels
are relocated for each fragment; result stores count toward its cost. Separate
size/speed choices produce whole-function candidates, which compete after final
machine optimization. This extends coefficient chains and register-based
products/shifts into general branches and loops. Those instruction-local plans
do not fuse expressions or keep arbitrary values in registers across blocks.
See [compiler/examples/cfg_expressions.c](../../compiler/examples/cfg_expressions.c) for gated arithmetic
and a shared value that must survive a selected product.

A bounded pure-branching candidate handles byte-returning functions without
memory effects or loops. It preserves typed expression snapshots through local
assignments and joins, then selects each complete return expression. Direct
byte comparisons keep their value in A, and branch carry feeds arithmetic.
This reduces `add_below` and `subtract_at_least` from 53 to 9 bytes with no
scratch; guarded addition/subtraction matches the 12-byte handwritten routine.
Unsupported predicates, guards, effects and oversized paths retain the existing
lowering. This is not yet general register allocation for arbitrary CFGs.

Canonical byte-counted loops can also keep a zero-initialized word sum in A/X
when the increment is an invariant parameter or constant. `accumulate()` now
uses 20 bytes and no zero-page scratch, with one balanced hardware-stack byte
per iteration. A competing 22-byte plan uses one scratch byte and saves one
cycle per iteration. Both preserve zero-trip behavior and full word wraparound.
The existing size fallback for unknown dynamic timing selects the smaller plan;
the scratch variant remains available as a forced candidate.

The next stages extend control-flow-aware value ranges, bit-demand analysis,
8-bit instruction selection, register/flag reuse, zero-page allocation across
calls, loop specialization, and cost-guided instruction-sequence search. Byte
size and cycle cost are separate objectives. Every target-specific transform
needs differential tests against unoptimized semantics and measured generated
code. No claim of optimal code generation follows from enabling `-O`.

## Z80

- When two private byte allocations save the same number of bytes, the
  [allocator](../../compiler/src/targets/z80/backend/promote.rs) prefers
  the one with more accesses on control-flow cycles. Reachability proves
  an access can repeat. Actual frequency still requires a replay. A copy
  from A can wait until argument setup has finished if A stays unchanged,
  the spill remains private and the chosen register is free at the call
  and throughout the remaining lifetime. Check both argument reads and
  clobbers, including both halves of each pair.
- A counted record loop may need HL for the cursor, a pair for the
  stride and A for the index. When call summaries are available, try
  splitting the spill before allocating a register to the index. A
  [guarded scan](../../compiler/src/targets/z80/backend/loop_spills.rs)
  can then keep all three values live on a skip and shorten the spill
  to the path that processes a record. If a later pass exposes that
  shorter lifetime, retry byte allocation there. The
  [scan test](../../compiler/tests/z80_promotion.rs) compares cycles and
  ordered memory accesses for all 1,024 combinations of tags and hits.
- A private pointer can remain in HL and IX across direct calls. A callee
  that copies its incoming HL into IX on entry and leaves IX untouched
  thereafter establishes a new equality on return. The
  [pointer pass](../../compiler/src/targets/z80/backend/hot_words.rs)
  tracks that separately from register preservation. If IX holds the
  base and survives argument setup and the call, a derived address can
  use an indexed displacement. The signed offset must fit and both
  displaced register values must be dead. A
  [nested-save test](../../compiler/tests/z80_call_preservation.rs)
  saves 14 bytes and 94 T-states with identical public bus accesses.
- Short private spills can keep each byte of a word in a different available
  register. The pass checks physical aliases and interference before removing
  stores. Adjacent pair copies can use a direct load when the original pair
  is dead. A two-byte independent addition fixture matches hand assembly at
  17 bytes, 10 instructions and 86 T-states including return.
- A remaining single-use private spill within one straight-line region can use
  a matched PUSH and POP. Only nested or disjoint pairs qualify. POP AF requires
  dead flags. Absolute addresses that overlap a slot pin the affected bytes.
  Crossing an untracked memory operation or call requires an isolated frame.
  The stack budget includes simultaneous saves along the call graph.
- Flag-neutral register moves can simplify two-way assignments. A guarded
  direct call or tail jump can use a conditional CALL or JP when the bypassed
  instructions have no other entry.
- The outliner compares leaf-only sharing with a second trial that admits
  direct compiled calls. A final call can tail-jump to the callee. Both plans
  respect profile exclusions, dispatch labels and the stack limit. Each
  new CALL/RET pair costs 27 T-states. The Z80
  [outliner](../../compiler/src/targets/z80/backend/outline.rs) and
  [suffix sharing](../../compiler/src/targets/z80/backend/suffix.rs) require
  at least one net byte saved per two additional round trips, rounded up.
  A call inside a local backward branch counts twice. For both ordinary
  C functions and extracted helpers, multiply this estimate by the number
  of direct calls and jumps to the entry, with a minimum of one. A function
  called from three sites therefore needs to save at least two bytes to
  justify one new call outside a loop. This is a one-level estimate of
  repeated cost. It does not predict branch frequencies.
  Tail transfers add no round trip. Rejected runs leave overlapping
  alternatives available.
  If a helper ends with CP or BIT and the caller branches on the result,
  the group must also save at least the sum of those tests' encoded sizes
  at the affected sites. [Restart placement](../../compiler/src/targets/z80/backend/rom.rs)
  keeps those tests and their accumulator loads inline. This also protects
  a load feeding OR A, INC A or DEC A followed by a zero or nonzero branch.
  A new RST/RET costs 21 T-states. A straight-line sequence must fit in
  seven bytes plus RET and cover two original bytes per estimated round
  trip at each site. For example, a loop can share a four-byte address
  calculation but keeps a three-byte load inline. Each replacement has
  one entry and uses no stack-relative or location-dependent operands.
  The allocator rejects overlaps, recalculates savings after each choice
  and reserves two stack bytes for the new leaf calls.
  On equal placement scores, a helper that
  fits directly in the vector takes priority over a jump to an existing
  function, then a newly extracted sequence. Replacing CALL with a
  direct RST saves at least six T-states. A jump through the vector adds
  four. The [link tests](../../compiler/tests/z80_link.rs) check both the
  tied case, a higher-scoring jump and overlapping sequences.
- [Page-aligned bases](../../compiler/src/targets/z80/backend/compact.rs)
  can enter a scaled byte index through H. For example, to form
  `0x6900 + 4 * L`, load H with 0x1a, double HL twice and increment H.
  Every carry out of L reaches H, including when the result spans more
  than one page. The base must be fixed, the scratch pair and flags dead
  and the new sequence smaller and faster than loading and adding a pair.
- [Zero branches](../../compiler/src/targets/z80/backend/flags.rs)
  can skip an XOR A at a private block entry if every incoming edge
  tests OR A and takes the zero branch. Both instructions leave the same
  accumulator and flags on that path. Fallthrough and address uses block
  the change. The [execution tests](../../compiler/tests/z80_combine.rs)
  compare all 256 inputs, including the full flag byte.
- [Short field reads](../../compiler/src/targets/z80/backend/walk.rs)
  can use the pointer already in HL when PUSH HL and POP IX would only
  set up consecutive indexed loads. Both pairs must be dead afterwards.
  For N loads and D total unit steps from offset zero, stepping HL saves
  `3 + 2N − D` bytes and `25 + 12N − 6D` T-states. A size tie saves
  seven T-states. INC HL and DEC HL preserve flags, and the loads
  retain their original order, including repeated and descending fields.
- [Unsigned byte distance](../../compiler/src/targets/z80/backend/compact.rs)
  runs after common suffixes move to their join. A compare, conditional
  swap and subtraction become SUB followed by a branch over NEG when
  there is no borrow. The result is exact even for distances above 127.
  The scratch register must be dead, both branch targets must be private
  and only sign and zero may be live. The
  [execution tests](../../compiler/tests/z80_combine.rs) cover all
  65,536 input pairs and reject alternative entries and flag observers.
  Earlier, [available-load analysis](../../compiler/src/targets/z80/backend/reloads.rs)
  removes redundant ordinary reads before the ALU combiner can turn one
  of them into a memory operand. Doing this in both the caller and the
  inlining trial exposes the same subtraction on both paths. The
  [C regression](../../compiler/tests/z80_arithmetic.rs) checks the
  two-coordinate bounds test at 51 bytes and 222 peak T-states without
  outlining, and 46 bytes and 183 peak T-states with outlining.
- [Guarded record scans](../../compiler/src/targets/z80/backend/loop_spills.rs)
  can keep a byte index in A and a pointer in HL across a bit test or
  a byte comparison against zero or one. Both pre-increment and
  post-increment scans save the index and pointer only on the path that
  processes the record. When the first iteration is certain and the
  stride register pair is available, the loop can test the bound at the
  bottom and retain the stride across skipped records.

  Both loop orders can test a single bit directly in memory. For a byte
  comparison the backend reads the record once into a spare byte register
  outside the stride pair. DEC tests for one. INC followed by DEC tests
  for zero, including when the input is 255. Both paths must discard the
  old accumulator and flags. The scratch register must be dead too.

  For a nonempty increasing byte range, the backend can store
  `i - end` modulo 256 in A and in its private slot. Only the last
  `INC A` sets Z. This removes a seven-clock `CP n` from each completed
  iteration. Starting from zero costs three extra clocks at entry.
  A constant offset absorbs the bias, while returning the index early
  can require a seven-clock addition. Short searches can therefore lose
  time. No record test, call or user-visible memory access is skipped.

  The counter must be private, with no other way into the body or latch.
  The pass checks every use against physical slot aliases and rejects
  changes to live flags, a live exit index or an unrecognized use. It
  rechecks branch reach and total bytes before merging adjacent byte
  transfers. The
  [native scan tests](../../compiler/tests/z80_promotion.rs) exercise all
  65,536 activity masks for a 16-record selector and compare early exits,
  read order, linked size and aggregate cycles.
- [Indexed byte loops](../../compiler/src/targets/z80/backend/recompute.rs)
  can keep a zero-extended index in BC or DE. The loop increments or
  decrements only the low byte, so wraparound keeps the high byte zero.
  Each repeated iteration avoids two loads worth 11 T-states before any
  outlining. The loop needs a single entry, an unchanged high byte and a
  dead low byte on exit. A separate
  [comparison fold](../../compiler/src/targets/z80/backend/compact.rs)
  can reverse CP when only equality is observable and A is dead.
  [Native tests](../../compiler/tests/z80_combine.rs) check both pairs,
  page crossings, early exits, live flags and all byte pairs for equality.
- [Bounded byte searches](../../compiler/src/targets/z80/backend/block_search.rs)
  can use CPIR when an unsigned index starts at zero, steps by one and
  returns the nonzero byte bound on exhaustion. The loop must have one
  entry. CPIR reads through the first matching byte. Its Z flag separates
  a last-byte hit from a miss, even though BC is zero in both cases.
  The first matching index is `bound - 1 - C`.
  A plain pointer scan is selected before the compiler computes register
  preservation because CPIR consumes BC. For a search with a second test,
  the compiler keeps that test and its retry path. It proves that D stays
  zero and that A, HL and flags are dead on a match, restores BC on both
  exits and rechecks relative branch reach. This form requires at least
  eight entries. It runs after layout selection so its setup cost cannot
  bias register allocation toward a loop with spills. Many rejected key
  matches can make repeated setup expensive. Use `--no-block-search` for
  a scalar comparison. The [search tests](../../compiler/tests/z80_promotion.rs)
  compare results and the order of reads, including retries and misses.
- [Conditional zero returns](../../compiler/src/targets/z80/backend/compact.rs)
  can load zero with LD before a conditional RET when the continuation
  discards A. LD preserves the flags that choose the exit. Reversing a
  preceding unsigned comparison also requires a dead temporary and dead
  flags on the continuation. RET C followed by RET Z includes equality
  without incrementing a potentially maximal byte.

- Constant/address rematerialization, conservative temporary RAM liveness
  coloring, call-graph frame overlay, native word register operations, block
  aggregate copies and byte-fill loops. Constant shifts use byte permutations
  and register operations. Comparison branches avoid boolean snapshots.
  Unsigned ordering of two variable 32-bit values uses two `SBC HL,rr`
  instructions. The second subtract consumes the low word's borrow. Only
  carry describes the full result, so equality keeps its own lowering.
  Private snapshot forwarding and dead-store removal use exact compiler-owned
  symbols, never names inferred from user identifiers. Arithmetic helpers are
  emitted only when referenced and use bounded loops.
- Physical-byte-aware register value reuse and CFG dead private-store removal.
  Proven flag liveness and instruction lengths permit DJNZ and relative branches.
  Constant multiplication uses native shifts/adds; actual byte-by-byte widening
  products use an eight-round helper.
- Register/private-memory equalities survive proven branch joins and loop
  backedges. ABI-aware liveness removes dead register writes while protecting
  call arguments, return registers and live flags. Safe partial-pair construction
  reuses known bytes, and widening casts build sign/zero-filled register pairs.
  Unknown memory effects and calls remain conservative barriers.
- Proven nonescaping locals and constant-offset fields participate in private
  register reuse and dead-store removal. Unbounded local-derived accesses pin
  neighboring locals too; public argument records remain externally visible.
- DWORD constant shifts and rotates use DE:HL. Top-bit extraction reads the
  required byte; the general byte-by-byte multiply loop occupies 12 bytes.
- Constant ALU operands and addresses combine into native immediate/direct
  operations with flag-liveness and byte-cost checks. Branch ranges are checked
  after transformations, including the DJNZ boundary.
- [Indirect ALU operands](../../compiler/src/targets/z80/backend/compact.rs)
  let a byte operation read through HL or IX directly when its temporary
  dies there. For example, `LD C,(HL)`, `LD A,B`, `CP C` becomes `LD A,B`,
  `CP (HL)`. This frees C for a loop value and preserves all comparison
  flags. Only an isolated, unpinned private load may cross the operand read.
- Contiguous byte copies use LDIR when address progression is proven. Forward
  copies preserve the original read/write order even under address wrap and
  overlap; aggregate snapshots require proven object bounds and disjointness.
- Runtime pair-offset retention and proven frame isolation preserve eligible
  private snapshots across bounded indirect writes. Whole-program write bounds
  reject numeric/escaped/overwide aliases and unsafe transitive calls.
- [Scaled address reuse](../../compiler/src/targets/z80/backend/recompute.rs)
  identifies repeated word sums from the current values of both operands.
  When HL still points into the same record, the backend can replace a
  second calculation with small increments or decrements. It requires dead
  arithmetic flags, no intervening observation of the removed writes, fewer
  bytes and fewer T-states. User loads and stores keep their original order.
  After a field test, the fallthrough path can reuse HL by combining a
  private pointer reload and subsequent steps into a single displacement.
  Moving a spill into a loop can expose this case, so the backend checks
  again when the scan pass changes the loop.
  Labels and calls end the proof. Disable it with `--no-address-retention`.
- Exact load/update/store sequences select native memory INC/DEC with full
  flag liveness and unchanged bus order. Rotate/store fusion retains outgoing
  carry, and conditional fallthrough/return folding removes redundant branches.
  Relative ranges and function-size guards remain enforced.
- Ordinary global fields reuse captured values across proven CFG edges;
  overlapping writes, volatile accesses, calls and uncertain pointers invalidate
  facts. Native per-function and whole-image size guards reject regressions.
- Variable shifts use byte/word/DWORD registers with captured operands and
  bounded counts, avoiding temporary-address pinning and exposing later reuse.
  Invalid counts produce zero even for signed right shift.
- Pure expressions reuse captured typed values within a basic block, with
  semantic redefinition tracking and conservative call/write/volatile barriers.
- Global and expression reuse can keep a temporary live longer. When RAM grows,
  the [Z80 allocator](../../compiler/src/targets/z80/backend/layout.rs) measures
  the largest simultaneous set of frames on a call path through each function.
  It reverts growing frames on paths over budget and measures the full image
  again. In the [two-function test](../../compiler/tests/z80_globals.rs), one
  function can grow from 5 to 6 bytes of frame storage because a separate
  13-byte frame already reserves that space. Growing the latter to 14 bytes
  would increase RAM, so the compiler keeps its original body.
- Bulk snapshot storage can be isolated from scalar slots within the original
  call-graph RAM budget; complete emitted CODE/BSS checks reject regressions.
- Complete unpinned private bytes can occupy spare B/C/D/E/H/L registers across
  CFG live ranges. ABI registers, partial pairs, calls, flags and physical aliases
  remain protected; general spilling and edge-copy allocation are still future work.
- Independent definition/use lifetimes split remaining byte spills; atomic private
  words can use spare BC/DE/HL pairs with full alias and hardware interference checks.
- [Loop saves](../../compiler/src/targets/z80/backend/stack_spills.rs) use
  the same private word lifetimes. If all stores and reloads use the same
  pair, one straight-line sequence that overwrites it can be bracketed by
  PUSH and POP. The pair must be dead at the restore. A path that skips
  the sequence pays nothing. A nested loop must never repeat the save
  during one lifetime. The stack budget includes the extra two bytes.
- Repeated byte-field addresses can use IX within proven call-free blocks.
  Known register constants cross CFG joins. Pointer identities remain local.
  Saving a register pair to a private slot gives the selector a base for
  accesses through the original pair as well as later reloads. The capture
  follows the store. Each indexed read still reaches memory, and an indexed
  store invalidates saved frame values unless the frame is isolated.
  For equal-size IX trials, known straight-line T-state costs break ties.
  An unknown duration cannot prove a speed improvement.
- Instruction selection and dead register writes share a backward analysis
  of registers and flags. Direct calls with a known C ABI take no flags as
  arguments. Other calls preserve conservative flag dependencies. A byte
  operation such as `OR B` with a known zero in A can become `LD A,B` only
  when all flags it would set are dead, including bits observed by `PUSH AF`.
  A byte transfer through A can use a single `LD` if A is dead on every
  successor and the direct operands are encodable. This preserves each
  memory access, including reads through HL into H or L.
- Private small aggregates return in registers, with ordered direct load/return
  and call/store fusion. Exported static result records remain compatible.

The [Zilog instruction manual](https://www.zilog.com/docs/z80/um0080.pdf) is the
ISA reference. The test-only CPU executes assembled bytes independently of the
compiler and is never included in generated programs.
