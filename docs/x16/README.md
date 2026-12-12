# Porting software to Commander X16

Choose one demanding interaction to test first. Capture an input, update
the shared state, draw the result, play a sound and return to the prompt.
Measure this path while the port is still small.

This checkout supplies a compiler, assembly tools, budget checks and a
porting skill. Run the examples below from the repository root. Keep
application sources in a [separate project](../README.md#optional-ports).

| Question | Where to start |
| --- | --- |
| Will this run well on the requested hardware? | [Target fit and comparisons](../../skills/port-x16/references/target-fit.md) |
| How do I identify routines in a supplied program image? | [Assembly tools](../tools/DA8B.md) |
| How do I map a rotated board, sprites and color lookups? | [Video on VERA](VIDEO.md) |
| How do I keep the update clock, input and audio synchronized? | [Runtime](RUNTIME.md) |
| When does verification need MCP? | [Emulator and test interfaces](MCP.md) |
| How much room does a packaged program need? | [Worked memory budget](#3-budget-the-whole-machine) |

## 1. Establish feasibility

Write down the source revision, target machine and video mode, required
update rate, controls, visual details and sound behavior. Separate the features
that affect behavior from presentation choices the user is open to changing.
When estimating costs, mark the evidence as **measured**, **estimated** or
**unknown** and say which scene it covers.

A custom character grid with color attributes and hardware sprites is a
promising first candidate. An expensive case might need a different render
strategy. For example, a single 320×240 4 bpp frame takes 38,400 bytes.
Writing every byte through a [four-cycle CPU store](https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%20Appendix%20C%20-%2065C02%20Processor.md#sta) costs at least 153,600
cycles before computing the pixels. An [8 MHz X16][machine] at 60 updates/s
provides about 133,333 cycles per update. Test dirty regions, a tile map or
a hardware-assisted path before promising full-rate bitmap replacement.

If a limit is already clear, tell the user which property is at risk. A useful
recommendation is “I’d measure the scrolling view first. Its full redraw
alone exceeds the update period. We could keep the movement rate by reusing
tile graphics, and compare the result with the reference.” Avoid assuming a
lower frame rate, reduced object count or different audio is acceptable.
When the source uses multiple CPUs, budget each task the X16 must take over.

The same analysis works for other machines. Rebuild the budget with their
instruction timings, video contention, actual memory windows and sound costs.
A processor name does not specify the capabilities of a board.

## 2. Preserve a reference and an update boundary

For existing C, find the smallest repeatable update. Move host time, input
polling, drawing and playback outside it. For a supplied program image, map
each processor separately. Keep raw and annotated listings next to the C
translation and store durable comments in the mapping source. Verify both
listings against the mapped bytes before using them to translate routines.
An exact round trip still leaves the question of which bytes execute.

A project can keep the shared source and reference material together.

```text
project/
    core.c                 shared fixed-width C
    reference.raw.asm      local numeric listing, when applicable
    reference.asm          local annotated listing
    reference.tsv          local function index
    host.c                 optional desktop adapter
    tests/                 fixtures and comparisons
    x16/                   startup, presentation, sound and packer inputs
```

For multiple processors add a role to each listing name. Keep symbols and
interrupt schedules separate even when address ranges overlap.

In a new C core, initialize deterministically and advance one tick for a
sample of the original controls. Preserve table order, wrapping arithmetic,
BCD, stuck input behavior and state transitions when they matter. Model
display state as tile, palette and object data that the adapter can consume.
The X16 handles video registers and the physical keyboard and pad. The core
can run on a desktop without a platform macro.

### Compile a single routine

With stable Rust, Make, a host C compiler, ca65, ld65 and od65 installed, compile the
bundled [tile index routine](../../compiler/examples/byte_kernels.c) for
the host and link a callable 6502 image.

```sh
make cc8b
mkdir -p build
cc -std=c99 -c compiler/examples/byte_kernels.c -o build/byte-kernels.o
compiler/target/release/cc8b \
  --target 6502 --whole-program --link -DNDEBUG --entry tile_index \
  compiler/examples/byte_kernels.c build/tile-6502.bin
```

Inspect `exports.tile_index.entry` and `code_bytes` in `build/tile-6502.json`.
One test build placed the entry at `$0300` and used 53 bytes of code.
The flat binary exercises the compiler and linker. A bootable X16 PRG also
needs a load address, startup code, a hardware adapter and a way to load
assets. Your port supplies those pieces.

Compile the shared core for both targets early. Compare named fields and
arrays, including boundary cases. Struct padding, host pointers and native
byte order can differ. Derive assembly offsets from the target layout. Check
the [supported C subset](../tools/CC8B.md) and measure helper costs on the
actual target.

## 3. Budget the whole machine

Use the [X16 memory map][memory] to check each allocation separately.
The following hypothetical layout assumes a program loaded at `$0801`.

| Region | Example | What to verify |
| --- | ---: | --- |
| Load window from `$0801` to below `$9F00` | 30,998 of 38,655 bytes | Subtract the two-byte load address from the file size. Leave room for relocation. |
| Resident code after unpacking | 27,000 bytes | 24,000 core plus 3,000 adapter. Confirm every relocated address. |
| One bank at `$A000–$BFFF` | 7,000 of 8,192 bytes | 3,000 BSS and 4,000 constants. Reserve stack and fixed workspace separately. |
| VERA | [Video layout](VIDEO.md#budget-a-tile-display) | Check maps, variants, shadow, audio, palette and sprite attributes by address and lifetime. |

Budget frequently accessed state separately from usable zero page. Reserve
the bank selectors, KERNAL-owned cells, compiler temporaries and interrupt
scratch. Check for bank changes while a C pointer or interrupt can still
reach the old bank.

Run this allocation check with Python 3 and the [budget checker](../../tools/x16_port_budget.py).
It leaves 11,655 bytes of fixed RAM, 1,192 bank bytes and 7,657 bytes
in the load window. Expect `incomplete` because peak update time is unknown.

```sh
python3 tools/x16_port_budget.py --tick-rate 60 \
  --code 24000 --adapter 3000 --bss 3000 --rodata 4000 --prg 31000 \
  --vram tiles:0:0x2000 --vram sprites:0x2000:0x4000 \
  --vram map0:0x6000:0x1000 --vram shadow:0x7000:0x1000 \
  --vram psg:0x1f9c0:64 --vram palette:0x1fa00:512 --vram attributes:0x1fc00:1024
```

For comparison, this hypothetical 60 Hz case exceeds its deadline by
16,667 cycles. Expect exit status 1.

```sh
python3 tools/x16_port_budget.py --tick-rate 60 --peak-cycles 150000 \
  --code 24000 --adapter 3000 --bss 3000 --rodata 4000 --prg 31000
```

Use the region names `psg`, `palette` and `attributes` for the three reserved
VERA windows. Ordinary graphics must end before `$1F9C0`.

For your own port, pass byte counts or use `--manifest` with a compatible
X16 layout JSON file. The flat sample's `tile-6502.json` uses a different
memory map. Use `--build` for a directory containing compatible manifests.
Use `python3 tools/x16_port_budget.py --help` for the available overrides.

The checker models one fixed region, one resident bank, one contiguous PRG
and the VRAM allocations you supply. It accepts decimal or hexadecimal counts,
an exact fractional tick rate and `--json`. Exit 1 means a known overrun or
conflict and exit 2 indicates invalid input. Exit 0 can include unknowns.
Enter a measured **full** worst-case tick for `--peak-cycles`. A run-time
average, a core-only measurement or a count including idle waiting cannot
establish the peak processing cost. Check extra banks and their transfer
schedule independently.

## 4. Build and verify the release

1. Use [VERA](VIDEO.md) to draw a reference scene. Test corners, priority,
   transparency, flips and a crowded scanline. Compare pixels after applying
   the hardware palette precision.
2. Integrate [input, time and audio](RUNTIME.md). Replay recorded inputs.
   Compare program state every tick around the first disagreement. Stress a
   long session with audio active and record tick backlog, slowest scene,
   stack use and audio underruns.
3. Link and test the split assets first. Package the PRG and compare the
   unpacked code, constants, video memory and audio tables with that build.
   Boot from a directory containing just the release. Check startup,
   simultaneous inputs, exit and restart.
4. Keep the build command, revision, target, artifact size, fidelity gaps
   and evidence with the port. Clearly identify emulator-only validation.

Use the project's own build and test commands for this stage. The
[emulator verification guide](MCP.md) explains which checks need a live
emulator and which can run on a host.

## Working with Codex

The [port-x16 skill](../../skills/port-x16/SKILL.md) follows this process.
To install from a checkout, link the directory into your Codex skills folder.
Keep the checkout available so the linked guides and tools resolve. The
following command leaves any existing installation in place.

```sh
skills_dir="${CODEX_HOME:-$HOME/.codex}/skills"
mkdir -p "$skills_dir"
if [ ! -e "$skills_dir/port-x16" ] && [ ! -L "$skills_dir/port-x16" ]; then
  ln -s "$PWD/skills/port-x16" "$skills_dir/port-x16"
fi
```

In a new session try “Use $port-x16 to assess this program's busiest screen on
the X16. Identify the most uncertain budget and implement a benchmark for it.”
For a comparison, name the other machine and video standard.

[machine]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2001%20-%20Overview.md
[memory]: https://github.com/X16Community/x16-docs/blob/master/X16%20Reference%20-%2008%20-%20Memory%20Map.md
