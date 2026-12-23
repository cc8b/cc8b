# Hand-written 6502 comparison

`compiler/tests/fixtures/handwritten_6502.s` contains independently derived reference
routines, with comments explaining the arithmetic, register use, and expected
cycle counts. `compiler/tests/handwritten.rs` assembles both those routines and compiler
output with ca65/ld65, then executes the actual bytes in the test-only CPU.

The current ABI requires binary mode (D clear) on entry and preserves it on
return. Generated routines and independent references no longer begin with
`CLD`. The current scalar results below and the binary-mode/carry sections use
that contract. Other milestone cost tables retain measurements from `166dd80`
or earlier, under the previous entry-`CLD` ABI; their regenerated CSV files now
contain current-ABI measurements.

The commands here exercise the bundled kernels.
Run this comparison from the repository root to regenerate its detailed CSV.

```sh
cargo test --manifest-path compiler/Cargo.toml --test handwritten -- --nocapture
```

The CSV is written to `compiler/target/handwritten-costs.csv`. It includes
unoptimized IR, optimized IR, generic lowering, individual available selector
candidates, and genetically searched size/speed variants. A candidate index is
local to a function; unsupported indices use an explicitly reported fallback.
The test CPU is separate from both the compiler binaries and their output.

## What is checked

All 65,536 input pairs are exercised for the two-byte arithmetic, bitwise, and
tile-offset kernels. Single-byte kernels exhaust all 256 inputs. Word kernels
use carry/sign/shift boundaries and reproducible generated inputs. There are
401,408 input cases across 14 reference routines, each checked against original
unoptimized IR and every compiled variant. Word input coverage is extensive,
not exhaustive over the complete 32-bit pair space.

Tests separately verify returned values, immutable arguments, stack balance,
scratch-write boundaries, actual assembled bytes, dynamic cycles, and independent
reference cycle formulas. Timing includes RTS, excludes the caller's JSR and
binary-mode setup, and assumes normal NMOS 6502 RAM access without external stalls. Branch
outcomes and page crossings are counted. The reference loops are aligned so
their documented formulas remain stable; generated-code layout is measured as
assembled. Scratch reservation and observed write extent are separate metrics.

## Current results

These are results for the tested routines, not a general optimality claim.
Bytes exclude alignment padding; cycle ranges are measured over the tested
inputs. The full CSV records every variant.

| Expression | Compiler bytes / cycles | Hand bytes / cycles | Compiler / hand scratch |
| --- | --- | --- | --- |
| Byte addition or subtraction | 6 / 14 | 6 / 14 | 0 / 0 |
| Byte `(a+b)>>1`, retaining carry | 7 / 16 | 7 / 16 | 0 / 0 |
| Byte `(a^b) \| ((a&b)>>1)` | 14 / 26 | 14 / 26 | 1 / 1 |
| Byte complement | 5 / 11 | 5 / 11 | 0 / 0 |
| Byte `x*3` | 7 / 16 | 7 / 16 | 0 / 0 |
| Join two nibbles | 13 / 22 | 13 / 22 | 1 / 1 |
| Word addition or subtraction | 13 / 26 | 13 / 26 | 0 / 0 |
| Word multiplication | 49 / 487–759 | 49 / 487–759 | 5 / 5 |
| Variable word left shift | 19 / 24–202 | 19 / 24–202 | 1 / 1 |
| Variable word right shift | 20 / 26–204 | 20 / 26–204 | 1 / 1 |
| Variable signed word right shift | 22 / 26–234 | 22 / 26–234 | 1 / 1 |
| Word tile offset `28*row+column` | 43 / 82 | 43 / 82 | 1 / 1 |

The first reference comparison exposed a 66-byte/105-cycle bitwise mix and a
34-byte/192-cycle multiplication by three. Bounded accumulator-plan selection
and coefficient search closed those gaps. Word candidates now close the
remaining measured gaps: constant multiply/add chains, shifts with one half in
A, and a variable product loop with its low accumulator in A. All fourteen
scalar routines match their hand-written references in this test layout.
Loop timing can change when a branch crosses a page; regression ceilings retain
the documented layout allowance rather than promising these cycles everywhere.

The genetic scheduling example in `compiler/examples/search_kernels.c` separately
demonstrates reduced live storage: with seed 123 and a 128-evaluation budget,
scratch drops from 10 bytes to 8 while code size and cycles remain unchanged.
Simple kernels that already match the references need not improve with more
search. Both improvements and remaining gaps are useful regression targets.

## Word selection and size/speed tradeoffs (previous ABI)

`compiler/tests/word_selection.rs` compares 713,391 original-defined input cases with
independent arithmetic, an ordinary C executable, and actual target bytes. It
executes 5,445,924 native calls across eleven policy/candidate images, including
every available forced candidate. Its CSV is
`compiler/target/word-selection-costs.csv`.

```sh
cargo test --manifest-path compiler/Cargo.toml --test word_selection -- --nocapture
```

Coverage includes 31 coefficients, exhaustive words for 3/28/256/65535,
exhaustive tile byte pairs, variable-product byte pairs plus word boundaries and
seeded pairs, all legal shift counts, and signed-defined cases. Truncation,
zero extension, shared results, and explicit byte-cast count barriers are
checked. Invalid original C16 shifts/overflow are excluded by the original IR
oracle rather than assigned invented semantics.

| Unsigned word expression | Size choice: bytes / measured cycles | Speed choice: bytes / measured cycles |
| --- | --- | --- |
| `x * 256u` | 7 / 15 | 7 / 15 |
| `x * 65535u` | 16 / 30 | 16 / 30 |
| `x * 32767u` | 50 / 742 | 63 / 139 |
| `x * 43690u` | 48 / 644 | 132 / 251 |

Constant multiplication explores bounded binary and signed-digit chains using
both representatives of a 16-bit coefficient. Multiply/add fusion handles
`28*r+c` as `((8*r)-r)*4+c` without a coefficient-specific template. Multiples
of 256 can operate solely on the surviving byte. Variable products offer both
operand orders, while variable shifts use one scratch byte and test zero count
before their loop. Constant shifts also get direct byte-transfer candidates.

Final ranking uses the emitted machine code. Loop timing remains unknown in
static statistics; measured loop costs above include the test layout's page
crossings. Prefix pruning is a bounded heuristic, and the generic candidate
remains available. These arithmetic patterns apply to supported pure scalar
shapes. Counted CFG loop plans are documented below; other CFG regions and
globally optimal code remain future work.

## Memory access baseline (previous ABI)

`compiler/tests/fixtures/memory_handwritten_6502.s` adds six independently written memory
routines. `compiler/tests/memory_reference.rs` compares results, logical operand access
order, untouched bytes, stack balance, linked sizes, executed cycles, and scratch
against optimized and unoptimized output. It executes 55,512 function calls and
writes `compiler/target/memory-handwritten-costs.csv`.

```sh
cargo test --manifest-path compiler/Cargo.toml --test memory_reference -- --nocapture
```

