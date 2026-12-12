# Compare like-for-like routines

Use the source CPU as a control. On the same instruction set, an expensive
translation is easier to separate from a genuine difference between CPUs.
The original program sets the behavior and provides a useful size and timing
baseline. Different addresses, calling conventions and instruction sequences
can implement exactly the same function.

## A small worked comparison

Save this example as `build/step.c` after creating `build/`. It advances a
four-bit phase held in one byte. The mask defines wraparound even for a
starting byte outside the ordinary phase range.

```c
#include <stdint.h>
#include <eightbit_contracts.h>

uint8_t phase;

void advance(void) {
    uint8_t next = (phase + 1u) & 15u;
    EIGHTBIT_PROVE(next < 16u);
    phase = next;
}
```

Use this independent Z80 listing as `build/reference.asm`. The addresses are
for this example's default layout. Recheck them after any layout change.

```asm
; CPU: z80
org $0300
    ld a,($0200)
    inc a
    and $0f
    ld ($0200),a
    ret
```

Run from the cc8b checkout. Linking uses Pasmo for Z80 and ca65/ld65 for
6502. Omit `--link` and use an `.asm` output to inspect instructions alone.

```sh
make
export PATH="$PWD/compiler/target/release:$PATH"
as8b build/reference.asm -o build/reference.bin
cc8b --target z80 --whole-program -O1 --entry advance --link build/step.c -o build/z80.bin
cmp build/reference.bin build/z80.bin
cc8b --target 6502 --whole-program -O1 --entry advance --link build/step.c -o build/6502.bin
```

The example measures **10 bytes** of Z80 code and **12 bytes** of 6502
code. Including the return, the Z80 takes 47 T-states and the 6502 takes
20 cycles in binary mode. Here the Z80 bytes match exactly. For behavior, enumerate all 256
starting bytes and compare the result with `(initial + 1) % 16`. Check for
unexpected writes. A byte match is useful for this controlled layout. An
ordinary translation needs independent [execution tests](verification.md).

### Run the complete byte domain on the host

Save the following separate harness as `build/check.c`. It computes the
expected result in a wider type, independently of the original bit mask.
The 16-bit loop counter terminates after 255.

```c
#include <stdint.h>

extern uint8_t phase;
void advance(void);

int main(void) {
    for (uint16_t initial = 0; initial < 256u; ++initial) {
        phase = (uint8_t)initial;
        advance();
        if (phase != (initial + 1u) % 16u) return 1;
    }
    return 0;
}
```

Use the local GNU GCC executable name if it differs. Verify that `gcc`
is GNU GCC on machines that install a Clang alias.

```sh
set -e
for host in clang gcc; do
    "$host" -std=c99 -O2 -Icompiler/include build/step.c build/check.c -o "build/check-$host"
    "build/check-$host"
done
```

Then repeat the 256 cases on the assembled reference and both linked CPU
builds. In this layout, load code at `$0300`, set `$0200` to each initial
value and run `advance` to return. Check one read and one write of the
phase byte, the returned stack pointer and the result. Use
[the execution procedure](verification.md) to account for compiler-owned
storage and to vary optimization and debug settings.

## Locate the reason for a gap

1. Select the same externally visible operation on both sides. Include
   argument setup and results, reachable callees, fall-through paths, shared
   tails, tables and required helpers. Count each byte once. Compare code,
   constants, initialized data, zero-filled RAM, scratch and stack separately.
   Read the link manifest. A packaged file can include unrelated adapter data.
2. Replay identical inputs and initial state. Compare dynamic path counts
   and timing with the same branch mix and wait states. Record the busiest
   path. Separate CPU work from transfers or time spent waiting on hardware.
3. Map each extra instruction group to its cause. A known address replaced
   by pointer setup suggests a C change. A signed word operation on a proven
   byte suggests a missing range fact or compiler improvement. Repeated
   reloads of a fixed global may reflect aliasing or a register allocation
   problem. Check the emitted caller before deciding.
4. Change one thing, retest and measure the whole operation. If a faithful
   short C expression still lowers poorly, keep a minimal test, a hand-coded
   sequence and its measured cost for the compiler. Avoid hiding the cause
   with unsafe assumptions or target-specific C.
5. Use [eightbit-explorer](../../../docs/tools/EXPLORER.md) to compare O1
   with O0 and inspect contract effects. Its 6502 view uses the kernel
   compiler. For global state and whole-program comparisons use the CLI on
   both targets. Recheck production roots since inlining and sharing can
   change the result.
6. Only the destination build establishes whether the port fits. Measure
   its actual clock, available memory, interrupts, adapter work and busiest
   tick. Never extrapolate 6502 cycles from a Z80 size ratio or clock ratio.

## Preserve a measured size and timing choice

Measure a baseline with `--no-profile` and a size build with
`--no-profile --outline`. Optimized whole-program builds automatically
use a matching profile. Use `--profile-use` to require a match during
verification. Keep roots and traces identical and count calls inside loops.
Use exclusive time on each CPU to [train and reduce the profile](../../../docs/internals/CODEGEN.md#training-an-embedded-profile).
Keep only the target and the retained function names in the
[C comment](../../../docs/tools/CC8B.md#embedded-profiles). Keep counts
and branch addresses in build reports. Rebuild from the C file, compare
the linked bytes with the selected image and verify peak time on a second
trace. A trace cannot prove a contract or justify removing an unobserved path.
