# Run cc8b code on the Wildbits K2

From the cc8b root, run `make k2` to boot SuperBASIC. The first invocation
clones [wildbitsk2-emu](https://github.com/benjcooley/wildbitsk2-emu) into
`emulators/wildbitsk2-emu/` and downloads verified local firmware. The
emulator is an independent Git checkout. Pass `K2_DIR=/path/to/checkout`
to Make to use an existing copy.

## Build a bare-metal program

Install the cc65 assembler and linker tools (`ca65`, `ld65`, `od65`), stable
Rust, Make and Python 3. For Linux build dependencies, see the
[emulator README](https://github.com/benjcooley/wildbitsk2-emu#boot-the-k2).

```sh
make k2-probe
emulators/wildbitsk2-emu/target/release/k2emu build/k2/probe-65816.pgz
```

The [C example](examples/probe.c) initializes its own text palette, glyphs
and screen. A marker alternates between `*` and `+` below the title. The
[runner](examples/probe.py) builds both the 6502 and native 65816 versions
and checks that the marker changes in each. It also checks the 65816
assembly for word mode and both absolute long and indirect long loads and
stores. The PGZ files and screenshots land in `build/k2/`. This test needs
no firmware.

The 65816 version also displays **K2+** above the heartbeat. It writes
the three characters at offset `$C242` in separate SRAM banks `$20`, `$40`
and `$60` using `eb_poke_far(bank, offset, value)` from `<cc8b.h>`. It
checks that the same address in bank zero is still a blank text cell,
then displays the bytes returned by `eb_peek_far(bank, offset)`. The
volatile I/O page read supplies a runtime bank and offset so the probe
checks both constant and computed addresses. The 6502 build uses only
bank zero and leaves that line blank.

For a custom image, compile one exported, zero-argument entry point and
pass the same name to the packager.

```sh
make cc8b k2emu
mkdir -p build/k2
compiler/target/release/cc8b --target 65816 --link --entry k2_probe \
    tools/k2/examples/probe.c -o build/k2/demo.bin
python3 -B tools/k2/pack.py build/k2/demo.bin --entry k2_probe
emulators/wildbitsk2-emu/target/release/k2emu build/k2/demo.pgz \
    --frames 24 --expect "K2+" --text --png build/k2/demo.png
```

The [packager](pack.py) uses the adjacent cc8b link manifest, copies
initialized RAM and places a small startup routine after the linked image.
The K2 cold loader supplies zeroed RAM and reset register state. The startup
routine enters native mode with `CLC`, `XCE` for a 65816 image, calls the C
entry point with `JSR` and stops the CPU if it returns. The image, including
startup, must end before the I/O window at $C000. The loader leaves IRQs
disabled. Programs own their interrupt vectors, hardware setup and display
resources. Loading under an operating system requires a separate adapter.

## Verify the target

`make test-k2` runs the probe, emulator tests, packager checks and
[CPU execution tests](tests/compiler.rs). The standalone test crate keeps
the CPU model out of cc8b. It checks register widths on return, arithmetic,
decimal carries, memory access order and near pointers that cross `$FFFF`.
The [near pointer tests](tests/compiler/near.rs) run a loop over a bounded
array of structs, then compile the same helpers with an extra caller that
can supply any 16-bit address. The first build checks code size and cycle
cost. The second moves the record across the bank boundary one byte at a
time and checks that reads and writes wrap within bank zero.
The [banked access tests](tests/compiler/far.rs) use a separate CPU bus
to exercise the full 24-bit address range, including addresses beyond
the K2's installed RAM. Handwritten addition and banked memory routines
use the same storage layout and return convention as the compiler output.
Costs include width changes and RTS and exclude the caller's JSR.

These two `-O1` routines match the reference routines on the test CPU.

| Banked memory operation | Code bytes | Instructions | CPU clocks |
| --- | ---: | ---: | ---: |
| Copy one byte between two fixed addresses | 9 | 3 | 16 |
| Read a computed address twice, then clear it and a fixed address | 25 | 12 | 49 |

The second routine prepares its pointer once and still issues both reads.
The execution tests check every observed address, value and access order.
See [Banked CPU memory](../../docs/tools/CC8B.md#banked-cpu-memory) for
the C interface and host mapping.

The [word arithmetic tests](tests/compiler/width.rs) compare native code
with handwritten routines using the same direct-page argument and result
slots. These measurements include the return and both width changes.

| Operation | Code bytes | Instructions | CPU clocks |
| --- | ---: | ---: | ---: |
| Return a sum and a difference | 19 | 11 | 40 |
| Return the first argument and its sum with the second | 14 | 8 | 30 |
| Return a difference and the second argument | 16 | 9 | 34 |
| Multiply a byte by 20 and return a word | 20 | 12 | 38 |

The tests also combine 13 expressions in all 169 ordered pairs. Each
pair runs on 400 input combinations, including signed boundaries, carries
and borrows. The multiplication sweep varies the byte next to the input
to check that it cannot leak into the product.

`make test-k2-basic` additionally downloads the verified firmware if it is
missing, runs the SuperBASIC keyboard test and saves `build/k2/boot.png`.