| Operation | Optimized bytes / cycles | Hand bytes / cycles | Compiler / hand scratch |
| --- | --- | --- | --- |
| Fixed-address `peekw` (including `$ffff` wrap) | 8 / 16 | 8 / 16 | 0 / 0 |
| Dynamic-address `peekw` | 12 / 31–32 | 12 / 31–32 | 0 / 0 |
| Fixed `pokeh`, then `peekw` (including wrap) | 13 / 23 | 13 / 23 | 0 / 0 |
| Dynamic `pokeh`, then `peekw` | 17 / 42–43 | 17 / 42–43 | 0 / 0 |

All six routines now match their hand-written references in bytes, measured
cycles, and scratch. The dynamic generated and hand routines each use one
additional hardware-stack byte, recorded separately from zero-page scratch.
Before this pass, dynamic reads cost 36 bytes / 61–62 cycles / 6 scratch bytes;
dynamic high-byte replacement followed by a read cost 62 / 102–103 / 6.

Typed CFG copy propagation removes same-type parameter copies. Native lowering
uses existing word slots as indirect pointers, keeps single-use terminal reads
in the return registers, and omits unnecessary fallthrough jumps. Machine
constant tracking removes redundant immediate loads and selects one-byte index
steps when exact register values prove them equivalent. Volatile reads retain
their original width and order, including when the returned word is narrowed.
Tests enforce exact hand-cost equality for these routines and unchanged O0
baselines; matching this corpus is not a claim of globally optimal code.

Access traces count explicit operand loads/stores, not every NMOS dummy bus
read. Page-crossing timing is included. The larger memory suite separately
exhausts all word values at ordinary, page-boundary, and wrapping addresses in
both optimization modes, and checks high/low significance in both byte orders.


## Array lookup baseline (previous ABI)

`compiler/tests/arrays.rs` contains independent handwritten byte, word, and signed-word
lookup routines using a full 16-bit index. They add the linked table base with
carry; word indexing doubles both index bytes before address formation. All use
two pointer bytes of zero-page scratch. The word references also use one
balanced stack byte to retain the low result while reading the high byte.

| Lookup | Optimized compiler bytes / measured cycles | Hand bytes / measured cycles | Scratch, both |
| --- | --- | --- | --- |
| Byte, 300-entry table | 19 / 33 | 19 / 33 | 2 |
| Unsigned word, 300-entry table | 31 / 61 | 31 / 61 | 2 |
| Signed word, 300-entry table | 31 / 61 | 31 / 61 | 2 |

These three full-index routines now match the handwritten baseline. Byte lookup
fell from 27 bytes / 45 cycles to 19 / 33; word lookup fell from 35 / 65–66 to
31 / 61 in this layout. The compiler now adds the table base while forming the
pointer, avoiding the extra index copy. Word scaling keeps intermediates in
A/Y/X. An odd-aligned word whose first byte ends a page adds one indirect-Y load
cycle; regression ceilings allow that cycle rather than assuming table alignment.
The CSV is `compiler/target/array-costs.csv`.

The suite checks 10,646 source-defined transactions using ordinary Clang and GNU
GCC, original and transformed IR, and O0/O1-without-machine-optimization/O1 native
code. Every native transaction checks all 909 bytes of mutable array storage,
plus returns, argument preservation, stack balance, and permitted writes.
Coverage includes all 300 lookup indices, byte write values, word carry/sign
boundaries, seeded words, index127/128/255/256, zero-filled initializers, nested
calls, loops, short-circuited invalid indices, and effectful index expressions.
Three additional assembled checks cover table folding and dead data. Together
these add 32,841 native executions, including the handwritten lookup calls.


### Direct indexed lookup and range proofs

`compiler/tests/arrays.rs` also checks an independent absolute,Y reference pair, repeated
with different table bases to exercise page crossings. The optimized backend
matches all four reference routines:

| Lookup | Compiler and hand bytes | Measured cycles | Scratch, both |
| --- | --- | --- | --- |
| Byte, byte parameter into a 300-entry table | 7 | 15–16 | 0 |
| Word, word parameter into a 128-entry table | 12 | 23–25 | 0 |

These are two tested addressing patterns, not a claim about arbitrary array
expressions. A byte index or a sufficiently small object extent proves that the
scaled offset fits Y. Numeric masks and other conservative bounds extend that
choice to larger objects. The word path reads symbol,Y and symbol+1,Y without
altering Y, preserving address carry and returning in A/X without stack use.
Both reads include actual NMOS page-cross penalties; paired table bases ensure
the test reaches the maximum shown. See `compiler/target/array-index-costs.csv`.

The added matrix has 11,257 source-defined cases and 34,539 native executions.
It compares Clang/GNU C, original and transformed IR, three generated-code modes,
and the handwritten routines. Each native transaction checks all 1,421 mutable
bytes. Tests cover byte index255, word index127, wider word offsets that must
retain full arithmetic, promoted sums, masks/casts, skipped invalid indexes,
read-before-write, nested stores, and full-word values shared with masked indexes.
The complete array suite now performs 67,380 native executions.

The static bound tests additionally check 655,360 exhaustive byte-pair/word
inputs. Signed negatives retain large unsigned bit-pattern bounds; arithmetic
only tightens a bound when wrapping cannot occur, and mutable local loads do
not inherit initial values across loops.

The indexed-addressing milestone reduced `compiler/examples/array_kernels.c`:
`tile_color` from 47 to 27 instruction bytes, `advance_voice` from 213 to 109,
and `set_voice_level` from 114 to 62. Range narrowing and conversion cleanup now
reduce those same functions further to 13, 75, and 26 bytes, respectively.
Broader CFG register allocation and further address reuse remain opportunities.


## Contract validation and code costs (previous ABI)

`compiler/tests/contracts.rs` adds 23,858 native executions. Its 5,942 valid source cases
run in four combinations of optimization and debug checking (23,768 calls).
The remaining checks exercise explicit failures, precondition ordering, loop
iterations, proven/inlined calls, and signed predicates with stable site IDs.
Ordinary and checked-C snapshots agree under Clang and GNU GCC on the supported
input domains. Twelve checked-host runs also verify C16 signed/unsigned
predicate conversions and failure IDs.

`compiler/examples/contracts.c` illustrates the resulting release costs: a word-table
lookup with an unproved `index < 128u` assumption uses 12 instruction bytes and
zero scratch. A constant caller returns its table value in 6 bytes with no
runtime check, including debug mode. A proved mask adds no refinement copy;
the corresponding masked lookup is now 16 bytes with one scratch byte (18 bytes
before the register-loop milestone, originally 24). Scalar functions regain the
normal selector after contract resolution, so the byte multiplication-by-three example
remains 8 bytes / 18 cycles / zero scratch. Debug guards add explicit comparison
and failure-path code; they are measured separately from release code.

Static tests additionally cover no self-proof, changing values across branches
and loops, conjunctions using prior facts, signed interval splits, known bits,
constant false/unproved diagnostics, and exhaustive word-pattern comparison
checks. Storage tests distinguish parameter/constant refinement aliases, stable
local snapshots that may now share storage, and computed roots that retain
conservative allocation.

