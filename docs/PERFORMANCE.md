# Performance on 8-bit targets

[Using cc8b](../README.md#use-cc8b) · [Optimization inventory](internals/OPTIMIZATIONS.md) · [Handwritten 6502 tests](internals/BENCHMARKS.md#current-results)

## How fast is the generated code?

cc8b had the lowest time in **34 of 39 comparisons** and the smallest
linked image in **26**. On **16**, a single cc8b build matched or beat
both the fastest and the smallest competing C builds. The two records
can come from different compilers.

| Set | Rows | Fastest | Smallest | Both in one build |
| --- | ---: | ---: | ---: | ---: |
| Original 6502 | 18 | 18 | 10 | 5 |
| Original Z80 | 15 | 15 | 13 | 10 |
| Added 6502 | 4 | 1 | 2 | 1 |
| Added Z80 | 2 | 0 | 1 | 0 |

The original set covers seven standalone tests and three game batches
per CPU, three timed sections on 6502 and ten measurements of complete
game logic. Some sections and frame subsets overlap. The additions
exposed five speed losses. Oscar64 won both 6502 utilities, z88dk SDCC
won both Z80 utilities and LLVM-MOS won the 6502 Donkey Kong attract
replay. cc8b won the corresponding play replay.

[All timings and linked sizes](internals/BENCHMARKS.md#6502-and-z80-compiler-comparison) ·
[Same C before and after](internals/BENCHMARKS.md#same-source-checks) ·
[Validation and exclusions](internals/BENCHMARKS.md#validation-and-exclusions) ·
[Board replays for this revision](internals/BENCHMARKS.md#board-replay-checks)

### What we compared

| CPU | C toolchains tested alongside cc8b |
| --- | --- |
| 6502 | [Oscar64](https://github.com/drmortalwombat/oscar64/blob/main/oscar64.md), [cc65](https://cc65.github.io/doc/cc65.html), [LLVM-MOS](https://github.com/llvm-mos/llvm-mos-sdk), [SDCC](https://sdcc.sourceforge.net/) |
| Z80 | [SDCC](https://sdcc.sourceforge.net/), [z88dk](https://github.com/z88dk/z88dk) (SCCZ80 and zsdcc), [LLVM-Z80](https://github.com/llvm-z80/llvm-z80), [Z80 Clang](https://github.com/CE-Programming/llvm-project) |

We tried multiple equivalent C layouts and compiler options, including
speed and size settings. We selected each compiler’s fastest and smallest
correct builds independently. The results include the effect of choosing
good C for the target. Coverage varies by workload. SDCC was the only
other C compiler with complete Z80 game logic results. We measured
[Prog8](https://prog8.readthedocs.io/en/latest/) separately using
[hand translations](internals/BENCHMARKS.md#prog8-on-6502). It is a different language.

We assembled, linked and timed the code locally on an Apple silicon Mac.
[Compiler Explorer](https://godbolt.org/) supplied assembly for some
standalone Z80 examples. We measured 6502 cycles with sim65 and Z80
T-states with an instruction-level emulator. We checked outputs against
references and replayed selected images on independent CPU models.
Linked size includes code, helpers, constants, padding and initialized
data. It excludes the test harness, stack and uninitialized storage.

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
| Centipede | 44,457 | 17 | 9,015.55 | 8,917.42 | 67,430 | 71,054 |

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

The 8,175-byte replacement booted in MAME and passed a human
playtest. It includes 6,969 bytes of generated code, 1,044 bytes of
constants, 156 bytes of startup and device handling, and 6 bytes of
vectors. The four 2 KiB program sockets have 17 bytes of padding.
The build used `-O1 --outline --auto-zp --zp-range 0..256` without
profile training. It uses the existing graphics and timing chips.

The original averaged 9,805.55 cycles per paid update. The table removes
790 original cycles for cabinet meter handling and program checks missing
from the replacement. This leaves 9,015.55 cycles against 8,917.42 for
cc8b, a **1.09%** saving. Both counts include four interrupt entries,
acknowledgements and returns, input sampling and foreground work. The
comparison excludes idle waits. The original peak was 68,220 cycles
before the adjustment. The replacement peaked at 71,054, so some
updates span more than one refresh.

The two programs matched on 48,192 updates with the same inputs and
random samples. The replay checked game state, saved records, 4,358,594
ordered display accesses and 226,412 ordered sound writes. MAME also ran
the linked image with live devices. The 8 KiB gameplay build omits the
operator diagnostics, which occupy 1,196 bytes in the original. Enabling
the optional operator interface takes 9,381 bytes before board integration.

[Porting workflow](PORTING.md) · [Tool guides](tools/README.md) ·
[Compiler internals](internals/README.md) · [Porting skills](../skills/)
