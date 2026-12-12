# Comment contracts

Try `prove` first. When cc8b cannot establish a bound, check the logic and
use `assert` if a runtime check is appropriate. Use `assume` only for a
guarantee that the caller actually enforces. All three are comments to
ordinary C compilers.

```c
#include <stdint.h>

uint16_t triple(uint16_t value) {
    /*@ assert(value < 16u); @*/
    uint16_t result = value * 3u;
    /*@ prove(result <= 45u); @*/
    return result;
}
```

A successful assertion establishes a fact for later instructions. In this
example only 0 through 15 can reach the multiplication. Removing the check
leaves `value` unconstrained, so cc8b rejects the proof. Removing just the
proof leaves the check in place. The [explorer](EXPLORER.md) lets you
inspect the generated assembly.

| Form | Statically true | Statically false on a reachable path | Unproved |
| --- | --- | --- | --- |
| `prove(predicate)` | No runtime check | Compilation error | Compilation error |
| `assert(predicate)` | No runtime check | Failure hook | Runtime guard in every native build |
| `assume(predicate)` | No runtime check | Compilation error | Trusted in release, guarded with `--debug-contracts` |

These are the comment forms. Defining `NDEBUG` can remove the whole-program
[`EIGHTBIT_ASSERT` macro](../../compiler/include/eightbit_contracts.h).
It does not remove an explicit `/*@ assert(...); @*/` comment.

See [contracts.c](../../compiler/examples/contracts.c) for an assumption,
a proof and a constant helper call. The remaining details describe the
6502 kernel compiler.

Proof runs after reachability and mandatory inlining, even with `-O0`.
`trusted_pattern(3u)` can discharge a precondition that an arbitrary parameter
cannot. When the compiler can prove that a live call violates an assumption,
it reports the corresponding annotation. Unreachable annotations do not
create obligations. A proof may depend on earlier assumptions, so check
those preconditions independently.

Release execution outside an assumed contract is outside the supported program
domain. An unproved assumption is deliberately useful; a complicated proof is
not required before the optimizer may use it.

With optimization enabled, facts can narrow arithmetic as well as select array
addressing. For example, `assume(x < 16u)` lets a word-returning `x * 3u` compute
one byte and return a zero high byte. The function's argument/return ABI stays
word-sized. Subtraction requires bounds excluding borrow; a right shift needs
its input to fit in a byte, not just its result. Debug checks still inspect the
original values before any assumption is used. See
[compiler/examples/range_kernels.c](../../compiler/examples/range_kernels.c) for ordinary-C examples.

## Supported predicates

The first version accepts:

- Integer locals/parameters compared with numeric constants using `==`, `!=`,
  `<`, `<=`, `>`, or `>=`, with the constant on either side.
- One constant bit mask on a scalar operand, such as `(flags & 0xf0u) == 0u`.
- Conjunctions with `&&`, limited to 32 clauses per annotation.
- Numeric constant predicates that evaluate to 0 or 1 under the C16 model.

Signedness and the usual C16 conversions matter. For an `int16_t x`,
`x == 65535u` compares the unsigned word representation; `x == -1` compares
signed values. Predicate constants use the same supported numeric expressions
and fixed-width conversion rules as the rest of the frontend.

Predicates cannot call functions, read arrays/device memory, dereference
pointers, mutate values, or compare two varying variables. Variable casts,
general arithmetic predicates, disjunctions, alias contracts, and loop-invariant
syntax remain later work. Masked equality and single-bit inequality produce
known-bit facts. Other masked comparisons can be checked without producing a
new fact about the unmasked variable.

Each comment contains one directive, including its semicolon and closing
`@*/`. Annotations are statements inside braced function/block bodies. They
cannot be the unbraced body of an `if` or loop: an ordinary C compiler would
ignore the comment and give the following statement a different meaning.
Other comments remain ordinary whitespace. Malformed recognized annotations
produce diagnostics instead of disappearing silently.

## Native debug checks

Run the examples from the repository root.

```sh
mkdir -p build
cargo run --manifest-path compiler/Cargo.toml -- \
  --debug-contracts compiler/examples/contracts.c -o build/contracts-debug.asm
```

The option is independent of `-O0`/`-O1`. A surviving guard evaluates the original
predicate before applying its refinement. Failure jumps to the platform symbol
`__eightbit_assert_fail`, with a 16-bit site ID in A/X (low/high). The hook must
not return to the failed computation; a platform can stop, enter its debugger,
or reset. The symbol is imported only if a runtime guard remains. No native
formatting, allocation, 32-bit arithmetic, or floating-point library is added.

Site IDs are assigned in source annotation order, starting at 1. Unreachable
annotations keep their source IDs, and repeated inlining preserves the original
site. The same ID is used by native checks and generated host checks.

## Checked host C

Ordinary GCC and Clang ignore annotation comments. Emit an instrumented copy
when host debug checks are wanted:

```sh
mkdir -p build
cargo run --manifest-path compiler/Cargo.toml -- \
  --emit-checked-c compiler/examples/contracts.c -o build/contracts-checked.c
clang -std=c99 -Wall -Wextra -Werror -c build/contracts-checked.c -o build/contracts-checked.o
```

The CLI validates proof obligations first, then replaces the comments with
checks. The original file is unchanged. Predicate operands receive explicit
target-width/signedness conversions so a host with 32-bit `int` does not quietly
change their meaning. A small host helper prints the site and calls `abort()`.
This output checks every source annotation, including ones proven by native
compilation; the host compiler can eliminate checks itself.

Checked C keeps the original function/data declarations and the surrounding
program's normal host-C behavior. It only normalizes the supported predicates;
it is not a translation of arbitrary host arithmetic into a C16 emulator.
The mode cannot be combined with native genetic code search. The lower-level
`parser::checked_c` API performs frontend instrumentation; the CLI additionally
runs whole-program proof validation using its selected function roots.

## Facts and optimization

Contracts refer to current values, not permanent promises about mutable storage.
The predicate uses the earlier SSA values. A separate identity refinement
creates new snapshots after the annotation, and assignments create new values.
Control-flow joins combine facts conservatively. Earlier reads and other users
of a full word retain their original meaning.

The shared analysis carries unsigned bit-pattern intervals and known bits,
including split intervals for signed ranges crossing zero. It starts with type
maxima and only tightens. A 64-pass budget bounds its effort; unfinished analysis
remains conservative. Constants, masks, no-wrap arithmetic, signed comparisons,
local stores/loads, and proven branch reachability contribute facts. It does not
try to prove arbitrary program logic or infer facts from mutable array contents.

The optimizer retains unresolved obligations and runtime guards as effects. A
guard cannot be deleted using its own later refinement. Equality assumptions
can expose constants; ranges and masks feed indexed addressing. Conservative
copies remain where sharing a refined value's storage has not been proved safe.

Function roots still follow the normal compilation rules: `main` when present,
otherwise every function, or explicit `--entry` names. A helper containing
`prove` may succeed when inlined into a constant caller but fail when also
exported as an unconstrained entry. Select the actual API roots accordingly.