## Range-aware arithmetic narrowing (previous ABI)

`compiler/tests/narrowing.rs` compares original and optimized IR, Clang/GNU C, assembled
6502 code, and seven independently written assembly routines. All interfaces
below return a full word in A/X; the compiler uses byte arithmetic internally.
The corpus contains 164,277 original-defined cases and runs 1,475,389 native
executions across ten mode/candidate images, including the handwritten routines
and 42 deliberate debug failures.

| Kernel and valid domain | Compiler / hand bytes | Compiler / hand measured cycles | Compiler / hand scratch |
| --- | --- | --- | --- |
| `3*x`, `x < 16` | 10 / 10 | 20 / 20 | 0 / 0 |
| `a+b`, both at most 100 | 9 / 9 | 18 / 18 | 0 / 0 |
| `a-b`, `128 <= a <= 200`, `b < 128` | 9 / 9 | 18 / 18 | 0 / 0 |
| `(x & 15)*3`, every word | 14 / 14 | 25 / 25 | 1 / 1 |
| `(a & 15) \| (b & 240)` | 16 / 16 | 26 / 26 | 1 / 1 |
| `x >> n`, `x < 256`, `n < 8` | 14 / 14 | 19–66 / 19–66 | 0 / 0 |
| `x << n`, `x < 16`, `n < 4` | 14 / 14 | 19–38 / 19–38 | 0 / 0 |

The suite runs O0/O1 release/debug builds, generic lowering, both selection
objectives, and every available release candidate. It checks full-width data
writes, prior uses, reassignment, joins, loop mutation, signed shifts, word-sized
counts, repeated/nested shift fragments, and deliberately invalid debug inputs.
Word operations that can overflow a byte, underflow, expose high bits, or accept
counts 8..15 remain in the differential corpus as narrowing barriers.

The cost assertions include the exact branch-page penalties of each assembled
shift loop; static timing remains unknown for those loops. These are measured
matches for these seven routines, not a global optimality claim. The report is
`compiler/target/narrowing-costs.csv`; the standalone ordinary-C example is
`compiler/examples/range_kernels.c`.

## Historical first loop milestone (`39d42e7`, previous ABI)

At commit `39d42e7`, `compiler/tests/loops.rs` checked 6,130 original-defined transactions
and 26,060 guarded native executions. Four compiled modes separated unoptimized
code, C-level optimization with generic lowering, full optimization, and debug
guards. Both Clang and GNU GCC supplied result and complete mutable-data
snapshots. Device reads/writes were also checked in their exact order.

That corpus covered every byte count for the basic loops, word count 256, word
wrap/borrow, byte wrap, signed updates, strided offsets, invariant calculations,
changing arrays/locals, nested loops, break/continue, saved old values, and
effects between a load and its update. Zero-trip cases included expressions that
would have signed overflow or invalid shift counts if speculated, and contracts
that must fail only after entering the body.

At that milestone, these four independently written routines beat the compiler.
This historical table shows the measured maximum at count 255; the hand loops
and source table were page-aligned, while generated costs included their actual
linked placement.

| Loop | Compiler bytes / max cycles | Hand bytes / max cycles | Compiler / hand scratch |
| --- | --- | --- | --- |
| Sum counter values | 107 / 27,376 | 35 / 6,658 | 12 / 2 |
| Fill byte array | 81 / 16,923 | 22 / 3,337 | 8 / 0 |
| Copy byte array | 92 / 21,003 | 23 / 4,354 | 8 / 0 |
| Sum byte array | 114 / 29,926 | 37 / 7,168 | 12 / 2 |

Strided multiplication improved from unoptimized 278 bytes / 47,893 maximum
cycles to 129 / 7,522 at the largest tested count of 64. Register-resident loop
state and eliminating remaining copies were the clearest gaps against the hand
references at that point.

The same `compiler/examples/loop_kernels.c` compiled with the previous compiler commit
(`851f179`) and `39d42e7` gave a separate O1-to-O1 comparison:
`fill_row` 160→81 bytes, `fill_spaced_tiles` 206→102, and `accumulate_pitch`
249→158. Those reductions included the combined C-level and native lowering changes.

Hoisting total invariant work can increase zero-trip setup cost. At that
milestone, the invariant arithmetic example changed from 87 unoptimized cycles
at count zero to 587 optimized cycles, while its measured maximum fell from
21,047 to 2,635.
Recurrences also require extra word locals. Future profitability choices must
account for trip counts, storage, and competing CFG expression plans rather
than treating every legal transformation as an unconditional cost improvement.

## Register-counted loop milestone (`240f324`, previous ABI)

At commit `240f324`, `compiler/tests/loops.rs` checked 11,263 original-defined transactions
and 76,294 guarded native executions: 76,282 successful returns and 12 deliberate
debug failures. Six full-program modes covered O0, C-level optimization without
machine optimization, optimized generic lowering, size selection, speed
selection, and debug checks. Three additional images exercised every available
forced candidate, including candidate zero, only for functions that exposed it.

Regenerate the current measurements with:

```sh
cargo test --manifest-path compiler/Cargo.toml --test loops -- --nocapture
```

The resulting `compiler/target/loop-costs.csv` records actual selected candidate
names, linked instruction bytes, dynamic cycle ranges, allocated and written
scratch, and execution counts. The table below records `240f324`; this CSV is
regenerated for the current compiler and corpus. Later candidate additions can
change execution counts and linked placement without changing these historical
measurements.

Each table cell below gives **instruction bytes / measured cycles / zero-page
scratch bytes**. Counts span 0 through 255. Generic lowering uses the same
optimized C-level IR and machine passes as selection, with specialized loop
plans disabled.

| Loop | Selected plan | Optimized generic | Independent hand reference |
| --- | --- | --- | --- |
| Sum counter values | 30 / 26–5,505 / 1 | 57 / 36–15,336 / 7 | 35 / 30–6,658 / 2 |
| Fill byte array | 22 / 21–3,337 / 0 | 43 / 47–7,187 / 4 | 22 / 21–3,337 / 0 |
| Copy byte array | 23 / 21–4,421 / 0 | 50 / 47–9,806 / 4 | 23 / 21–4,354 / 0 |
| Sum byte array | 32 / 26–6,082 / 1 | 62 / 36–17,190 / 7 | 37 / 30–7,168 / 2 |

Fill and copy match the reference sizes and scratch use. The selected sum plans
keep the high accumulator byte in X and the low byte in one zero-page slot,
making them smaller than these independent references. Generic CFG copy
coalescing also reduces code and storage when a specialized plan is unavailable.
These results concern the recognized counted-loop shapes, not arbitrary loops
or globally optimal assembly.

The hand routines and their source table are page-aligned. Generated code uses
its actual linked branch and table placement. At `240f324`, the copy plan's 67
additional maximum cycles came from its unaligned source table's indexed reads;
its instruction sequence has the same base timing as the reference. Every
counted candidate is checked against an independent exact cycle formula that
includes branch crossings, table crossings, and carry-dependent high-byte
increments. The `Fastest` policy selects the same plans here: static loop cycle
totals are unknown, so its ranking falls back to code size and scratch. The
dynamic cycle measurements above are validation evidence.

