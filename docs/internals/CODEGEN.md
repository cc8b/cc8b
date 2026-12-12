# How cc8b selects machine instructions

These notes trace the original [6502 kernel](../tools/CC8B.md) optimizations
and the [Z80 backend](../tools/Z80.md) for whole programs. For the shared
stages and the order of the passes, see the [pipeline](PIPELINE.md).
Measurements below describe specific revisions of the compiler.

## 6502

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

- Constant/address rematerialization, conservative temporary RAM liveness
  coloring, call-graph frame overlay, native word register operations, block
  aggregate copies and byte-fill loops. Constant shifts use byte permutations
  and register operations. Comparison branches avoid boolean snapshots.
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
- Contiguous byte copies use LDIR when address progression is proven. Forward
  copies preserve the original read/write order even under address wrap and
  overlap; aggregate snapshots require proven object bounds and disjointness.
- Runtime pair-offset retention and proven frame isolation preserve eligible
  private snapshots across bounded indirect writes. Whole-program write bounds
  reject numeric/escaped/overwide aliases and unsafe transitive calls.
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
- Bulk snapshot storage can be isolated from scalar slots within the original
  call-graph RAM budget; complete emitted CODE/BSS checks reject regressions.
- Complete unpinned private bytes can occupy spare B/C/D/E/H/L registers across
  CFG live ranges. ABI registers, partial pairs, calls, flags and physical aliases
  remain protected; general spilling and edge-copy allocation are still future work.
- Independent definition/use lifetimes split remaining byte spills; atomic private
  words can use spare BC/DE/HL pairs with full alias and hardware interference checks.
- Repeated byte-field addresses can use IX within proven call-free blocks.
  Known register constants cross CFG joins; pointer identities remain local.
- Private small aggregates return in registers, with ordered direct load/return
  and call/store fusion. Exported static result records remain compatible.

The [Zilog instruction manual](https://www.zilog.com/docs/z80/um0080.pdf) is the
ISA reference. The test-only CPU executes assembled bytes independently of the
compiler and is never included in generated programs.
