# Compilation and optimization pipeline

The compiler needs both C-level optimization and machine-level optimization.
The two levels share correctness tests but have different information and
different jobs. A collection of textual assembly rewrites is not a substitute
for either level.

The [processor directories](../../compiler/src/targets/README.md) contain
instruction selection, CPU-specific assembly and disassembly, and linking.
The default [6502 scalar path](../../compiler/src/targets/mos6502/kernel/mod.rs)
uses the typed SSA/CFG IR and competing instruction-selection plans.
`--whole-program` selects the [memory-aware C frontend](../../compiler/src/c99/).
This path produces native code for 6502, 65816 and Z80. Selecting 65816 or
Z80 implies whole-program mode. Search and contract support depend on the path.

## Scalar/kernel stages

| Stage | Responsibility | Current status |
| --- | --- | --- |
| C frontend | Tokens, source positions, types, promotions, conversions, diagnostics | Functions, file-scope byte/word arrays, scoped locals, comparisons, branches, loops, calls, memory intrinsics and literal printf |
| Typed control-flow IR | Blocks, branches, SSA values, memory operations, calls | Basic blocks, SSA values, explicit local/array loads/stores, volatile address-space accesses, calls and output effects; general pointers pending |
| C-level optimizer | Constant propagation, CSE/GVN, dead code/stores, copies, inlining, alias analysis, loop and interprocedural passes | Scalar folding/CSE/DCE; CFG constant propagation, local forwarding, dead locals/values, branch folding, block merging, bounded inlining, immutable table folding, function/data reachability, conservative invariant motion and word-induction strength reduction |
| Range and bit-demand analysis | Prove narrow widths and remove unobserved high-byte work | Bounded ranges/known bits, contract snapshots, byte-result arithmetic narrowing and conservative low-byte demand |
| Target lowering | Split wider arithmetic, choose carry-aware operations and addressing modes | 6502 scalar/CFG lowering, relocatable array addressing/data, bounded competing expression plans |
| Machine IR | Explicit instructions, operands, register/flag/memory effects, basic blocks | Initial structured 6502 instruction/effect layer |
| Allocation and machine optimization | Registers, zero-page locals, rematerialization, instruction combining, load/store elimination, branches, peepholes | Scratch-slot reuse, CFG liveness/interference allocation, bounded accumulator/register plans, guarded local rules, carry dataflow through branches/loops; broader register/layout work pending |
| Layout and assembly | Sections, addresses, branch ranges, target linking, final layout-dependent decisions | ca65/ld65 integration; compiler-owned layout work pending |

The pipeline is a useful foundation, not a claim that the full C optimization
suite already exists. Richer memory/alias analysis, loop transformations,
range reasoning and integration with the whole-program storage model
remain work. Search complements those passes; it does not replace them.

The Z80 backend shares the whole-program C frontend, memory-aware IR and
generic optimizations. Its native lowering, public static ABI and flat-image linker
are separate from 6502 instruction generation. Its initial machine work covers
constant/address rematerialization, RAM liveness coloring, call-frame overlay,
word register operations, block copies and native DAA; general physical register
allocation and machine optimization remain work. The stage tables below describe
the mature 6502 path where an instruction or register is target-specific.
See [Z80.md](../tools/Z80.md) for implemented boundaries and validation.