The corpus compares ordinary Clang/GNU C, original and transformed IR, and
actual assembled code, including complete mutable-data snapshots, immutable
arguments, stack balance, and write guards. Renamed kernels, reordered and
word-padded parameters, different table labels, and `for`/`while` variants
exercise recognition independently of source names. Tests also cover exact
self-copy read/write order, overlapping copies, stores before and after reads,
nonzero and byte-truncated accumulators, saved values across stores and branches,
all signed comparison operators, full-word comparison barriers, and invalid
debug inputs. Unsupported shapes retain the generic candidate.

At `240f324`, the same `compiler/examples/loop_kernels.c` improved further from the first
loop milestone: `fill_row` 81→22 instruction bytes, `fill_spaced_tiles` 102→68,
and `accumulate_pitch` 158→110. The remaining gaps included more general loop
register allocation and profitability decisions for invariant work and
recurrence setup.

## Arithmetic selection milestone (`166dd80`, previous ABI)

`compiler/tests/cfg_expressions.rs` checks 223,100 original-defined transactions and
1,625,304 native executions, including four deliberate debug failures. Five
full-program images cover O0, optimized generic lowering, Best, Fastest, and
debug contracts. Two additional images exercise each available forced candidate
only where it exists. Three independently written gated arithmetic routines
provide reference sizes, scratch use, and exact cycle formulas.

Regenerate these measurements with:

```sh
cargo test --manifest-path compiler/Cargo.toml --test cfg_expressions -- --nocapture
```

The report is `compiler/target/cfg-expression-costs.csv`. The corpus includes
every unsigned word input for multiplication by three on both branch paths,
every byte product pair, and boundary/seeded inputs for full-word products,
signed and unsigned shifts, casts, live shared values, local mutation, repeated
shift labels, and arithmetic within loops. Ordinary Clang/GNU C, original IR,
optimized IR, and guarded native execution agree. Inputs with invalid shift
counts also exercise skipped branches; no undefined operation is speculated.
Debug failure tests include values whose low byte would satisfy the assumption.

Each table cell gives **instruction bytes / measured cycles / zero-page scratch
bytes**, including the gate and complete function return. Generated timing uses
actual linked placement; the hand references are page-aligned. Both branch paths
are included in the cycle ranges.

| Gated kernel | Best | Optimized generic | Independent hand reference |
| --- | --- | --- | --- |
| Word `x*3` | 49 / 32–71 / 5 | 74 / 32–547 / 8 | 31 / 18–47 / 1 |
| Word `x>>n`, `n < 16` | 61 / 38–253 / 8 | 68 / 38–302 / 7 | 30 / 18–211 / 1 |
| Word `x*32767` | 76 / 32–796 / 8 | 76 / 32–796 / 8 | 33 / 18–46 / 1 |

The shift result illustrates a storage tradeoff: code size and maximum measured
cycles improve, but declared scratch increases from seven bytes to eight. Plans
use a disjoint scratch tail while the existing CFG value allocation stays
reserved. The hand references retain a substantial advantage in branch setup,
copies, and register allocation.

For `x*32767`, a forced `cfg-expression-speed` candidate uses **91 bytes,
32–169 cycles, and five scratch bytes**. This is a genuine size/speed tradeoff
against the 76-byte generic plan. The independent hand routine instead uses
`(x & 1)*32768 - x` modulo 65536; its 33-byte result remains an optimization
target. Local speed selection can compare known expression timing, but static
whole-CFG timing remains unknown. Consequently Best and Fastest both choose the
smaller generic function here; measured test inputs do not supply a branch
frequency model to the selector.

Selection operates on one pure instruction at its original execution point.
It retains typed operand snapshots and leaves stores, guards, device accesses,
and control flow in place. Generic lowering remains candidate zero, and whole
functions compete after machine optimization. This milestone adds no expression
fusion, instruction scheduling, or general CFG register allocator.

In the unchanged `compiler/examples/loop_kernels.c`, `accumulate_pitch` falls from 110 to
85 instruction bytes and from eleven to eight scratch bytes relative to
`240f324`. Broader register allocation and trip-count profitability remain work.

The existing loop corpus now runs **81,828 native executions** over the same
11,263 original-defined transactions across nine compiled images. Additional
available CFG candidates add 5,534 executions relative to `240f324`; the
historical counted-loop measurements above remain unchanged. The narrowing
corpus likewise gains 296 executions of newly available candidates, reaching
1,475,389 native calls over its existing 164,277 source-defined cases.

## Binary-mode ABI milestone measurements

The caller now establishes D clear before entering a generated routine.
Removing the routine-entry `CLD` saves one instruction byte and two entry cycles
in every lowering mode, including O0, generic and forced candidates. The output
hook may still clobber D; generated code retains its explicit `CLD` after that
external call so the routine continues and returns in binary mode. The test CPU
starts with D clear, keeps other incoming flags hostile, and checks D on return.
Independent handwritten references use the same entry contract.

These selected optimized results come from the regenerated memory, array,
narrowing, loop and CFG-expression CSVs named above. They include complete
function returns and actual linked placement; scratch is the private zero-page
extent. All 15,857,534 native corpus executions remain covered, excluding the
repeated test-CPU support fixtures.

| Kernel | Instruction bytes | Measured cycles | Scratch bytes |
| --- | ---: | ---: | ---: |
| Fixed-address `peekw` | 7 | 14 | 0 |
| Dynamic-address `peekw` | 11 | 29–30 | 0 |
| Full-index byte lookup | 18 | 31 | 2 |
| Full-index word lookup | 30 | 59–60 | 2 |
| Direct indexed byte lookup | 6 | 13–14 | 0 |
| Direct indexed word lookup | 11 | 21–23 | 0 |
| Narrowed `3*x`, `x < 16` | 9 | 18 | 0 |
| Narrowed `x>>n`, `x < 256`, `n < 8` | 13 | 17–64 | 0 |
| Counted index sum | 29 | 24–5,503 | 1 |
| Counted byte fill | 21 | 19–3,335 | 0 |
| Counted byte copy | 22 | 19–4,540 | 0 |
| Counted byte sum | 31 | 24–6,201 | 1 |
| Gated word `x*3` | 48 | 30–69 | 5 |
| Gated word `x>>n`, `n < 16` | 60 | 36–251 | 8 |

Dynamic timings are remeasured rather than obtained by subtracting two from old
maxima. Shrinking earlier routines changes branch and table placement: the byte
copy now reaches 4,540 cycles in this linked image despite its smaller body.
Exact reference formulas and counted-plan checks include those page crossings.
The dynamic word read also retains its one balanced hardware-stack byte.

The gated `x*32767` tradeoff remains: the forced speed candidate uses 90 bytes,
30–167 cycles and five scratch bytes; Best/Fastest choose the 75-byte generic
function (30–794 cycles, eight scratch bytes) because static whole-CFG timing is
unknown. In `compiler/examples/loop_kernels.c`, the current sizes are 21 bytes for
`fill_row`, 67 for `fill_spaced_tiles`, and 84 for `accumulate_pitch`.

