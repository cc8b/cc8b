# Native 6502 register allocation

The whole-program backend tracks A, X and Y values across its CFG,
promotes eligible scalar bytes to spill-free X/Y homes across branches and
loops, then allocates shorter **byte live ranges** inside basic blocks. Its
earlier IR liveness pass still assigns reusable RAM homes. Machine passes
optimize traffic to those homes without changing object layouts or the public
static ABI.

The order is:

1. C optimization, range/alias analysis, and width-aware lowering.
2. RAM frame coloring and instruction selection, including proven bounded
   indexed addressing.
3. Existing private-memory forwarding and assembly cleanup.
4. CFG equality for reserved pointer cells, then register relations,
   live-flag checks and physical-byte dead stores.
5. Spill-free X/Y byte promotion across control-flow edges.
6. Commutative operand selection, then block-local physical X/Y allocation.
   Cleanup and recompute machine liveness after each changed stage.
7. Converged CFG A/X/Y constant reuse, then cleanup and fresh liveness.
8. Up to four CFG dead-CPU-write rounds, each with fresh liveness and cleanup.
9. Retain qualified ordinary global bytes in A along fallthrough paths, with fresh
   liveness and cleanup.
10. Strip trusted memory metadata, emit helpers, then optional size outlining
   and terminal-call conversion.
11. ca65/ld65 assembly and layout.

`EmitOptions::default()` enables allocation. The whole-program CLI enables it
at `-O1`; use `--no-register-allocation` to compare the same optimized IR without
it. `-O0` also disables this pass in the CLI. Assembly comments record allocation
statistics for each changed function.

## Standalone kernel measurements

For `return data[index]` with a byte parameter and a 256-byte array, the
[indexed-load test](../../compiler/tests/addressing.rs) now compares the
assembled routine byte for byte with the handwritten static ABI sequence.
Loading Y from the argument slot eliminates a six-byte copy. The resulting
LDY, LDA, STA and RTS take 10 bytes and 18 cycles, or 19 cycles when the
indexed read crosses a page. The test executes all 256 indices.

The focused promotion-stage corpus shrinks from 775 to 689 bytes when the full
register pipeline is enabled on identical IR. Increment/decrement kernels
average 2,830 to 1,559 cycles over every byte pair, versus about 916 for the
19-byte handwritten versions. Wrapping kernels average 2,455.5 to 1,684.5
cycles, versus 1,173.5 for 16-byte handwritten versions. This comparison includes
earlier register passes and was measured before the final dead-CPU-write stage;
it neither isolates promotion's savings nor reaches the hand-code optimum.

The branch and loop corpus shrank from 276 to 248 bytes with allocation enabled.
The bounded-global field kernel improves from the prior 86 bytes / 143 cycles
to 47 / 99, versus 40 / 90 handwritten (routine cycles, excluding the thunk).
In the eight-entry volatile-store test, outlining reduces 166 bytes to 79
and increases the cost per call from 30–32 to 42–47 cycles. The handwritten
version uses 86 bytes and 42–44 cycles. The first site falls through to the
shared final store. Each of the other seven uses a three-cycle JMP. All
observable writes stay in order. The aggregate-copy pass separately matches a handwritten
fixed-copy routine and its helper at 44 total bytes / 553 cycles, versus
65 / 1,100 with an intermediate snapshot.

| Kernel | Baseline | X/Y only | Final | Independent best-order hand |
| --- | --- | --- | --- | --- |
| Two byte operands | 27 B / 40 cycles | 23 B / 36 cycles | 21 B / 32 cycles | 21 B / 32 cycles |
| Three byte operands | 45 B / 64 cycles | 37 B / 56 cycles | 33 B / 48 cycles | 33 B / 48 cycles |

These cycles include RTS and exclude synthetic caller setup. Handwritten
scratch uses ordinary absolute RAM, with no additional zero-page allowance.
The final selected ADC kernel is 21 bytes / 32 cycles; corresponding AND, ORA
and EOR kernels are each 20 bytes / 30 cycles, also matching their handwritten
references. Small-kernel matches do not establish a global optimum.

## CPU constraints

[`backend/register_liveness.rs`](../../compiler/src/targets/mos6502/backend/register_liveness.rs) bridges emitted instructions to the shared
`machine::Instruction::effects` model. It computes a fixed point over direct
branches, loops, joins, and recorded switch destinations. It tracks A, X, Y,
individual flags, and stack state. Unknown instructions or destinations fail
closed. Call inputs come from the actual selected internal ABI; private byte
and word results keep A or A/X live at return. Binary mode is an implicit ABI
input and output. Unmodeled helpers observe and clobber all CPU state.

