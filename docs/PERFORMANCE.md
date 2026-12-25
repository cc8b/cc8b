# Performance on 8-bit targets

[Using cc8b](../README.md#use-cc8b) · [Optimization inventory](internals/OPTIMIZATIONS.md) · [Handwritten 6502 tests](internals/BENCHMARKS.md#current-results)

## How fast is the generated code?

Among the C compilers we tested, cc8b generated the fastest code for
**7/7 standalone tests and 2/3 game-code batches on 6502**, and **5/7 and
3/3 on Z80**. Oscar64’s lead on Donkey Kong gave it the lowest geometric
mean cycle count across the three 6502 batches. It also often produced
smaller binaries. LLVM-Z80 won both Z80 sieves.

We measured cycles and linked bytes for each compiler’s fastest correct
variant in local emulators on an Apple silicon Mac. The batches exercise
Pac-Man, Donkey Kong and Galaga routines. [Compiler Explorer](https://godbolt.org/)
supplied assembly for some standalone tests.

| CPU | C toolchains tested alongside cc8b |
| --- | --- |
| 6502 | [Oscar64](https://github.com/drmortalwombat/oscar64/blob/main/oscar64.md), [cc65](https://cc65.github.io/doc/cc65.html), [LLVM-MOS](https://github.com/llvm-mos/llvm-mos-sdk), [SDCC](https://sdcc.sourceforge.net/) |
| Z80 | [SDCC](https://sdcc.sourceforge.net/), [z88dk](https://github.com/z88dk/z88dk) (SCCZ80 and zsdcc), [LLVM-Z80](https://github.com/llvm-z80/llvm-z80), [Z80 Clang](https://github.com/CE-Programming/llvm-project) |

We tested [Prog8](https://prog8.readthedocs.io/en/latest/) separately
using hand translations of the 6502 workloads. Prog8 is a different language.

The seven standalone tests cover CRC-8, CRC-16, CRC-32, two sieves,
an unsigned dot product and packed decimal addition. We tried multiple
source layouts and compiler options, checked the results against independent
references and excluded incorrect output and timeouts. A timeout says
nothing about the speed of the code a compiler might have produced.

The game batches run selected routines, including the cost of processing
their input records. They measure neither a whole game nor its renderer.
We counted 6502 cycles with sim65 and Z80 T-states with an instruction-level
emulator. We cross-checked selected images with independent CPU models.
Size includes linked code, helpers, constants and initialized data.
The harness, stack and uninitialized RAM are separate. The fastest build
can differ from the smallest build.

## How close is cc8b to handwritten assembly?

In the 6502 kernel tests, cc8b matched all
[14 arithmetic routines](internals/BENCHMARKS.md#current-results)
and [six memory routines](../compiler/tests/memory_reference.rs) in code size
and measured cycle range. Other tests show why it pays to check both.

| 6502 operation | cc8b bytes / cycles | Handwritten bytes / cycles |
| --- | ---: | ---: |
| [Sum the indices of a counted loop](../compiler/tests/loops.rs) | 29 / 24–5,503 | 34 / 28–6,656 |
| [Copy up to 255 bytes](../compiler/tests/fixtures/loops_handwritten_6502.s) | 22 / 19–4,527 | 22 / 19–4,352 |
| [Multiply two bytes into a word](internals/BENCHMARKS.md#exact-byte-by-byte-products) | 32 / 152–192 | 30 / 155–195 |
| [Sum two bytes through a pointer](../compiler/tests/pointer_reuse.rs) | 54 / 80–82 | 30 / 48–50 |

The first two rows use the kernel compiler. The last two use
`--whole-program`. The copy timings include page crossings in the linked
image. The handwritten table starts on a page boundary. In the pointer
example, `(uint16_t)p[4] + p[6]`, hand code saves 24 bytes and 32 cycles.
See the [arcade ROM comparison](#arcade-rom-comparison) for gameplay results.

## Arcade ROM comparison

We compiled each portable C port for its original CPU with
[cc8b at `05c0143`](https://github.com/cc8b/cc8b/commit/05c0143f7d59a10252f01e640f3a4108c19fc999)
and replayed the same inputs against the original and the C build.
The [README table](../README.md#arcade-games-compiled-from-c) compares
linked program bytes before padding with the original ROM capacity.
Clock savings use unrounded means over active gameplay updates.

| Game | Updates timed | Bytes free | Original mean | cc8b mean | Original peak | cc8b peak |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pac-Man | 8,796 | 1,248 | 16,272.14 | 15,598.57 | 29,054 | 30,609 |
| Donkey Kong | 13,122 | 70 | 12,359.02 | 11,241.64 | 20,956 | 20,769 |
| Centipede (core) | 44,457 | 265 | 8,823.55 | 8,567.19 | 67,238 | 68,941 |

We measured Z80 T-states and 6502 cycles per update. The C builds used
fewer clocks on average in all three games. Pac-Man and Centipede had
higher peaks. The ports and original ROMs live outside this repository.

### Z80 ROM comparison

Pac-Man and Donkey Kong booted in MAME with the replacement program ROMs.
Both 16 KiB budgets include the board adapter, vectors and constants.
Graphics and sound ROMs are separate. Both builds used target profiles
and stayed below 50,688 T-states on every active update tested.

**How much did the C tell the compiler?** In an earlier
[Donkey Kong experiment at `9df355b`](https://github.com/cc8b/cc8b/commit/9df355b503ee7482c60ed289303582e89386d58b),
we kept the C tokens fixed. Removing the 30 trusted bounds and the
profile produced a 17,756-byte diagnostic image averaging 14,763 T-states.
Restoring the bounds alone brought it to 16,166 bytes and 11,433 T-states.
Adding the profile cost 147 bytes and saved 160 T-states on average
and 413 at the peak.

### Centipede on the 6502

The 7,927-byte gameplay core ran at the original board addresses in a
test harness. The build used `-O1 --outline --auto-zp --zp-range 0..256`
without profile training. The harness supplied startup and cabinet I/O.
A bootable replacement still needs those routines and CPU vectors.

The original 8,192 bytes include 1,196 bytes of operator diagnostics.
The C build with the operator panel enabled takes 9,381 bytes. The
265-byte margin applies only to the gameplay core.

The original averaged 9,805.55 clocks per paid update. For equivalent
work, we excluded 790 clocks for physical coin handling and program
checks, plus 192 clocks for interrupt overhead. Both sides still sample
inputs four times per update. All 48,192 replay updates matched, including
the order of display accesses and sound writes.

[Porting workflow](PORTING.md) · [Tool guides](tools/README.md) ·
[Compiler internals](internals/README.md) · [Porting skills](../skills/)