## Carry dataflow through branches and loops

The machine optimizer now removes carry setup when all incoming paths already
provide the required value. Entry carry remains unknown. This is a C-only flag
analysis: it follows `BCC`/`BCS`, explicit setup and zero comparisons, without
register-range assumptions. Arithmetic, shifts, calls and restored status
discard the fact; word carry chains retain their required behavior.

Compared with `fe57fa2`, unchanged example functions shrink as follows. These
are complete function instruction bytes, with the same selection policy.

| Example function | Before | After |
| --- | ---: | ---: |
| `control_flow.c`: `animate` | 56 | 55 |
| `loop_kernels.c`: `fill_spaced_tiles` | 67 | 66 |
| `loop_kernels.c`: `accumulate_pitch` | 84 | 83 |
| `carry_kernels.c`: `add_below` | 54 | 53 |
| `carry_kernels.c`: `subtract_at_least` | 54 | 53 |
| `carry_kernels.c`: `accumulate` | 48 | 47 |

Each removed setup saves one byte and two executed cycles; loop-body savings
repeat per iteration. Full-function timing can also change with page placement.
The already selected counted fill remains 21 bytes, with no extra elimination.
The existing loop corpus also measures the generic `count_sum` dropping from
56 to 55 bytes and from 15,334 to 14,824 maximum cycles: 510 cycles saved across
255 iterations. These full-function measurements exclude entry wrappers.

`cargo test --manifest-path compiler/Cargo.toml --test carry -- --nocapture` regenerates `compiler/target/carry-costs.csv`.
Its 21 machine snippets cover every byte pair and both incoming carry values,
executing original and optimized code: 5,505,024 native calls. The comparison
captures A/X/Y, full status and scratch, including conflicting joins/backedges,
unknown entries, local/external calls, cross-directive jumps/calls, shifts,
status restores and word carry chains. An address-taken callback regression
passes a helper address to an external indirect dispatcher with conflicting
carry; it reproduced a miscompile before the independent-entry fix. Counts
exclude repeated CPU fixtures.

| Machine snippet | Bytes before → after | Measured cycles before → after |
| --- | ---: | ---: |
| Repeated carry setup | 11 → 9 | 62 → 58 |
| Carry branches | 16 → 14 | 59–61 → 57–59 |
| Known-clear loop | 16 → 15 | 68–117 → 66–101 |

Bytes include the snippet's final return. These cycle measurements include
identical external entry wrappers and register/status capture in both versions.
They are useful paired measurements, not standalone function timing.

Another 138,665 defined C cases agree with Clang, GNU GCC, original/optimized IR,
O0, optimized generic, Best and independent handwritten routines, adding
554,660 native calls for a total of **6,059,684** new executions. Word addition
matches its hand reference at 13 bytes / 26 cycles. At this milestone the
guarded byte sum/difference used 83 bytes versus 12 handwritten, and the word
loop used 42 versus 33. The following milestone closes the guarded arithmetic
gap; broader register allocation remains work. Twenty-five structural unit tests also cover
conservative bailouts, decimal-mode independence, bounds and idempotence.

## Whole return expressions in pure branching functions

The `pure-byte-cfg` candidate preserves typed path snapshots and selects complete
return expressions instead of materializing each CFG instruction separately.
Direct byte comparisons retain A and supply carry to arithmetic. The source in
`compiler/examples/carry_kernels.c` is unchanged; compared with `106bff5`:

| Function | Previous bytes / scratch | Selected bytes / scratch | Hand bytes / scratch | Selected cycles |
| --- | ---: | ---: | ---: | ---: |
| `add_below` | 53 / 8 | 9 / 0 | 9 / 0 | 15–17 |
| `subtract_at_least` | 53 / 8 | 9 / 0 | 9 / 0 | 15–17 |
| `guarded_sum` | 83 / 8 | 12 / 0 | 12 / 0 | 17–18 |

The original generic lowering remains candidate zero: 32–73 measured cycles
for either single-arm kernel, and 73–75 for `guarded_sum`. The selected add uses
only `LDA; CMP; BCS; ADC; RTS`. No scratch copies or high-byte arithmetic remain.
A second add layout uses 10 bytes and 14–18 cycles, illustrating the tradeoff
between paths; Best/Fastest choose the smaller variant because static timing
for branches is unknown. The hand fixture deliberately places one taken branch
across a page; exact timing checks account for the linked addresses rather than
requiring identical cycle ranges at different placements.

`cargo test --manifest-path compiler/Cargo.toml --test guarded_bytes -- --nocapture` regenerates
`compiler/target/guarded-bytes-costs.csv`. It checks 1,010,922 defined source cases against
independent arithmetic, Clang, GNU GCC and original/optimized IR. O0, optimized
IR without machine optimization, generic, Best, Fastest, debug and every
available candidate run as assembled code, alongside three independent hand
references: **9,658,705 native executions**, including two deliberate debug
failures that are excluded from the cost CSV. All value/limit byte pairs run
with six representative addends/decrements; remaining cases cover nested
branches, saved locals, mixed byte/word argument layouts, signed/full-width
fallbacks, casts before shifts, full-width averages and guards.

The candidate also reduces a nested direct comparison to 20 bytes / zero
scratch and a saved-value branch to 11 bytes / zero scratch. Nine structural
tests cover predicates, path snapshots, argument layout, N/Z reuse, bounds and
fallbacks. Recognition is deliberately limited to small pure acyclic byte-return
functions; loops, memory effects, guards and wider returns retain existing plans.

## Invariant word accumulation

The counted-loop recognizer now accepts a zero-initialized unsigned word sum
with an immutable parameter or constant addend. It proves the same byte counter
and exact trip count as existing counted plans, then keeps the sum in A/X and
the countdown in Y. The source function's result is unchanged. Compared with
`74602d8`, the `accumulate` example has these complete-function costs:

| Lowering | Instruction bytes | ZP scratch | Extra hardware-stack bytes | Measured cycles, counts 0..255 |
| --- | ---: | ---: | ---: | ---: |
| Previous / generic | 47 | 5 | 0 | 34–12,019 |
| Selected stack candidate | 20 | 0 | 1, balanced | 16–6,134 |
| Scratch candidate | 22 | 1 | 0 | 16–5,879 |

Both candidates initialize the result with `LDA #0; TAX`, check zero iterations,
and propagate carry through the complete word addition. The stack plan uses
`PHA`/`PLA` to retain the low result during the high addition; the scratch plan
uses `STA`/`LDA` and saves one cycle per iteration. Best/Fastest retain the size
fallback for unknown dynamic timing and choose the 20-byte plan. Candidate 1
selects the faster scratch plan for this example; existing candidates elsewhere
keep their indices.

With no page-crossing penalties, zero iterations take 16 cycles. For positive
count `n`, the stack plan takes `14 + 24*n` cycles and the scratch plan takes
`14 + 23*n`. The independent hand fixture forces both zero-trip and backedge
page crossings; tests account for actual linked addresses, immediate versus
zero-page operands, and constant bounds instead of subtracting a fixed amount
from old timing results.