The allocator's N/Z provenance proofs assume the compiler's binary-mode entry
contract. Current function lowering never enables decimal arithmetic, and the
software BCD helper is appended after these function passes. Future native
decimal ADC/SBC lowering would need D-sensitive proofs: on NMOS 6502, N/Z can
describe an intermediate binary result rather than the adjusted accumulator.
The current proof must not be reused unchanged for arbitrary decimal-mode
assembly.

The allocator respects tied accumulator operations, index-register operands,
call clobbers, and flags. `STA temporary` can become `TAX` only when changing
N/Z is harmless or those flags already describe A. Carry and overflow remain
unchanged by transfers. A value used as an ADC operand still needs a memory
home because the NMOS 6502 has no ADC X/Y instruction.

## Values across branches and loops

[`backend/pointer_flow.rs`](../../compiler/src/targets/mos6502/backend/pointer_flow.rs) first tracks must-equality between reserved source/
destination pointer bytes and eligible private frame bytes or stable immediate
expressions. Joins intersect these relations, and physical frame writes remove
every affected identity. Calls, unknown writes and indirect transfers clear the
facts; functions containing typed volatile loads or stores do not participate.
Ordinary user reads remain in place. A redundant pointer STA can disappear;
its immediately preceding private/immediate LDA can also disappear when A, N
and Z are all dead afterward. This does not extend cached user-memory values
across control flow. Work limits reject the optimization conservatively.

[`backend/register_flow.rs`](../../compiler/src/targets/mos6502/backend/register_flow.rs)
tracks which private bytes equal A, X or Y. A join keeps each equality only
if it holds on every incoming path. For example, two paths may store different
values from X to the same local. Both leave X equal to the local, so TXA can
replace LDA at the join. A store invalidates every register's relation to
the written byte before establishing the new one.

TAX, TAY, TXA and TYA set N/Z exactly as the corresponding load would.
Removing a redundant index load requires dead N/Z. For a redundant LDA
with live flags a separate analysis checks that N/Z already describe A
after all proposed deletions. The analysis declines optimization at its
work or size limit and on unknown effects.

Backward physical-byte liveness then removes unused STA/STX/STY instructions.
RMW reads remain live because their flags may matter. Numeric/unknown memory,
exposed addresses and calls without a proof of isolation observe all eligible
bytes. An indexed global operand can exclude the frame when its entire
256-byte window fits inside the allocated object. Eligibility is a
physical union of exclusions: address-taken, volatile (including pointer casts),
aggregate and ABI result storage cannot be reauthorized through another alias.

Compiler-proved bounded global stores carry internal metadata through machine
analysis. Only emitted global indexed writes or compiler-owned pointer cells
accept it; arbitrary numeric/user-pointer forms cannot assert disjointness.
The marker is removed before outlining. Proven writes preserve private-byte
relations, while unknown writes retain conservative barriers. No user or
volatile load is deleted by this pass.

The global-destination proof now follows defined direct calls contextually.
Each completed summary is keyed by the callee and the bounded global window
for every actual argument. Every reachable write must fit a writable global
or the callee's own local storage; nested calls must satisfy the same proof.
Unknown, volatile, recursive or budget-exhausted effects fail closed. This
preserves caller pointer provenance only. Calls still clobber machine registers
and scratch pointers, and overlapping user pointers remain potentially aliased.
Returned pointers and global memory contents acquire no new facts.

## Ordinary global loads

After register allocation and dead-CPU cleanup, [`backend/register_globals.rs`](../../compiler/src/targets/mos6502/backend/register_globals.rs)
can remove a redundant direct LDA from an allocated global when A already holds
that exact byte. This needs explicit ordinary-access metadata from raw emission;
a global symbol by itself does not prove that a volatile cast was absent. Any
typed volatile load disables load qualification throughout that function, and
volatile stores likewise disable store qualification. The consumer checks the
full object extent and write permission independently.

Relations survive the fallthrough edge of a conditional branch and stop at
labels, calls, unknown observations and potentially aliasing writes. An ordinary
direct STA can establish A's relation to its target. The store stays in place.
A redundant load disappears only when N/Z are dead or
already describe A. SED/PLP lose the binary-mode fact used for ADC/SBC flags;
CLD alone never makes old N/Z describe A. Rewrites preserve all volatile and
unknown accesses and every user-memory write. Only explicitly qualified
ordinary reads may disappear. Metadata is stripped before outlining.