The [Z80 backend](CODEGEN.md#z80) uses private register arguments and results,
tail calls and paired widening casts. It tracks register and memory equalities
through control-flow joins and loop backedges. Physical byte identities keep
overlaid slots and aliases coherent. It checks flag liveness before selecting
DJNZ and verifies displacement ranges before shortening jumps.

## Whole-program C path

The whole-program path handles structs, bitfields, arrays, pointers,
direct calls and `uint32_t` arithmetic. The target model uses 8-bit bytes,
16-bit `int` and pointers, and 32-bit `long`. Signed right shift is arithmetic.

The [native program example](../tools/CC8B.md#complete-native-programs)
links the bundled `tile_index` function with ca65 and ld65 for 6502.
The compiler emits CODE, RODATA, DATA, BSS and ZEROPAGE segments.
A platform adapter supplies startup, its own memory map and the entry calls.

| Stage | Implemented whole-program behavior |
| --- | --- |
| Preprocessing | Bounded object/function macros, conditionals, command-line definitions and known target-header contents |
| C frontend | Fixed-width integer semantics, typedefs/enums, structs and byte bitfields, arrays/initializers, member and pointer accesses, direct short-circuit conditions, direct calls and aggregate value copies |
| Memory-aware IR | Explicit object/local/value addresses, sized loads/stores, casts, arithmetic, labels/branches, calls and returns; aggregate values are byte snapshots |
| Verification | Object/relocation resolution, sizes and operand types, labels, definite assignment, call signatures and nonrecursive-call constraints |
| Generic optimization | Bounded constant/copy folding and expression reuse, small-leaf inlining, exact private-local forwarding, unobserved private-local store removal, unreachable/dead value removal, root/data reachability, demanded-low-byte narrowing and storage-ID compaction |
| Scalar range contracts | Converged block dataflow with interval/known-bit facts, branch refinement, exact field cells, loop widening and alias invalidation; nonnegative arithmetic narrowing and required-proof/debug-guard resolution |
| Widening multiplication | Proven unsigned byte operands become an exact BYTE × BYTE → WORD operation; eight-round native multiplication preserves all product bits and original ABI/result casts |
| Constant rotates | Complementary unsigned shifts of one unchanged snapshot become typed Rotate operations; native lowering permutes bytes and uses carry-fed ROL/ROR chains |
| Byte-fill loops | Private unsigned byte/word countdown loops with one invariant byte store become a typed Fill effect; native lowering writes whole pages and a tail without a C-library dependency |
| Native lowering | Byte/word/U32 carry chains, ordered comparisons through CMP carry, scalar casts and bool normalization, direct or indirect addressing with converged point bounds for eligible indexed accesses, aggregate copies and real JSR/RTS calls |
| Storage and machine cleanup | RAM-slot CFG liveness/coloring, call-graph frame overlay, proven return-local/result sharing, safe delayed loads, straight-line scratch-pointer reuse, comparison/branch fusion, private-byte forwarding/dead stores, A/Y and N/Z reuse, and branch-range-aware cleanup |
| Physical register allocation | ABI-aware machine CFG liveness for A/X/Y and individual flags, cross-edge A retention and spill-free X/Y byte homes, state-aware commutative operand choice, then block-local allocation with canonical spill homes |
| CPU constants | Converged A/X/Y constants across CFG joins/backedges replace immediate loads with proven transfers or index steps, or remove them when N/Z are dead; user-memory accesses remain |
| Dead CPU writes | Up to four reanalyzed CFG rounds remove instructions whose register/flag results are all dead, while preserving memory reads/writes, stack operations, interrupt control and unknown effects |
| Optional size outlining | An active [profile](../tools/CC8B.md#embedded-profiles) or `--outline` enables sharing after machine cleanup. The pass extracts profitable repeated sequences into bounded leaf routines and converts eligible terminal calls to jumps. Profiled hot functions stay exempt from extraction. |
| Assembly/linking | ca65 emits objects; ld65 resolves symbols, relocations, segments and final memory fit |

Unlike the scalar SSA IR, `c99::ir` permits mutable value IDs at joins and loop
backedges. Optimizations therefore invalidate facts on assignments and control
flow rather than assuming a textual definition runs only once. Address-taken
temporary buffers remain materialized and pinned. Taking an aggregate's address
never means forwarding the contents as a pointer.

[Initializer reuse](../../compiler/src/c99/snapshots.rs) gives the native
backends a second way to lower a local with a single store. Both backends
use the same [IR visibility rule](../../compiler/src/c99/ir.rs) as their
calling conventions. Only private functions qualify. Removing a slot can
renumber the remaining locals, so the entire frame must have direct,
in-bounds accesses. A published address or an overwide store through a
neighbor can expose the layout.

Every read of the candidate must use the whole local. The pass cuts the outgoing
edge of the store and checks that no read remains reachable from entry.
It excludes parameters, volatile locals, exposed addresses and initializer
values with multiple definitions. A volatile read or call that supplied
the value still runs in its original position, once per execution.

Keeping that value live longer can displace a register or a loop pointer.
Z80 tries the rewrite on the selected layout and checks individual function
sizes, total code and shared RAM. When outlining is enabled it compares
both finished images under the same profile. Shortening a function can
break a sequence shared with other functions. The 6502 backend compares
complete layouts, including table alignment, and rejects a new spill out
of zero page. These checks measure space. Cycle comparisons still require
execution on the target.

Conditions in `if`, `while`, `do`, `for` and `?:` lower recursively through
`&&`, `||` and `!` to branches. This preserves operand order and short-circuit
effects without constructing intermediate boolean words. Logical expressions
used as values instead join explicit C `int` values zero and one. Equality
materialization uses equal/unequal paths, without computing an ordering.

Small-leaf inlining runs after local simplification and before range analysis.
It accepts a single final return, up to 24 body instructions and 32 local bytes.
Calls, control flow, unresolved contracts/guards, fills, multiplication/division,
escaping local addresses and address-taken value buffers remain out of line.
Every expansion gets fresh locals and mutable value IDs. Already evaluated
arguments are copied once, preserving by-value aggregate snapshots and parameter
mutations. Volatile parameter initialization remains a volatile store even for
an unread parameter, including a volatile pointer object or aggregate member.
Exported roots remain available after their internal calls are inlined.

The duplication heuristic counts byte work rather than IR nodes and compares
it with parameter/result traffic. A single-use helper that can be removed may
exceed that cost threshold. Each round adds at most 128 instructions per caller
and 2,048 per program; two rounds with intervening simplification run per
optimizer invocation, before and after contract resolution. This is bounded
heuristic selection, not a guarantee of optimal machine code. Cleanup removes
writes only to completely unread, unescaped private locals using a uniquely
defined direct local address. It does not infer definite addresses from a
may-alias union or discard volatile storage.

### Decimal operations

The compiler support header `cc8b.h` supplies packed-BCD addition at
8, 16, 24 and 32 bits, with carry propagation entirely inside each operation. Callers need
neither carry arguments nor implicit flag state. Storage uses `uint8_t`,
`uint16_t` and `uint32_t`; the 24-bit method ignores the upper input byte and
returns it as zero. On our compiler these calls become explicit `BcdAdd` IR
operations; GCC/Clang use the ordinary C fallback in the header.
For host builds use `-I compiler/include`. The cc8b preprocessor embeds the
same header in the compiler binary.
See [BCD.md](../tools/BCD.md) for the exact contract and host/native verification.

Exact Z80
ADD/ADC followed by DAA, including invalid decimal nibbles, must have a distinct
specified contract from decimal arithmetic restricted to valid BCD digits.
The native 6502 lowering uses binary ADC and a shared assembly adjustment kernel,
preserving the binary-mode calling convention and the exact malformed-digit
contract. It emits only the requested bytes, folds constants and preserves
argument evaluation and overlapping operand snapshots. Hardware decimal-mode
fast paths and new decimal types remain future work.

Local-memory forwarding tracks exact object/offset/width transactions and
preserves saved snapshots across overlapping writes. Unknown or escaping writes,
calls and volatile effects invalidate the relevant facts. Demand analysis unions
all uses and all definitions of a temporary; byte/word consumers can remove high
bytes of arithmetic only when every use permits it. Constant left shifts can
use that low-result demand when the count is legal for the original operand
width. If every shifted bit falls outside the narrowed result, the arithmetic
becomes zero while operand effects remain. Every definition of a reused count
must agree on its constant value. Variable shifts and right shifts retain full
input precision; a right-shifted sum cannot be narrowed merely because its
result is a byte. Loads/stores, ABI arguments and results, truth tests,
comparisons and escaped buffers keep their required widths.

[`c99/rotate.rs`](../../compiler/src/c99/rotate.rs) recognizes an OR of complementary constant left/right shifts
only when both shifts use the same unchanged source value and equal unsigned
8-, 16- or 32-bit types. Each count must be nonzero and below the operand width;
their sum must equal that width. The resulting `Rotate { dst, src, left }` has
the same unsigned input/output type. Matching respects mutable definitions,
rejects escaped value buffers and clears facts at control-flow and effect
boundaries. It does not combine distinct volatile reads, XOR expressions or
different source snapshots. Existing type/range proofs may expose a safe narrow
form; recognition does not guess away C promotions or signed-shift rules.
Demand analysis keeps the complete rotate input even when its output is later
narrowed. Constant folding and range facts use the explicit rotate semantics.

The fill recognizer accepts a forward pointer increment and an unsigned
countdown in a straight-line body with one nonvolatile destination store.
It rejects escaped locals, changing fill values, calls, additional stores,
volatile accesses, independent body entries, and loop temporaries observed
afterward. Header values matter too: a header load used after the loop must
retain its final zero-count evaluation, not the first iteration's snapshot.
Pointer/count locals are written back when later code can observe them; a
direct void-return exit needs no such stores. Fill is an explicit memory effect
for alias facts, deferred loads, copy forwarding, liveness and type checking.
The 6502 helper captures its inputs before writing and performs no destination
access for a zero count. Other loop forms keep their ordinary lowering.

### Native call and storage ABI

The whole-program ABI is nonrecursive and non-reentrant. Exported roots and
address-taken functions retain static argument/result slots. Eligible private
byte/word results use A/AX; a last byte/word parameter uses registers when at
least two call sites make its callee prologue profitable. For at least four
sites, complete two-/three-byte argument tuples can use A/X/Y. Volatile
parameters retain the memory convention. Larger values remain memory snapshots.
Callee parameter slots and frame allocation remain, and debug symbols do not
make private result slots an external interface. Every register argument is
captured before the callee writes it to its parameter object.

Local objects and results have fixed offsets within each activation record.
A complete nonvolatile private local of at most four bytes can share the result
slot when every return reads that same current object. Parameters, escaped
addresses, partial objects, saved snapshots and mixed return objects retain
separate storage. The final copy disappears only when every source byte already
has the corresponding result address. Raw lowering's unreachable default
return can prevent the proof; optimized reachability cleanup exposes the case.
Temporary storage is colored using CFG liveness, and address-taken temporaries
cannot share storage with other values. A weighted longest-path allocation over
the call graph places each callee beyond every possible active caller. Siblings
can share the same arena; caller and callee records cannot. Recursive call
graphs diagnose instead of silently overwriting live frames. The hardware stack
holds return addresses; the compiler does not allocate full C frames there.

Whole-program physical-register allocation follows instruction selection and
initial cleanup. A CFG must-analysis retains exact A-to-private-byte relations
across branches and loops. After checking N/Z requirements, it removes redundant
loads and uses backward physical-byte liveness to remove dead private stores.
Eligible scalar locals and parameters join nonescaping temporaries; volatile,
escaped, aggregate and ABI result bytes stay excluded. Next, spill-free promotion
can give an eligible physical byte one X/Y home across branches and loops.
LDA/STA/INC/DEC become transfers or register updates only when the complete
live range respects existing register uses, ABI inputs/results and live flags.
N/Z provenance relies on the binary-mode ABI and current lowering, which never
enables decimal arithmetic inside these functions. Native decimal ADC/SBC would
require D-sensitive flag proofs before participating in these rewrites.
C-use liveness and potentially stale canonical memory are separate proofs.
An unknown memory/call observer can precede a fresh definition, or follow a
read-only dead range. It still blocks promotion if the register value is live
there or any removed store reaches it, including after the last ordinary C use.
Joins and loop backedges propagate that may-dirty fact. The pass inserts no
spills or edge copies. Pure straight-line candidates remain with the existing
selector and block-local allocator.

A bounded selector then chooses cheaper legal commutative operand orders,
followed by X/Y allocation inside basic blocks. Cleanup and machine liveness
are recomputed after each changed stage. A bounded CFG constant pass then
tracks exact A/X/Y bytes through joins and backedges. It removes an immediate
load only when the register already has that value and N/Z are dead; otherwise
matching registers or adjacent X/Y constants can supply transfers or index
steps with the same value and N/Z. Calls and unknown effects lose facts, and
memory reads are never removed or substituted. Finally, up to four rounds remove
known fallthrough instructions with no memory effect and wholly dead CPU
outputs, reanalyzing after each round. This retains unused user/volatile reads,
stack traffic, stores/RMW, NOP, unknown instructions and CLI/SEI. Carry, overflow,
N/Z and decimal-mode requirements are checked independently. Self-feeding dead
register cycles can remain; this pass does not solve dead SCCs.

A final block-local accumulator pass removes repeated ordinary direct global
loads. Raw emitter metadata qualifies loads/stores only when the typed function
has no corresponding volatile access. The consumer independently validates
object bounds and write permissions, checks live N/Z, and invalidates on calls,
control boundaries and possible aliasing writes. Ordinary stores stay in place;
they can establish equality with A. User-memory writes and unqualified reads
retain their order. This pass is separate from private-byte forwarding and
tracks decimal-mode uncertainty before using arithmetic N/Z provenance.

After per-function cleanup, trusted metadata is stripped, runtime helpers are
emitted, and optional outlining runs. Within the size profile's existing stack
ownership proof, adjacent terminal JSR/RTS pairs to defined internal code become
JMP. Each conversion saves one byte, nine cycles and one two-byte return-address
entry; labels, directives, comments and unknown targets remain boundaries.
General spilling, edge-copy insertion and global state search remain separate
from the implemented promotion and RAM coloring.

Store destinations are proved against conservative frames before one refinement
of local-backed loads; those refinements cannot justify their own proof. Proven
bounded global writes preserve local/register facts through internal machine
metadata, removed before outlining. Contextual summaries of defined direct calls
retain caller pointer-window provenance only when all reachable writes fit
allocated globals or callee-owned local storage. Actual argument windows,
complete access widths and nested effects are checked; recursion, unknown or
volatile effects and analysis-budget exhaustion reject the summary. It does
not infer disjoint user pointers, returned pointers or preserved memory values.
Machine calls still clobber registers and scratch pointers.
Adjacent aggregate load/store pairs become
one copy only with complete readonly-source and writable-target global bounds.
A bounded CFG value-set analysis handles guarded table selectors; unknown,
volatile, overlapping or escaping snapshots keep the original lowering.
`--no-aggregate-copy` exposes an independent comparison profile.
Use `--no-register-allocation` for comparisons with identical optimized IR.
See [the allocator design and measurements](REGISTER_ALLOCATION.md), including
its limited adoption of NESFab's state-aware instruction-selection approach.

The standard ZEROPAGE layout reserves **21 bytes** for native arithmetic
and pointer helpers. On flat links with `--auto-zp`, an overflowing frame
overlay can reclaim unused scratch blocks after a second code generation
and reference check. The linker chooses the segment location. The test
configuration starts it at `$40`. Callers must enter with decimal mode clear.
The backend exports original C names through private assembler symbols, so a valid C name
such as `and` cannot collide with a ca65 opcode.

Constant object/member addresses use absolute accesses. Pointer-plus-constant
addresses use `(base),Y` when the complete access fits the index range; otherwise
the backend computes the full 16-bit address. Deferred pointer computations
stay within their original straight-line region, and their base snapshots stay
live until the memory access. A nonvolatile load can use its original storage
directly only when no intervening write, call or control-flow edge changes the
snapshot. Multi-byte load/store overlap keeps an explicit saved value.

### Word arithmetic on MOS processors

Both MOS targets implement a seven-bit logical word shift by moving a bit
through carry in the opposite direction. For `x >> 7`, shifting the low
byte left puts its top bit in carry. Rotating the high byte left then
produces the low result byte and puts the remaining result bit in carry.
Rotating a zero byte collects that bit. The signed right shift still
propagates the sign.

After allocation the [65816 selector](../../compiler/src/targets/w65816/width.rs)
looks for runs of word calculations on private frame slots. It can keep a
temporary in A when the byte code would split it across X and Y and immediately
reassemble it. It checks register and flag liveness at the original instruction
boundaries. In particular, a word operation tests all 16 bits for zero, while
the last byte instruction tested just the high byte. A live byte zero flag
prevents the rewrite. A copy alone cannot pay for both width changes on
direct page, so it only joins a longer run.

For an unsigned byte times a constant with two set bits, the
[native multiplier](../../compiler/src/targets/w65816/scale.rs) can replace
an eight-round loop with one word addition and shifts. For example, it
computes `20 * x` as `((x << 2) + x) << 2`. The byte is zero-extended before
the first shift, so even seven shifts leave carry clear for the addition.
The selector checks both loop labels for outside references and keeps the
original loop if the counter or the affected flags are still needed.

### Near pointers on the 65816

The 65816 can carry an index into the next data bank. An ordinary cc8b
pointer wraps at `$FFFF` in bank zero. To use `(base),Y` for a field, the
compiler checks the entire access against the space available at every
caller. If that proof fails, it computes the address with 16-bit arithmetic
and advances a temporary pointer between bytes when necessary.

An intervening store can invalidate this proof if it could overwrite the
saved pointer. Consider a helper updating a 128-byte table with a byte
index checked by its caller. The helper may only see the range 0 through
255. If another 128 bytes of fixed BSS follow the table, the entire range
is still clear of the compiler's call frames. The
[bank analysis](../../compiler/src/targets/mos6502/backend/global_writes.rs)
can then keep the pointer bounds through that store and the call. It checks
the original address addition and the full write width. Padding and optional
zero-page objects contribute no guaranteed space. The table keeps its
declared size, and the C program must still keep its subscripts in bounds.

### Indexed addressing and pointer reuse

For absolute indexed object accesses, `AddressFacts` now also reads converged
operand bounds at the exact pointer-add instruction. Guarded and counted-loop
indices, including scaled struct offsets, can use the byte index when the full
access lies inside an allocated object. Facts are not cached by mutable value
ID. Redefined or address-taken indices, volatile operations, unknown pointers,
out-of-object accesses and deferred uses crossing effect/control boundaries
retain conservative lowering. Qualified aggregate members propagate volatility
to their actual accesses, so a guard cannot authorize a stale volatile reload.

Constant Add/Sub field offsets can now extend the bounded address. The proof
walks every descendant to ordinary memory leaves, checks full object extents,
and retains the original index bound and snapshot through the final leaf.
Mutable, escaped, early-used or volatile children fail closed. Offset folding
preserves target-word wrapping; it does not turn numeric pointers into allocated
objects. All intervening stores remain barriers for this addressing pass.

Multiplication and signed/unsigned division/remainder have shared native helpers
for each used scalar width. They are emitted on demand, not as a generic runtime
or bytecode engine. Aggregate copies and zero fills similarly use bounded native
loops when inline copies would be large. Constant shifts across byte boundaries
use byte moves and the remaining shifts use carry/rotate sequences.

Typed rotates first permute whole bytes, then choose the shorter residual left
or right carry chain. Input snapshots are staged when physical output writes
could clobber unread bytes; in-place and disjoint layouts can avoid staging.
Static-object disjointness requires a real allocated object and a complete
in-bounds input extent, not an assembler-name prefix. Unknown and out-of-object
addresses retain conservative staging. A sole returned rotate can write to the
ABI result directly. These operations preserve the binary-mode ABI and expose
no caller flag contract.

Constant powers of two now bypass multiplication/division helpers. Multiplication
accepts the constant on either side, including zero/one; unsigned division and
remainder use logical shifts and masks. Signed division by a positive power
adds divisor-minus-one only to negative dividends before arithmetic shifting,
preserving C truncation toward zero. Signed remainder restores the dividend's
sign only for a nonzero masked result. Negative divisors and other constants
keep the general helpers. This is target lowering, so defined signed
multiplication never becomes an undefined signed-left-shift C expression.

Byte moves preserve aliased sources and sign bytes; arithmetic scalar slots
occupy distinct four-byte allocation cells or share exactly the same cell.
Only the remaining active bytes are shifted. Single-byte shifts can use A,
and short fixed shifts avoid loop setup. Machine forwarding treats accumulator
rotates as A writes, and branch relaxation counts their one-byte encodings.
Independent native tests compare raw/optimized C and in-place IR with Rust
arithmetic and handwritten assembly. Exact costs and remaining gaps are in
[BENCHMARKS.md](BENCHMARKS.md#whole-program-power-of-two-arithmetic).

Late cleanup tracks A and N/Z together, forwarding only compiler-private bytes.
It does not turn user or volatile reads into cached values. Private temporary
stores are deleted using machine CFG liveness. Comparison results used only by
the following branch can stay in flags; other comparisons and bool casts still
produce normalized C integer values. Short-branch substitutions check the
instruction span before replacing the range-safe jump sequences.

Ordered comparisons inspect bytes from high to low and stop at the first
unequal `CMP`; the final carry represents greater-than-or-equal. Signed
comparisons bias only the top byte with XOR `$80`. Swapping operands implements
`<=` and `>` without an equality path. Branches consume carry directly; value
comparisons use `LDA #0`/`ROL A`, with inversion for `<` and `>`. Operand
reads finish before any result store. Equality keeps its separate Z-based path.

Scalar loads/stores can reuse either existing source or destination scratch
pointer when its two bytes are proven equal to the requested pointer. Facts
refer to physical frame bytes, so local/argument/result aliases and colored
temporary slots invalidate the same knowledge. Calls, labels, branches, unknown
writes and indirect stores clear it. A load that overwrites the frame slot from
which its pointer was copied also invalidates that fact. Multi-byte accesses
keep their selected hardware pointer throughout the access. Deferred pointer
offsets using CLC/ADC are not cached because those sequences also change carry.
Actual volatile loads and stores retain their width, count and order.

After instruction selection, a separate CFG pass intersects equality relations
for compiler-owned source/destination pointer bytes. Relations refer to current
eligible frame bytes or stable immediates, never static definition IDs that
could be reused by a loop. Unknown writes/calls clear them; any typed volatile
load/store disables the pass for that function. It removes redundant pointer
stores and, when A/N/Z are dead, their immediately preceding private/immediate
loads. All ordinary user-memory reads remain present. Machine liveness is
rebuilt before the subsequent accumulator and register-allocation passes.

Block-local N/Z liveness permits removal of a redundant private reload when A
still holds the byte but an intervening index load changed flags. Repeated
immediate Y loads can similarly disappear when Y is unchanged and their flags
are unused. Calls, branches, labels, PHP and unknown instructions are
conservative boundaries; RTS does not expose flags through the memory-result
ABI. Removing a load never claims it produced new flags. Adjacent overwritten
immediate accumulator loads and redundant private frame stores are removed,
while user-memory transactions remain explicit. Scratch aliases such as
`__eb_src` and `__eb_src+0` are normalized; unknown offsets invalidate facts.

### Bitfield representation and boundaries

The frontend supports signed and unsigned byte fields and one-bit bool
fields. The target layout allocates byte units from low to high bits,
starts another unit when a field
would straddle one, and treats an unnamed zero-width field as a unit boundary.
The containing struct uses byte alignment in this ABI. Ordinary host C compilers
may choose a different representation; portable code reads named fields and
serializes those values explicitly, never raw struct storage.

Signed field reads sign-extend from the declared field width before C integer
promotion; unsigned reads zero-extend. Unsigned assignments truncate to
the field width, while bool assignments normalize first: assigning 2 to a
one-bit bool stores one, and assigning 2 to a one-bit unsigned field stores zero.
Field writes preserve neighbors in their containing byte. The frontend retains
explicit allocation-unit reads/masks/writes in IR; these are not atomic updates.
Taking a bitfield's address diagnoses. Unsupported field types/layouts must
diagnose rather than borrow the host compiler's packing rules.

### Whole-program validation and remaining work

`compiler/tests/c99_native.rs` and `compiler/tests/c99_frontend.rs` assemble and execute native
instructions against independent expected values, with both raw and optimized
memory-aware IR. Cases
cover cross-byte arithmetic, signed division/remainder and shifts, boolean
normalization, mixed-width arguments, loops, nested calls, aggregate return
snapshots, pointer relocations, page crossings and overlapping transactions.
Tests include pointer values kept live through intervening arithmetic and
bitfield neighbors preserved across updates.

The December 11 A/B/C/D passes have independent suites in
`compiler/tests/condition_lowering.rs`, `compiler/tests/return_storage.rs`, `compiler/tests/shift_demand.rs`
and `compiler/tests/ordered_compare.rs`. They check Clang/GCC at `-O0` and `-O1`, raw and
optimized assembled 6502, exact volatile effects, rejected optimization cases
and handwritten routines with the same ABI. Coordinate addition, pixel-to-tile
conversion, promoted byte left shift, unsigned byte less-than and signed word
less-than now match those references in bytes and cycles. Broader allocation,
pointer specialization and loop addressing remain work.

See the [standalone optimization results](BENCHMARKS.md#whole-program-abcd-optimization-passes)
for per-kernel measurements and comparison commands.

The [rotate tests](../../compiler/tests/rotate.rs) cover mutable snapshots,
every legal count, volatile effects and partial overlaps. Two 6502 cases
match their handwritten references. Rotating a 32-bit argument left by one
takes 33 bytes and 52 cycles. Rotating a global and returning the outgoing
bit takes 23 bytes and 44 cycles. The latter uses the final carry directly
when it survives every path to the result. See the
[rotate measurements](BENCHMARKS.md#whole-program-constant-rotates).

The whole-program path does not yet use the scalar path's evolutionary
search or competing
handwritten-quality kernel plans. Broader alias analysis, interprocedural
specialization, allocation and scheduling must preserve the existing native
regressions as those features are added.

The native path now has its own memory-aware range/contract analysis in
[`c99/range.rs`](../../compiler/src/c99/range.rs). Pure source predicates become explicit effectful Contract IR
instructions, so ordinary dead-code elimination cannot silently discard them.
Analysis converges before it authorizes rewrites: mutable definitions invalidate
predicate dependencies, exact nonvolatile loads may constrain their current
object fields, and unknown stores/calls discard memory facts. Loop joins widen
instead of treating first-iteration values as invariants. Address-taken
temporary buffers are deliberately conservative.

Nonnegative ranges can replace promoted signed word arithmetic with unsigned
byte operations when every input and required result fits; division and shifts
retain all necessary input bits. Source proof obligations are checked after
optimization, then become no code, a runtime Guard, or a nonreturning Trap.
Debug guards evaluate the original value before their own fact is applied.
This is intraprocedural analysis, not interprocedural specialization or a
general relational theorem prover.

`WideningMul` separates input precision from output precision: two unsigned
bytes require sixteen result bits even though only eight multiplier iterations
are necessary. The verifier requires byte operands and a word destination;
the range pass inserts it using facts at that exact instruction. Power-of-two
constants retain their cheaper shift path. Signed or wider inputs without the
required bounds retain general multiplication, and `-O0` source lowering is
unchanged. The 6502 loop keeps the high product in A and the low product in one
existing scratch byte, writing the destination only after all input reads.

Straight-line copy forwarding removes redundant same-type snapshots while
their source value remains current. Reassignment invalidates flattened aliases;
memory/control effects end the region, and addressed temporary storage is
excluded. A widening product used only by the immediately following return
can write directly to the static ABI result slot.

## Scalar path: calls, output, and reachability

The frontend first parses function signatures and bodies, then lowers with full
signature information so calls may reference later definitions. The current
call-frame-free backend requires bounded inlining of reachable scalar helpers.
Arguments are evaluated exactly once in the selected left-to-right order; early
returns join through an explicit result local. Recursion and excessive expansion
are diagnosed. General out-of-line calls remain a later ABI feature.

Roots default to `main` when present, or all definitions for a library without
`main`. `--entry NAME` can select multiple exported callbacks;
`--keep-all-functions` preserves every definition. Reachability runs before
inlining and after simplification. Unused helpers and their output dependencies
do not enter the target program.

Literal `printf` formats specialize into byte output and the particular 16-bit
conversions requested. Constant conversions become literal output. All argument
effects occur before output, including extra arguments ignored by the format.
The target needs only `__eightbit_putchar` when output survives; it gets no
runtime format parser, generic varargs machinery, 32-bit math, or floating point.
See [RUNTIME.md](../tools/RUNTIME.md) for the supported subset and platform contract.

CFG optimization operates on executable edges and a constant-value lattice.
Loop back edges merge changing values rather than retaining first-iteration
constants. A verifier checks types, explicit local conversions, unique value
definitions, and dominance before and after the pipeline. Straight-line results
return to the existing scalar SSA optimizer and instruction selector.
Same-type cast chains introduced by local forwarding are propagated as SSA
copies before allocation, resolving aliases independently of block listing
order. Real width, signedness, and pointer conversions remain explicit.

CFG storage coalescing can reuse a local's fixed slot for a load and its
non-widening cast/refinement descendants. It checks the entire snapshot family
against live-after sets at every store to that local, including branches and
loop backedges. A live saved value blocks the whole family; a later independent
load can still share storage. Widening byte-to-word casts and computed roots
keep separate storage. Immutable argument/constant aliases never emit a store
to their source, and truncated constant aliases are masked to their own width.

Memory intrinsics are explicit volatile effects. The optimizer retains unused
reads and repeated accesses; they never enter pure-expression CSE or scheduling.
Word and high/low byte operations retain their meaning until target lowering,
where native byte order chooses physical byte addresses. The 6502 backend uses
absolute addressing for constants and indirect-Y for dynamic addresses, with
unknown read-cycle counts when page crossings depend on runtime values. Its
private-scratch peepholes cannot treat device accesses as removable local loads.
The evaluator checks both byte orders, while assembled execution checks the
implemented little-endian 6502 backend.

With optimization enabled, existing U16 zero-page slots serve directly as
indirect pointers. A final peek whose only use is its block's return needs no
result slot: absolute reads return in A/X, and dynamic words save the low byte
on the hardware stack while reading the high byte. Selection does not cross
casts or other effects. Fallthrough layout avoids redundant jumps without
reordering blocks or weakening the range-safe conditional-branch sequences.

Machine constant tracking is local to a straight-line region. It removes an
immediate load only when the register already holds the value and N/Z are
equivalent or dead. Proven adjacent X/Y constants use INX/DEX/INY/DEY, including
byte wraparound. Labels, directives, calls, and control transfers reset facts;
register and flag writes invalidate them. These rules never infer memory values
or remove device reads. Exhaustive byte/status checks compare all observable
state for the new rules.

Native byte pointers retain a separate type through frontend and optimizer
checks. On the 6502, mandatory representation lowering erases `addrof`/`toptr`
conversions before allocation, even with optional optimization disabled. Hosted
C uses full-width pointers and the single arena base. This does not add general
pointer arithmetic, dereference, or alias analysis to the current frontend.

## Deferred embedded lowering language

The intended extension is a small C-looking compile-time interpreter embedded
in ordinary C comments, for example this proposed syntax:

```c
/* macro
macro printf(fmt, args) {
// Compile-time lowering goes here.
}
mend */
```

An ordinary C compiler would ignore the comment. The custom compiler could run
the lowering against constants and typed arguments, emitting verified IR with
source locations. Deterministic execution limits and explicit target operations
would keep this separate from the target runtime. Library definitions would
supply their own lowering rules and conversions on demand.

This is a recorded future direction, **not implemented now**. The current printf
specializer is Rust code behind a distinct lowering stage, providing a place for
that later interpreter without changing source code or C integer semantics.

## C-level work before lowering

The eventual optimizer runs bounded, repeatable pass groups. It records each
pass's changes, since propagation can expose dead code, dead code can simplify
control flow, and inlining can expose constants and array bounds.

The planned groups include:

- **Scalar:** copy/constant propagation, sparse conditional constant propagation,
  value numbering, algebraic simplification, range analysis, known bits,
  demanded bits, redundant conversion removal, and dead values.
- **Memory:** promotion of non-escaping locals, alias/escape analysis, redundant
  loads, dead stores, constant-table accesses, and aggregate splitting.
- **Control flow:** unreachable blocks, branch folding, jump threading, and
  merging compatible blocks.
- **Loops:** induction-variable simplification, strength reduction, invariant
  motion, bounds simplification, specialization, and cost-limited unrolling.
- **Interprocedural:** constant arguments/returns, dead arguments, inlining,
  specialization, and call/storage analysis across the program.

The compiler must preserve C integer promotion before using proofs to narrow
work. `(a+b)>>1` for two bytes needs the ninth bit; `return_byte(a+b)` does not.
The initial tests exhaust every byte pair for both cases.

Range narrowing runs before scalar flattening discards contract snapshots.
When the original result's unsigned bit pattern is proven to fit in 0..255,
arithmetic and bitwise operations can compute a byte and explicitly zero-extend
it to the original word SSA destination. Parameters, locals, memory objects and
return types keep their declared widths. Earlier uses and debug predicates do
not inherit a later assumption. Ordinary masks and constants supply facts too;
the shared analysis stops conservatively after 64 iterations.

Subtraction gets a useful interval only when operand bounds rule out borrow.
Shift narrowing requires a proven count below eight; right shifts also require
a byte-sized original input, since a word's high bits can enter its low byte.
Negative signed bit patterns, wrapping differences, wider sums/products and
word shift counts of 8..15 keep the required width. This does not change C's
promotions or create results for undefined source inputs.

Integer cast chains feeding byte consumers are simplified, and array indices
can consume a byte directly without an intermediate word extension. Empty jump
chains and equal-target branches are removed after dead-code elimination, so a
resolved conjunction need not leave a release-only conditional scaffold. Effectful
conditions and branches remain, and empty infinite loops retain their behavior.
The scalar selector can compute a structurally byte-valued word result in A
and return a zero high byte in X. Generic lowering remains a competing plan.
Comparisons also use byte operands when both original operand domains fit in
0..255. Their C `int` result remains unchanged, and original-width guards cannot
use facts from their own or later refinements. Negative signed values and wider
word comparisons retain their required width.

## Implemented loop transformations

Natural loops come from dominance backedges; multiple latches share one header,
and inner loops are processed first. The current transforms require an existing
unconditional preheader. Irreducible cycles and conditional entry paths retain
their ordinary lowering.

Loop-invariant code motion hoists total pure operations whose operands are
available at the preheader. A local read additionally needs an initialization
that dominates the preheader and no store to that local anywhere in the loop.
Dependency order is preserved even when block IDs are not dominance order.
Signed overflow-prone arithmetic, unproved shift counts, array/device accesses,
guards, refinements, calls and output remain in place. This protects loops that
execute zero times and operations skipped by conditional branches.

Strength reduction recognizes unsigned word induction variables with one
constant update in a single unconditional latch. A repeated `i*k` or word left
shift becomes a private word offset initialized before the loop and advanced by
`step*k` immediately after the original counter update. Arithmetic stays modulo
65,536, including wrap near the end of the address space. Saved pre-update
values, conditional/multiple updates, and byte-counter wrap are not treated as
this recurrence. Each loop adds at most four offset locals; original counters,
exit tests and memory effects keep their source meaning.

These passes run after CFG simplification and before byte-result narrowing.
They do not yet provide general induction-range proofs, loop unrolling, memory
load hoisting, loop register allocation, or automatic pointer induction.

## 8-bit machine work

The 6502 ABI requires D=0 on entry and return. Generic, selected and CFG routine
entries omit `CLD` at every optimization level. Platform startup or an external
entry adapter supplies binary mode. The output-hook boundary still restores D
because that hook explicitly permits flag clobbering. Tests use the same binary
entry condition for generated and handwritten routines.

CFG lowering now branches directly on a single-use final comparison instead of
materializing an integer boolean. Signed ordering biases the high byte; equality
and unsigned comparisons retain all required bits. Transfers to distant CFG
blocks still use the long-branch-safe form. A contiguous, single-use local
load/add-or-subtract/store chain can update its slot in place: byte/word `INC` or
`DEC` for unit steps, or carry-correct addition for other constants. Reused
snapshots, effects between the load and store, and narrowing casts retain generic
lowering. These native idioms are optional and also apply outside loops.

The backend also offers competing register plans for a small, verified class
of whole counted loops. Recognition follows the four-block CFG, typed values,
local snapshots and ordered effects, independently of function names, block IDs,
array symbols and parameter order. A byte counter must start at zero, advance
by one, and stop below an invariant byte bound. The accepted bodies are a byte
fill, an ordered read/write copy, or a zero-initialized word sum of indices or
array bytes. Extra effects, seeded/truncated sums, wider counts, guards and more
complex control flow use general lowering.

Y holds the counter for these plans; a second summation plan keeps the high
accumulator byte in X and updates it from the low-byte carry. General CFG
lowering remains candidate zero. Best, Fastest and forced-candidate testing use
the same ranking machinery as scalar alternatives. Dynamic loop timing remains
unknown in static metadata, so Fastest retains its documented size fallback.
This is bounded whole-loop instruction selection, not a general CFG register
allocator. Recognition is limited to 512 SSA values and 64 cast-chain steps.

Invariant word sums use the same canonical loop proof: an unsigned byte counter
starts at zero, advances by one and stops below a byte bound, so it executes
exactly 0..255 iterations without wrapping its counter. The accumulator must be
a zero-initialized `uint16_t`; its complete addend must resolve to an immutable
parameter or constant. Mutated steps, extra effects, narrowed accumulators and
noncanonical bounds retain the existing lowering. Byte addends extend with zero;
word addends preserve both bytes, including signed inputs converted into the
unsigned sum.

Two appended candidates keep the sum in A/X and the remaining count in Y. They
save the low byte while adding the high byte with carry, either through one
balanced hardware-stack byte or one private zero-page byte. `LDA #0; TAX`
initializes both result registers; the zero-count exit returns that value without
entering the body. The stack plan takes 20 bytes; the scratch plan takes 22 bytes
and saves one cycle per iteration. Both wrap the result modulo 65536. Existing
candidate indices remain stable. Whole-loop dynamic timing is still unknown in
the selection metadata, so Best/Fastest select the smaller plan; the faster
scratch variant can be forced for measured workloads.

General CFG functions can also use the scalar selector for individual pure
arithmetic instructions. A small synthetic scalar expression preserves each
operand's type and its already-materialized SSA snapshot; constants retain
their exact bits. No instruction moves, no earlier expression is recomputed,
and the original CFG liveness remains valid. Pointer operations, memory effects,
assertions and control transfers remain outside these fragments.

Embedding translates synthetic argument bytes to the existing argument/local/
temporary locations and reserves scratch only beyond every allocated CFG slot.
Each fragment receives unique internal labels. Unrecognized memory modes,
argument writes, calls, stack effects, external branches and unavailable scratch
reject a plan. Its A/X result is stored before the next CFG instruction, with
those stores included in local cost comparisons. Generic trials own separate
scratch state and instruction vectors, so rejected alternatives have no effect.

Size-first and speed-first local choices form separate whole-function candidates.
Identical assembly variants are deduplicated; generic stays candidate zero and
existing counted-loop indices stay stable. Final machine optimization and the
normal function ranking choose the winner. Static CFG timing remains unknown,
so a speed-first fragment plan is available for testing without implying that
Fastest knows whole-loop dynamic costs. General register allocation and
trip-count-aware profitability remain future work.

A separate `pure-byte-cfg` candidate fuses complete return expressions for
acyclic functions returning `uint8_t`. Each path maintains immutable typed
scalar snapshots for SSA values and locals; assignments update the local map
without changing older snapshots. Shared successors may be expanded separately
for each path. Every cast remains in the reconstructed expression, so narrowing
before a right shift differs correctly from narrowing its result.

Predicates accept direct parameter/constant values proven wholly in 0..255,
including safe promotion and truncation chains. All six comparisons reduce to
byte comparisons, possibly swapping operands. Each branch edge retains A's
known value. A repeated leading load is omitted only when its N/Z effects are
unused or overwritten; carry is proved by the existing machine pass. Both
branch layouts compete, fallthrough returns share one RTS, and other return
paths use their own RTS instead of a longer jump. Relative edges must fit the
6502 displacement before final shrinking machine passes.

Recognition is limited to 32 blocks, 512 values/locals, 64 total path visits and
512 emitted nodes. Existing scalar-selector bounds also apply to each return.
Loops, observable effects, guards/refinements, pointer types, wide returns and
unsupported predicates reject this candidate. It is appended after existing
alternatives, preserving their indices and generic candidate zero. Final size
ranking chooses it only when useful; dynamic timing remains unknown, so Fastest
retains its documented size fallback. General CFG expression fusion across
effects and register allocation remain separate work.

The machine representation describes registers read/written, flags read/written,
memory access class, control flow, and instruction cost. This enables reasoning
about effects that disappear in C syntax:

- Whether the carry from an addition can feed a rotate directly.
- Whether N/Z still describe A after intervening instructions.
- Whether an apparent reload is needed for its flags rather than its value.
- Whether a memory slot is private compiler scratch, an aliased object, or
  volatile device state.
- Whether a value belongs in A/X/Y, a zero-page slot, ordinary RAM, or can be
  recomputed more cheaply than saved.
- Whether code placement adds page-crossing cycles or requires a long branch.

Carry setup elimination runs after the existing local machine peepholes. Its
bounded graph tracks unreachable, clear, set and unknown carry; `BCC` and `BCS`
refine the taken and fallthrough edges. `CLC`, `SEC` and immediate-zero byte
comparisons provide exact facts. Instructions that write carry otherwise kill
the fact, as do calls and `PLP`; carry-preserving instructions retain it.
The pass neither assumes binary mode nor knows register or memory values, so it
can also optimize standalone selector fragments safely.

Each directive separates analysis regions. Entry, nonlocal/exported labels,
local call targets, address-taken labels and labels referenced from other regions
begin with unknown carry. Duplicate labels or unresolved jumps reject a region.
Numeric or expression-based control targets, export aliases, offsets/indexing
into known code and constant offsets beyond known data disable the pass because
their destinations are unknown. Labels before initialized bytes denote bounded
data; plain external table references remain usable in function fragments.
Inputs beyond 65,536 nodes are left unchanged. A bounded worklist must finish
before any instruction is removed. Only reachable `CLC`/`SEC` instructions
whose incoming fact already matches are deleted; uncertain and unreachable
setups remain. Register-range carry proofs and general branch simplification
are future work. Symbolic writes to known code also disable the pass; general
self-modifying code through numeric/indirect addresses is outside the optimizer's
supported model.

Instruction selection and allocation influence each other. Early machine
combines should expose useful shapes; late combines clean up allocation and
layout artifacts. An optimization may feed a revised cost back to inlining,
unrolling, or specialization decisions.

The pure-scalar selector now offers three word-plan families alongside the
generic candidate. Bounded binary/signed-digit constant chains can fuse a final
add and exploit coefficients divisible by 256. Variable products use a copied
multiplicand/multiplier with the low accumulator in A, offering both operand
orders. Word shifts keep one half in A and one in scratch; constant byte-boundary
shifts can use transfers instead. Full-word casts may be peeled, while byte
truncations and unsupported composite operands block these patterns.

On every defined C16 shift input the count is 0..15, so a word count's high byte
is zero. Candidates may omit generic saturation for undefined counts, while
honoring explicit source casts that make a count valid. Signed right shifts
retain the target's arithmetic-shift contract. Branch-dependent timing remains
unknown in static ranking; dynamic test measurements include page crossings.
Prefix-chain pruning is heuristic, final candidate costs are measured from
structured machine instructions, and generic lowering remains available.

## Spend compile time to save target time

Small programs justify a large compile-time optimization budget. Keep an
ordinary deterministic compilation as the baseline, then explore alternatives
for each function or hot region. Measure candidates **after** machine selection,
allocation, and assembly optimization, where an attractive C rewrite may turn
out to increase register spills or carry handling.

Several complementary methods fit this architecture:

| Method | Useful search space | Correctness requirement |
| --- | --- | --- |
| Enumerative instruction selection | Small expression trees, byte/word fragments, constant multiplication | Typed pattern preconditions and equivalence of each lowering |
| Genetic search | Instruction schedules, operand/evaluation order, later pass choices, allocation and specialization policies | Every genome produces a legal transformation; keep the baseline |
| Equality saturation | Alternative arithmetic/bitwise forms without committing early to one rewrite order | Typed, width-aware rewrite rules; extraction uses target costs |
| Superoptimization | Short machine sequences, including carry/flag tricks | Bit-vector equivalence proof or exhaustive validation over the complete input/state domain |
| Whole-program specialization | Constant parameters, known tables, inlining and loop shapes | Call, alias, range, and side-effect analysis |
| Profile-guided selection | Hot paths and frame deadlines | Profiles choose priorities; they never establish semantic assumptions |

These are compile-time techniques; released programs do not need a JIT,
deoptimization machinery, or a runtime interpreter. Speculation here means trying
different translations and discarding losers. A speculative value assumption
would instead need a proof or an explicit runtime guard and fallback.

The first evolutionary implementation is `compiler/src/targets/mos6502/search.rs`. Its genome controls
topological scheduling of pure SSA instructions and operand order for Add, Mul,
And, Or, and Xor. A ready list preserves all dependencies, and ABI parameter
order remains fixed. It uses a population of up to 16 candidates, tournament
selection, crossover, mutation, periodic fresh candidates, duplicate filtering,
and elitist retention. A seed and per-function evaluation budget make runs
reproducible. Exhausting scratch rejects a candidate, not the working baseline.
The proposal cap also bounds searches whose genomes all produce the same code.
Within each compilation, the 6502 selector also explores a bounded set of
expression plans and constant-byte multiplication sequences. It retains both
size- and speed-oriented plans; the genetic search objective reaches this inner
selector and the final emission stage.

Size ranks final bytes, then known cycles, then scratch bytes. Speed ranks exact
static cycles, then bytes, then scratch. If baseline cycles are data-dependent,
the current speed search explicitly falls back to size; it does not pretend
instruction count is elapsed cycles. The test CPU separately measures actual
executed cycles, including taken branches and page crossings.

This initial genome does not yet vary register allocation, inline decisions,
loop transformations, or pass ordering. Memory/call IR will need dependency and
alias analysis before scheduling can be extended to it. Arbitrary instruction
mutation requires a stronger equivalence checker; matching a sample of inputs
is never sufficient to approve an unproved transformation.

Functions that retain CFG control flow/effects currently keep their optimized
baseline when `--search` is requested. The pure-expression genome does not move
instructions across branches, stores, or output. Search reports one evaluation
for such a function; CFG-aware genetic transformations remain work.

## Cost and correctness

Track **code bytes, best/worst or path-dependent cycles, zero-page pressure,
ordinary RAM, and stack depth**. A hot function and a cold function need not use
the same size/speed objective. Hardware frame deadlines are explicit constraints.

Hints such as fast storage or hotness can guide cost and placement. Ignorable
hints must not silently change the source program's permitted values. A value
range must be proved or made an explicit checked contract.

Every transformation needs positive cases, near-matches that must remain
unchanged, boundary cases, and differential execution. Tests compare optimized
IR and generated machine code to **original unoptimized semantics**, so the
optimizer cannot accidentally become its own oracle. Ordinary C supplies an
additional independent oracle for expressions defined under both 16- and
32-bit-int models. Undefined C inputs are excluded explicitly.

The suite also checks final assembled byte counts, ABI memory-write boundaries,
diagnostics, and preservation of input/output files on compilation errors.
Seeded generated programs provide reproducible counterexamples. Bugs should
be reduced to small permanent regression tests.

Hand-written 6502 routines provide another independent oracle and a concrete
quality target. Compare their outputs against original C semantics and compiled
code, then compare assembled bytes, executed cycles, and private scratch use.
Use the same ABI and entry conditions (including decimal mode) for both. Keep
positive cases and near-matches, and show remaining gaps rather than weakening
the reference routines to make the compiler look competitive.

For whole programs, replay identical inputs and compare state after each
update. Profile the entire update, including display and audio transfers,
when evaluating the time available for computation.

## Scalar path: array objects and data placement

File-scope arrays retain their object names, element types, initialized values,
and const qualification in the program IR. Explicit ArrayLoad/ArrayStore CFG
operations carry the index value and element type. Whole-program verification
checks object resolution, types, const stores, and unique function/object names;
function verification independently checks operands and SSA dominance.

Constant propagation reads immutable tables only when the index is proven and
in bounds, including facts exposed by inlining. Mutable array reads remain
varying, with no speculative forwarding across stores. Ordinary unused loads
may be deleted while index-expression effects remain live; stores remain roots.
Object reachability follows the final function graph. Inlining rechecks an edge
before expanding it because earlier constant table reads can remove that call.

6502 lowering creates relocatable symbols for initialized RODATA and DATA.
Constant indices use absolute accesses. Dynamic indices use absolute,Y when
the object extent or a proven bound places the scaled offset within one byte;
otherwise they compute the full 16-bit offset and add the linker-selected base.
The optimized wide path forms only the final pointer in scratch, using A/Y/X
for word scaling and carry. A bounded word read uses symbol,Y and symbol+1,Y,
so the second byte retains full address carry without wrapping an index register.
No table alignment is assumed. Data storage is counted separately from code and
private zero-page temporaries. The genetic pure-SSA search preserves object
definitions and measures the selected CFG lowering, including eligible counted
plans, while its genome remains restricted to pure scalar SSA.

Address selection uses unsigned bit-pattern upper bounds, derived with a
monotone dependency worklist from types, constants, casts, comparisons, masks,
and arithmetic that provably cannot wrap. Signed right shifts only tighten a
bound when the source is known nonnegative. Mutable local/array/device loads
retain their type maxima; initializer facts are not carried through loops.
Defined array accesses also bound the index by the object extent. These facts
choose addressing modes without changing the index value seen by other users.
Bare byte indices remain byte-sized in IR; arithmetic index expressions keep
normal C promotions. The range pass is conservative and does not implement
full CFG range refinement or general bit-demand narrowing yet.


## Scalar path: trusted and proved contracts

Recognized `/*@ assume(predicate); @*/` and `/*@ prove(predicate); @*/` comments
lower to an explicit Contract effect followed by identity Refine snapshots.
Predicates read the old values; refinements update local bindings only after the
contract point. Assignments and joins therefore do not inherit stale facts.
Unresolved contracts survive ordinary DCE and inlining. Proof resolution then
uses caller constants and bounded interval/known-bit analysis: false live
contracts diagnose, unproved `prove` diagnoses, and unproved `assume` is trusted
or lowered to an Assert when debug checks are requested.

The shared analysis starts from type maxima and conservatively tightens scalar
and local-state facts, with a 64-pass effort budget. Known branch outcomes can
exclude impossible predecessors. Loops retain incoming possibilities instead
of treating the first iteration as a permanent bound. Facts remain useful
without proving the programmer's assumptions; they also feed 6502 address
selection across local copies. An assertion's predicate uses pre-refinement SSA
values, so it cannot justify removing itself.

Proved redundant refinements become aliases. Optimized native allocation can
also reuse immutable ABI argument locations or constants for refined snapshots;
computed/local values retain separate slots until alias lifetimes are proved.
Pure scalar functions regain ordinary instruction selection after resolved
refinements become identity aliases. Debug guards stay observable and precede
all refinement-based optimization. The native failure hook receives a source
site ID in A/X and does not return. Checked-C output instruments the original
source with explicitly typed predicates for host validation.

See [CONTRACTS.md](../tools/CONTRACTS.md) for the supported annotation subset and its
release/debug semantics. The larger comment-embedded macro language remains
deferred.