`cargo test --manifest-path compiler/Cargo.toml --test invariant_sums -- --nocapture` regenerates
`compiler/target/invariant-sums-costs.csv`. Its 271,765 defined cases cover all 65,536 word
addends at counts 0, 1, 2 and 3, plus every byte count over 19 word boundaries.
Clang, GNU GCC, original/optimized IR, every native candidate, and two handwritten
routines agree across **2,976,987 native executions**, including two deliberate
debug failures excluded from the cost CSV. Tests also cover reordered mixed-width
parameters, byte addends followed by hostile argument bytes, constants, signed
addends into unsigned sums, local aliases and both addition orders. Mutated
steps, truncated/seeded/signed accumulators, nonunit counters, volatile access
traces and debug guards verify the fallback boundaries. Every selected loop's
byte size, scratch extent, stack balance/depth and linked cycle model is checked.

Six structural tests supplement the native corpus. General recurrences,
nonzero initial sums, loop-to-multiply conversion and trip-count-aware candidate
ranking remain future work. The existing guarded-byte corpus also gains 260
executions of new loop candidates, reaching 9,658,965 calls over its unchanged
source cases. Total native corpus coverage is now 34,553,170 calls, excluding
repeated CPU-support fixtures.

## Whole-program power-of-two arithmetic

These power-of-two milestone measurements use the separate whole-program ABI: arguments and results
occupy static memory, and callers enter in binary mode. Each handwritten
routine uses the same memory ABI. The table counts the complete isolated CODE
segment, including required arithmetic helpers in the previous compiler; it
does not charge helpers repeatedly in whole-program size measurements. Cycles
include the final RTS and exclude the test caller's setup.

| C expression | Previous bytes / cycles | Current bytes / cycles | Handwritten bytes / cycles |
| --- | ---: | ---: | ---: |
| `uint8_t * 8` | 41 / 197 | 10 / 20 | 10 / 20 |
| `uint8_t / 8` | 93 / 811–946 | 37 / 90 | 10 / 20 |
| `uint16_t / 8` | 97 / 817–1,168 | 36 / 90 | 25 / 46 |
| `int16_t / 8` | 177 / 865–1,240 | 72 / 127–148 | 50 / 59–67 |
| `int16_t % 8` | 177 / 865–1,240 | 54 / 51–74 | 36 / 25–42 |
| `uint32_t / 256` | 177 / 2,573–3,893 | 44 / 62 | 24 / 36 |

The byte multiply matches its hand reference. Other sequences still have
avoidable copies, loop overhead and promoted-width work; the table deliberately
retains those gaps. Constant powers become shifts/masks with signed corrections
for C division/remainder. Signed multiplication is lowered directly to machine
operations without changing it to a potentially undefined C left shift.

`cargo test --manifest-path compiler/Cargo.toml --test power_of_two -- --nocapture` regenerates
`compiler/target/power-of-two-costs.csv` for all eleven expressions. Set
`EIGHTBIT_POWER_BASELINE_COMPILER` to a saved pre-change compiler executable to include the
previous compiler in the comparison. The full run covered **1,543,695 cases**
and **2,814,786 native arithmetic executions**, excluding CPU harness self-tests.
It includes all byte values, exhaustive signed/unsigned word quotients and
remainders at representative powers, U32 boundaries/random inputs, constant
operand order, zero/one, negative/non-power fallbacks, in-place destinations,
volatile/effectful operands, accumulator forwarding, branch relaxation and
all valid variable-shift counts. Raw and optimized C/IR modes are checked.
Independent Rust arithmetic supplies expected values; eleven handwritten
routines and the saved old compiler add 42,888 benchmark executions.

## Whole-program ranges and contracts

The next pass carries intervals and known bits through branches, exact field
loads and loop joins, then uses those facts to narrow promoted arithmetic.
All 256 byte inputs match both independent arithmetic and handwritten routines
using the identical static-memory ABI:

| Expression | Before bytes / cycles | After bytes / cycles | Handwritten bytes / cycles |
| --- | ---: | ---: | ---: |
| `uint8_t / 8` | 37 / 90 | 10 / 20 | 10 / 20 |
| `uint8_t % 8` | 25 / 36 | 9 / 16 | 9 / 16 |

`cargo test --manifest-path compiler/Cargo.toml --test c99_contracts` regenerates `compiler/target/c99-contract-costs.csv`.
The suite also exhausts signed word division/remainder, byte-pair averages,
word clamp/mask/branch bounds, and checks mutable joins, loops, overlapping
stores, calls, original-value guards, failure sites, unreachable proofs and
host portability. The before measurements use the saved `f5d0e4d` compiler.

## Exact byte-by-byte products

Unsigned byte inputs now use an eight-round multiplication while preserving
the full word result. Same-type snapshot forwarding and direct return stores
remove surrounding copies. All figures include the final RTS and use the same
static argument/result ABI, with page placement controlled by the test:

| Variant | Code bytes | Minimum cycles | Mean cycles | Maximum cycles |
| --- | ---: | ---: | ---: | ---: |
| Saved compiler before this stage | 93 | 547 | 623 | 699 |
| Current compiler | 32 | 152 | 172 | 192 |
| Independent handwritten reference | 30 | 155 | 175 | 195 |

The compiler uses one byte of its existing zero-page scratch; the hand routine
uses its output slot and no scratch. This explains the size/speed tradeoff.
`cargo test --manifest-path compiler/Cargo.toml --test widening_mul -- --nocapture` regenerates
`compiler/target/widening-mul-costs.csv`; set `EIGHTBIT_WIDENING_BASELINE_COMPILER` to a
saved compiler binary to include the old implementation.

The independent suite covers all 65,536 byte pairs, operand order, word/U32
results, signed-defined domains and general fallbacks, volatile/call ordering,
mutable temporary reuse, source mutations, wrapped loops and original-value
contract checks. The baseline-enabled run executes 1,177,256 native calls and
compares strict Clang/GCC byte streams. Structural/type tests separately enforce
the exact widening operation and conservative copy propagation.

## Forward byte-fill loops

The compiler recognizes `while (count) { *p++ = value; --count; }` from its
memory effects and private-local recurrence, without recognizing function
names. Unsigned byte/word counts and invariant byte values lower to one shared
page-fill helper. Zero-trip behavior, final pointer/count values, memory aliases,
and original load/store ordering remain covered by independent tests.

The standalone `measure(uint8_t *, uint8_t, uint16_t)` includes the entire helper
in its **65-byte** cost, versus **102 bytes** before this stage. An independent
hand-written implementation using the same argument ABI occupies **42 bytes**.
The generated code uses four existing scratch bytes for pointer/count; the
hand version uses two for its pointer. Neither allocates an extra runtime.

