# C and assembly examples

[Install cc8b](../../README.md#install) · [Compiler options](CC8B.md) · [Tool guide](README.md)

## Keep the ninth bit

On an 8-bit CPU, a single extra bit can change the cost of an entire
calculation. Consider this function from the [C examples](../../compiler/examples/byte_kernels.c).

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
[handwritten version](../../compiler/tests/fixtures/handwritten_6502.s) take
**7 bytes, 16 cycles and zero scratch bytes**, including the return.

The compiler is written in Rust, with its own [C front end](CC8B.md),
[optimizer](../internals/PIPELINE.md) and native code generators. New
CPU backends can reuse the same C front end. Each platform supplies a
small adapter for its own video, audio, controls and clock.

## Try the toolchain

After [installation](../../README.md#install), run these commands at the repository root.
They use only the bundled C source.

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

## Portable C for 8-bit software

Write the shared logic in [standard C](CC8B.md#complete-native-programs)
and put machine-specific I/O in a small adapter. The shared code needs
no 8-bit language extensions. We [test the same examples](../../tools/test_c_portability.py)
with GCC and Clang using the [project headers](../../compiler/include).

| Feature | How you use it | What cc8b does |
| --- | --- | --- |
| [Whole-program optimization](CC8B.md#whole-program-optimization) | Choose the entry points for your application. | Follows calls, inlines small routines and removes unreachable code. |
| [Fast storage](CC8B.md#zero-initialized-globals) | Mark a frequently used counter with `CC8B_HOT`. | Can put it in zero page on the 6502. The same declaration works on the desktop. |
| [Portable intrinsics](BCD.md) | Add two packed decimal bytes with `eb_bcd_add8(a, b)`. | Uses `ADD` and `DAA` on Z80. The host header supplies a C implementation. |
| [Compile-time proofs](#prove-first-then-assert) | Use `EIGHTBIT_PROVE` to require an index to fit in a byte. | Verifies the bound without emitting a check, or reports a compile error. |

For a four-byte file signature, an agent can write four byte comparisons
and let cc8b optimize them together with the caller. The platform adapter
handles file access. The [compiler guide](CC8B.md#compiler-and-library-responsibilities)
explains how to keep runtime and library code small.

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

**Recursion is a low priority for now.** The 8-bit programs we target
rarely need it. With limited RAM, prefer a loop or an explicitly bounded
work list so you can budget memory even in the worst case.

The [current calling convention](CC8B.md#complete-native-programs)
uses one frame per function. cc8b rejects direct and mutual recursion
because a second call would reuse the first call’s storage. Interrupt
handlers must also avoid reentering a function that is still using its
frame. The CPU uses its hardware stack for return addresses, interrupts
and occasional temporary values.

## Check the quality of generated 8-bit code

**Compile the C back to the source CPU first.** When moving a Z80 program
to the X16, compare cc8b’s Z80 listing with the original Z80 instructions.
An extra pointer load or a word division where a byte sufficed can reveal
a problem in the C translation or a missed compiler optimization. Compare
[the same operation, including callers and helpers](../../skills/cc8b-c/references/source-comparison.md).
Then measure the 6502 build against the X16’s own time and memory limits.

Use [eightbit-explorer](EXPLORER.md) to see where cc8b can
generate smaller or faster code. After [installation](../../README.md#install), run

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
For example, [`triple_nibble`](../../compiler/examples/range_kernels.c) promises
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
check. The 6502 explorer uses [comment contracts](CONTRACTS.md).
For the header on 6502, use [`cc8b --whole-program`](CC8B.md#complete-native-programs).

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
