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
[runner](examples/probe.py) builds both the 6502 and native 65816 versions,
checks that the 65816 assembly uses word mode, and verifies that the marker
changes in each executable. The PGZ files and screenshots land in `build/k2/`.
This test needs no firmware.

For a custom image, compile one exported, zero-argument entry point and
pass the same name to the packager.

```sh
make cc8b k2emu
mkdir -p build/k2
compiler/target/release/cc8b --target 65816 --link --entry k2_probe \
    tools/k2/examples/probe.c -o build/k2/demo.bin
python3 -B tools/k2/pack.py build/k2/demo.bin --entry k2_probe
emulators/wildbitsk2-emu/target/release/k2emu build/k2/demo.pgz \
    --frames 24 --expect "CC8B / F256K2" --png build/k2/demo.png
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
decimal carries, memory access order and near pointers that cross $FFFF.
Handwritten addition routines use the same storage layout and return
convention. Costs include width changes and RTS and exclude the caller's JSR.

`make test-k2-basic` additionally downloads the verified firmware if it is
missing, runs the SuperBASIC keyboard test and saves `build/k2/boot.png`.