| Fill length | Previous cycles | Current cycles | Hand-written cycles |
| ---: | ---: | ---: | ---: |
| 0 | 19 | 19 | 40 |
| 1 | 151 | 86 | 51 |
| 255 | 33,679 | 3,388 | 3,353 |
| 256 | 33,811 | 2,898 | 2,863 |
| 257 | 33,943 | 2,909 | 2,874 |
| 1,024 | 135,187 | 11,373 | 11,338 |
| 2,016 | 266,131 | 22,758 | 22,723 |
| 8,192 | 1,081,363 | 90,473 | 90,438 |
| 32,768 | 4,325,395 | 361,673 | 361,638 |

The page path explains why 256 bytes takes fewer cycles than 255: it uses Y
wrapping to terminate a complete page instead of also decrementing X per byte.
Figures include return and setup. The retained entry zero-count test makes the
empty generated case faster; the nonempty generated cases are 35 cycles behind
the hand implementation at the tested placement.

`cargo test --manifest-path compiler/Cargo.toml --test byte_fill -- --nocapture` regenerates `compiler/target/byte-fill-costs.csv`.
`EIGHTBIT_FILL_BASELINE_COMPILER` optionally names the saved previous compiler.
The suite covers all byte values, counts 0–1,023, page offsets, the largest valid
native test RAM extent, mutable header live-outs, aliased locals and loads,
volatile transactions, calls, early exits, and mismatching loop forms. Strict
Clang/GCC streams cover word-count boundaries through 65,535. Such a full-range
write would overwrite the executable and stack on a flat native 64 KiB target,
so actual 6502 executions use disjoint valid RAM and test up through 32,768 bytes.

## Scratch-pointer and register reuse

The whole-program backend reuses proven scratch pointers within straight-line
regions and tracks physical frame bytes through local/argument/value aliases.
It can use the same pointer for a byte load and subsequent store. Unknown or
indirect writes, calls and control-flow edges invalidate pointer knowledge;
offset arithmetic that changes carry remains explicit. N/Z liveness allows
private accumulator reloads and repeated Y loads to disappear only when their
flags are redundant or unused. User and volatile transactions stay observable.

`compiler/tests/pointer_reuse.rs` compares generated instructions with an independent
same-ABI reference in `compiler/tests/fixtures/pointer_reuse_handwritten_6502.s`. The
table uses a page-aligned pointer; cycles include RTS but not caller JSR. The
CSV also measures page-crossing pointers, adding up to one cycle for the flag
update and two for the adjacent-field sum in both generated and hand code.

| Kernel | Previous bytes / cycles | Current bytes / cycles | Hand bytes / cycles |
| --- | ---: | ---: | ---: |
| `p[32] |= 8` | 37 / 59 | 19 / 35 | 19 / 35 |
| `(uint16_t)p[4] + p[6]` | 68 / 98 | 58 / 84 | 30 / 48 |

The flag update now matches the reference; the sum still has avoidable
promotion and temporary-storage work. All variants use the existing scratch
allocation. `cargo test --manifest-path compiler/Cargo.toml --test pointer_reuse -- --nocapture` writes
`compiler/target/pointer-reuse-costs.csv`; `EIGHTBIT_POINTER_BASELINE_COMPILER` optionally
adds execution and cost comparisons with a saved compiler.

The corpus compares 1,136 complete byte-state cases per Clang/GCC and per
raw/optimized native build. It covers equal/overlapping pointers, direct and
escaped pointer mutation, branches, loops, calls, aggregate helpers and offsets
255/256. Exact access traces check volatile pointees and the four byte reads
and four writes of a volatile pointer object. Separate native cases exercise
page boundaries and word accesses wrapping from `$FFFF` to `$0000`. Machine
tests cover colored-slot aliases, scratch spelling/offset aliases, observed
flags and chained load elimination.

## Small-leaf inlining and private-local cleanup

Whole-program compilation can now inline bounded straight-line helpers and
remove their parameter stores after all reads have been forwarded. A byte-work
heuristic avoids duplicating larger shared routines; wide arithmetic is charged
by its width. Exported roots, by-value snapshots, indirect effects and volatile
initialization remain observable. This is independent of the scalar compiler's
existing inlining path.

`compiler/tests/leaf_inline.rs` executes 1,120 independent state cases per host compiler
(Clang/GCC) and raw/optimized native variant, plus 257 calls of retained public
roots per native variant. It covers argument side effects, repeated calls,
loops, mutable parameters, two-byte aggregate inputs/results, equal/overlapping
pointers, dead locals, and exact volatile transactions. Separate native checks
preserve initialization of otherwise unread volatile byte parameters, volatile
pointer objects, and structs containing volatile members without synthetic reads.

For `measure(x) = add(x, 7)`, with an ordinary byte-add helper:

| Variant | Total generated CODE bytes | Cycles per call |
| --- | ---: | ---: |
| Previous optimized compiler (`1e90531`) | 32 | 54 |
| Current optimized compiler | 10 | 18 |
| Independent handwritten assembly | 10 | 18 |
| Unoptimized compiler, before and after | 74 | 92 |

All 256 byte inputs are executed in every variant. Bytes include the helper
when retained; cycles include the final RTS and any internal JSR/RTS, excluding
the external caller JSR. `EIGHTBIT_LEAF_BASELINE_COMPILER` enables the saved
compiler comparison. The suite writes `compiler/target/leaf-inline-costs.csv`.

### Portable BCD fallback

`compiler/tests/bcd.rs` tests 104,531 cases per Clang/GCC/raw-native/optimized-native
variant, including every byte pair, multi-byte carry chains, malformed nibbles
and 24-bit upper-byte exclusion. The 8/16-only optimized roots contain no
32-bit IR values or locals. Four wrapper entries and their helpers together
use 1,462 optimized CODE bytes versus 1,704 raw. Average optimized cycles by
8/16/24/32-bit width are 409/948/1,556/1,999, including wrappers and internal
calls. These are portable C fallback costs; hardware decimal specialization
is not implemented. See [BCD.md](../tools/BCD.md) for the operation contract.

### Native BCD intrinsics

`cc8b.h` now selects typed `BcdAdd` IR and native binary-mode adjustment code.
The exact ADD/ADC+DAA contract, including malformed digits, is unchanged.
The original 104,531-case corpus gives these measured mean cycles per call:

| Width | Previous C fallback | Native intrinsic | Independent hand assembly |
| --- | ---: | ---: | ---: |
| 8 | 409 | 94 | 74 |
| 16 | 948 | 186 | 142 |
| 24 | 1,556 | 283 | 218 |
| 32 | 1,999 | 370 | 282 |

Generated CODE for the four wrappers and their shared helper falls from 1,462
to 202 bytes. Isolated native builds, including the helper, occupy 65/79/98/107
bytes for 8/16/24/32 bits; the independent unrolled handwritten routines occupy
64/126/193/250 bytes excluding alignment padding. Native wide operations use
less code but remain slower than the hand references. Sharing the byte kernel
has call costs; there is no claim of optimal speed. Each handwritten call is
also checked against an independent instruction/branch-cycle calculation.

An additional 65,536 cases exhaust high-byte operand pairs with incoming decimal
carry. Tests also cover constant folding, exact and shifted physical overlap,
single evaluation, volatile access order, reserved declarations and unrelated
same-named C helpers. Set `EIGHTBIT_BCD_BASELINE_COMPILER` to the path of an
earlier build to add its measurements to `compiler/target/bcd-intrinsic-costs.csv`.