## Promoting bytes to X/Y

[`backend/register_promotion.rs`](../../compiler/src/targets/mos6502/backend/register_promotion.rs) follows accumulator retention with physical-byte
CFG liveness. An accepted byte has one X or Y home wherever its value is live,
including backedges and joins with different reaching stores. It replaces only
LDA/STA/INC/DEC references with TXA/TAX/INX/DEX or the Y equivalents. A live-in
memory parameter can receive an entry LDX/LDY when its ABI and flag requirements
permit. Existing physical-register liveness and reservations prevent promoted
values from clobbering live index operands, return values or another candidate.

This first promotion stage is deliberately restrictive. References must span
a label/control boundary, leaving straight-line choices to the existing passes.
Unsupported cell operations, physical alias exclusions and unproved flag
changes reject candidates. C-use liveness is tracked separately from whether
removed writes may have left canonical memory stale. An unknown memory/call
observer is permitted before a fresh definition or after a read-only dead
range, but rejects a candidate if its value is live or any removed write can
reach the observer. The latter remains true even after the last ordinary C use;
joins and backedges propagate the may-dirty state. No writeback is inserted.

The pass inserts no spills, reloads at edges or register-to-register shuffles.
Its strict byte-saving test includes entry loads, and its bounded search is not
a complete allocator.

## Accumulator-aware operand selection

[`backend/register_select.rs`](../../compiler/src/targets/mos6502/backend/register_select.rs) tracks exact captured value identities in A and
private frame bytes, plus known byte constants. For ADC/AND/ORA/EOR it compares
the current order with the commuted order when A already holds the right
operand. The bounded lookahead crosses only blanks/comments, NOP and CLC/SEC;
it retains carry setup in place. Cost comes from the shared machine model and
requires fewer bytes without increasing the local cycle cost.

Only numeric immediates and eligible private scalar bytes can be removed
or commuted. Frame aliases resolve to physical bytes, and writes invalidate
captured identities. Unknown effects and block boundaries clear the facts.
User and volatile reads remain in their original order, even when their
captured values later participate. Selection changes the instruction stream,
so machine liveness is recomputed before allocating X/Y.

## Live ranges and memory

C99 value IDs and colored frame bytes can be redefined. Allocation therefore
starts at a particular machine definition rather than assigning a physical
register permanently to a value ID or RAM slot. Overlapping allocated ranges
cannot occupy the same register. Candidate selection requires a strict byte
saving.

The block-local allocation regions are straight-line basic blocks. Memory remains
canonical at control-flow and effect boundaries. A store can disappear only
when its complete use range permits it; otherwise it remains as a spill home.
Address-taken/aggregate storage, unknown addresses, and indirect accesses keep
conservative memory behavior. Direct symbolic operands must resolve to bounded
objects or frame bytes; names alone do not prove that storage is disjoint.

Cross-edge promotion and block-local allocation are complementary: the former
requires a spill-free home for every relevant path, while the latter can retain
a canonical memory copy at boundaries. General spilling, edge copies, scheduling
and broader multi-state instruction selection remain opportunities. Keeping the
existing frame allocation also means these passes do not reduce BSS or zero-page
reservations.

## CPU constants across control flow

[`backend/register_constants.rs`](../../compiler/src/targets/mos6502/backend/register_constants.rs) runs after block-local allocation and before
the dead-CPU rounds. Its bounded worklist retains exact A/X/Y byte constants
only when all reachable predecessors agree, including loop backedges. Entry
registers begin unknown; calls and unknown effects discard facts. Immediate
loads, transfers, index steps and immediate logical operations supply facts.
It does not read or track user memory.

A redundant immediate load can disappear only when N/Z are dead. Otherwise,
TAX/TAY/TXA/TYA or adjacent INX/DEX/INY/DEY can replace it when they produce the
same destination byte and N/Z, including 0/255 wrap. These one-byte replacements
preserve C/V/D and take the same two cycles as the original immediate load.
All actual memory accesses remain unchanged. Incomplete CFGs or an exhausted
analysis budget preserve the original code. Cleanup and liveness are rebuilt
before the dead-CPU stages consume the result.

## Dead CPU computations and terminal calls

[`backend/register_dead.rs`](../../compiler/src/targets/mos6502/backend/register_dead.rs) uses the same CFG liveness to remove a known
fallthrough instruction only when every register and flag it writes is dead
and its memory effect is empty. It preserves even unused user/volatile reads,
all stores/RMW, stack operations, control flow, NOP and unknown instructions.
CLI/SEI remain because changing interrupt delivery is observable between
instructions; stack-state writes also remain. C/V/N/Z/D are separate live
outputs, so overwriting A alone cannot discard an observed arithmetic flag.