## Whole-program A/B/C/D optimization passes

A lowers statement and conditional-expression conditions directly through
short-circuit control flow. Value-context logical expressions still produce
canonical C `int` zero/one; equality avoids a three-way ordering. B shares a
private return local with its ABI result only when every exit returns that
complete current object. Parameters, volatile or escaped objects, partial
returns and objects larger than eight bytes remain separate. For five through
eight bytes, the final load must feed only the immediately following return.
C narrows constant
left shifts only when the original count is legal and all uses permit the
discarded bits. Zero results retain operand effects; right and variable shifts
keep their full inputs. D uses high-to-low `CMP` carry for ordering, biases the
signed top byte, and swaps operands for `<=` and `>`.

Run the condition suite to measure pass A on the register selection example.
The table shows sizes and observed cycle ranges for passes B through D.

| Pass and kernel | Before bytes / cycles | After bytes / cycles | Hand bytes / cycles |
| --- | ---: | ---: | ---: |
| B: coordinate addition | 33 / 50 | 21 / 34 | 21 / 34 |
| B: pixel-to-tile conversion | 37 / 58 | 25 / 42 | 25 / 42 |
| C: promoted byte `x << 1` | 27 / 44 | 8 / 16 | 8 / 16 |
| D: unsigned byte `a < b` | 35 / 34–36 | 15 / 24 | 15 / 24 |
| D: signed word `a < b` | 53 / 44–58 | 31 / 37 or 44 | 31 / 37 or 44 |

Hand routines use the exact generated argument/result storage and binary-mode
entry convention. Cycles include the final RTS, exclude external caller setup
and JSR, and include any internal calls. The signed-word hand comparison takes
44 cycles when the high bytes match and 37 otherwise. These are demonstrated
feasible implementations. Shorter sequences may exist.

Each suite compares explicitly serialized results/state with an independent
Rust oracle and strict Clang/GCC `-O0`/`-O1` streams. Native runs use the existing
stack, scratch, memory-write and binary-mode guards. Counts below include the
saved-compiler and handwritten native variants where enabled.

| Suite | Host cases per compiler/optimization mode | Total native calls |
| --- | ---: | ---: |
| `return_storage` | 203,348 | 1,193,164 |
| `shift_demand` | 1,742,976 | 4,536,064 |
| `ordered_compare` | 3,409,936 | 8,785,952 |

Condition cases cover nested logical operators, all loop forms, break/continue,
word truth, signed comparisons and exact volatile order. Return-storage cases
include complete one-to-five-byte objects, saved snapshots, aliases, escaped
locals, volatile objects/members and nested calls; both coordinate components
cover every ordered byte pair and pixel conversion covers all 65,536 words.
Shift cases exhaust every word at counts 0–15 and include wider/signed defined
domains, upper-bit consumers, mutable IR definitions/counts and effects whose
arithmetic result becomes zero. Comparison cases cover all six operators in
value and branch contexts, every byte pair, every word against nine thresholds,
32-bit sign/high/low differences and exact volatile effects.

The four suites pass respectively 17, 18, 18 and 16 tests, including shared CPU
guard tests, and each passes strict Clippy. Reproduce the independent checks with:

```sh
cargo test --manifest-path compiler/Cargo.toml \
  --test condition_lowering --test return_storage \
  --test shift_demand --test ordered_compare -- --nocapture
```

To include an older compiler in a comparison, point the corresponding
environment variable at its executable. The suites write measurements under
`compiler/target/`. Save the CSV before running the suite again.

| Suite | Baseline variable |
| --- | --- |
| `condition_lowering` | `EIGHTBIT_CONDITION_BASELINE_COMPILER` |
| `return_storage` | `EIGHTBIT_RETURN_BASELINE_COMPILER` |
| `shift_demand` | `EIGHTBIT_SHIFT_BASELINE_COMPILER` |
| `ordered_compare` | `EIGHTBIT_COMPARE_BASELINE_COMPILER` |

## Whole-program constant rotates

The rotate pass recognizes complementary constant unsigned shifts joined by OR
on the same unchanged snapshot. It adds explicit 8/16/32-bit `Rotate` IR rather
than substituting a helper by name. Counts must be nonzero, legal for the typed
operand and sum to its width. Mutable definitions and control/effect boundaries
invalidate recognition facts; escaped buffers, different sources, XOR and
unproven signed/promoted forms retain their ordinary lowering. A narrowed output
still observes all source bits. Native lowering uses whole-byte permutations,
short carry chains, and physical overlap checks before streaming results.

| 6502 operation | Unoptimized bytes / cycles | Optimized bytes / cycles | Hand bytes / cycles |
| --- | ---: | ---: | ---: |
| U32 rotate left by one | 104 / 132 | 33 / 52 | 33 / 52 |
| Rotate a global and return its old top bit | 115 / 162 | 23 / 44 | 23 / 44 |

The generated and handwritten routines use the same memory argument and
result slots and enter in binary mode. Cycle counts include RTS and exclude
caller setup and JSR. Both optimized routines match the handwritten versions.
For the global, the [6502 backend](../../compiler/src/targets/mos6502/backend/rotate.rs)
can rotate ordinary memory in place and return the carry from the last ROL
when [the proof](../../compiler/src/c99/rotate_plan.rs) shows it survives.
The earlier implementation took 96 bytes and 178 cycles.

The [rotate tests](../../compiler/tests/rotate.rs) compare independent
numeric results with Clang and GCC at `-O0` and `-O1` on **2,017,344 source
cases per mode**. The following counts cover selected native tests without
an optional baseline compiler.

| Native coverage | Calls |
| --- | ---: |
| Raw and optimized source corpus | 4,034,688 |
| Direct IR, in-place/distinct destinations and narrowed outputs | 1,161,544 |
| Mutable snapshots, intermediate/count definitions and joins | 655,360 |
| Shifted physical overlap with misleading object-like function names | 22,984 |
| Out-of-object global-derived addresses overlapping frame storage | 2,720 |
| Bounded and overlapping object destinations | 1,581,180 |
| Generated and handwritten kernel measurements | 526,912 |
| In-place object rotate and handwritten reference | 262,144 |

Source cases exhaust all byte and word inputs at every legal left/right count;
32-bit cases cover all counts with boundaries, individual bits and deterministic
samples. Direct byte IR is tested separately from C's promoted byte expressions.
Checks retain other consumers of the original shifts, complete volatile reads,
call order and unchanged inputs. Illegal, zero, width-sized and negative source
shift-count cases check recognition conservatism only; undefined C is not run
as a host oracle. Flat-address IR alias tests likewise have independent byte
expectations rather than relying on invalid C object indexing.

```sh
cargo test --manifest-path compiler/Cargo.toml --test rotate -- --nocapture
```

The test writes `compiler/target/rotate-costs.csv`. Optionally set
`EIGHTBIT_ROTATE_BASELINE_COMPILER` to the path of a compatible older compiler
to include its execution and cost rows.