Fresh analysis after each of at most four rounds exposes dead producer chains.
Self-feeding dead register cycles may remain. The final size profile additionally
replaces eligible adjacent terminal JSR/RTS pairs with JMP under its existing
hardware-stack ownership proof. This saves one byte and nine cycles per site;
it does not introduce general tail-recursion or arbitrary tail merging.

## Validation

Focused tests compare allocator-on and allocator-off emission from identical
optimized IR, execute guarded assembled instructions, and compare with ordinary
GCC/Clang C and independent handwritten 6502 routines. Coverage includes two
simultaneous snapshots, memory-only operands, carry chains, index registers,
page crossings, ABI calls/returns, branches, loops, switches, aliases, escapes,
and volatile access order.

The initial handwritten corpus includes both the same evaluation order and
shorter commuted expressions. The selector closed that measured operand-order
gap. Its focused suite passed 22 tests, including exhaustive byte inputs,
wide carry cases, aliases, calls and flag observers.

Independent build-only harnesses assemble the actual pass output separately:
786,432 allocation comparisons cover PHP-observed flags and competing live
snapshots; **4,980,736 selector-plus-allocator comparisons** cover ADC/logical
flags, incoming carry, retained CLC/SEC, alias writes, intervening PHP and
constant-aware commutations. A returns, user memory and exact logical
user-memory access order agree with the original assembly.

The earlier CFG/copy pass added exhaustive branch/loop comparisons over 65,536
byte pairs, 131,072 volatile branch cases, multiwidth captured-value checks,
and readonly aggregate copies at widths 9/12/14/16/255/256. Unknown/volatile
copies exercise overlap in both directions and 16-bit address wrap. Each suite
executes assembled code; ordinary GCC/Clang and independent handwritten routines
supply additional oracles. Live-flag and malformed-metadata tests cover the new
machine proof boundaries.

The earlier `compiler/tests/register_promotion.rs` suite compares identical optimized IR
with register passes disabled/enabled, GCC/Clang results and handwritten native
loops. Exhaustive byte-pair checks cover wrapping updates, breaks, diamonds,
post-loop values, competing lifetimes, calls, escapes, aliases and exact volatile
access order. `compiler/tests/addressing_bounds.rs` checks guarded/scaled indices,
mutations and volatile reloads across native page boundaries. The actual
dead-CPU pass output is assembled separately in `compiler/tests/register_dead.rs`:
**2,621,440 cases** compare original, transformed and handwritten code, including
PHP-observed flags and complete user-memory contents/access order. All ten
transformed kernels match their hand-code sizes. Its focused run passed 49
tests including shared liveness and CPU checks.

The current constant stage passes eight focused unit tests and 41 integration
checks, including **1,572,864 original/transformed/handwritten native cases**.
The corpus checks flags, joins, backedges, calls, changing constants, transfers,
index wrap and exact memory effects. The expanded field-addressing corpus
passes eight unit-filter checks and 16 integration checks, including 131,072
index/seed pairs over two page placements, GCC/Clang and handwritten results,
volatile traces, aliases, captured global-index mutations and malformed IR
children. Promotion tests additionally cover observers before fresh definitions,
read-only dead regions, dirty joins/backedges and observers after the last C use.

## NESFab reference and scope

The requested reference is NESFab, inspected at commit
`140255614767f715c18ede37c30b4eac1cffdc7f`. Its
[instruction selector](https://github.com/pubby/nesfab/blob/140255614767f715c18ede37c30b4eac1cffdc7f/src/cg_isel.cpp)
searches bounded sets of CPU states, retains cheaper paths to equivalent states,
and considers both commutative operand orientations. Its later block selection
includes register-transition costs across CFG edges. Its
[CPU-state representation](https://github.com/pubby/nesfab/blob/140255614767f715c18ede37c30b4eac1cffdc7f/src/cg_isel_cpu.hpp)
tracks register/flag identities, constants, and pending stores.

Our implementation adopts a narrow piece of that design: choose a cheaper legal
operand orientation using the value already in A, then assign eligible byte
ranges to X/Y using liveness, with a separate restricted cross-edge promotion
stage. It is independently written Rust and does not implement
NESFab's full multi-state or cross-block search. Our current objective is bytes
first, while the referenced selector heavily weights cycles. This distinction
matters when comparing the algorithms and their generated code.
