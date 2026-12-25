<h1 align="center">
  <img src="https://raw.githubusercontent.com/cc8b/cc8b/main/images/cc8b.svg?raw=true" width="312" alt="cc8b!">
</h1>

**cc8b is a hyper-optimizing 8bit C compiler for the 6502, 65816 and Z80.** It is designed 
to support c as a portable assembly language to document (in source form) and port classic 
8bit games and software to other 8bit retro platforms (and modern desktop/mobile) natively.

cc8b is designed to be used by agents to auto-port software to other platforms. This is 
called "platform-shifting" - where an 8bit program for one plaform can be moved relatively
easily to another platform, even if it has a different processor, video/audio hardware, etc.

[Install](#install) · [Use cc8b](#use-cc8b) · [Port with agents](#port-with-agents) ·
[Emulators](#emulators) · [Benchmarks](#benchmarks)

## Arcade games compiled from C

| Game | CPU | ROM bytes (budget → used) | Mean clocks per update (original → cc8b) | Fewer clocks |
| --- | --- | ---: | ---: | ---: |
| Pac-Man | Z80 | 16,384 → 15,136 | 16,272 → 15,599 | **4.14%** |
| Donkey Kong | Z80 | 16,384 → 16,314 | 12,359 → 11,242 | **9.04%** |
| Centipede | 6502 | 8,192 → 8,175 | 9,016 → 8,917 | **1.09%** |

All three builds boot and play in MAME. Centipede’s gameplay build omits
operator diagnostics. [ROM sizes and clock measurements](docs/PERFORMANCE.md#arcade-rom-comparison)

In [compiler benchmarks](#benchmarks), cc8b was fastest on **33 of 33**
original comparisons and **1 of 6** added comparisons across the two CPUs.

## What cc8b does

We tune cc8b for coding agents that port software or build new programs.
It can keep a ninth bit in carry, put counters in zero page and turn a
bounded byte search into a Z80 `CPIR` instruction.
[See the C and assembly](docs/tools/EXAMPLES.md) or browse the
[optimization inventory](docs/internals/OPTIMIZATIONS.md).

## What it isn't

cc8b supports a [freestanding subset of C99](docs/tools/CC8B.md#current-language-and-runtime-limits)
and leaves out a full standard library. **Agents create what the app needs,
nothing more.**

Recursion is a low priority for now. cc8b uses one frame per function and
rejects recursive calls. Prefer loops or a bounded work list on small machines.

## Install

Install [Rust and Cargo](https://rust-lang.org/tools/install/) with the
[build tools for your system](https://doc.rust-lang.org/book/ch01-01-installation.html).

- **macOS** — Run `xcode-select --install` for Git and the build tools.
- **Windows** — Install [Git](https://git-scm.com/install/windows) and the
  Visual Studio C++ build tools Rustup requests.
- **Linux** — Install Git and a C toolchain. On Debian or Ubuntu, use
  `sudo apt install git build-essential`.

Open a new terminal or PowerShell window.

```sh
git clone https://github.com/cc8b/cc8b.git
cd cc8b
cargo install --locked --path compiler --bins
cc8b --version
```

## One C program, any machine

We test cc8b on ports that share the **same C code** across the Commander
X16, Wildbits K2, Mac, Windows and Linux.

**A port runs native code on the destination CPU.** It uses the destination
machine’s own hardware. It needs neither an emulator for the original CPU
nor an FPGA recreation of the original machine.

<p align="center">
  <img src="https://raw.githubusercontent.com/cc8b/cc8b/main/images/native-port.png?raw=true" width="640" alt="Native graphics output from an 8-bit port running on the Commander X16.">
  <br>
  <em>A native build compiled with cc8b, captured in the Commander X16 emulator.</em>
</p>

## Use cc8b

Compile [`average`](compiler/examples/byte_kernels.c) from the repository root.

```sh
mkdir work
cc8b --target 6502 --entry average --stats compiler/examples/byte_kernels.c -o work/average.asm
```

The expression `(left + right) >> 1` takes **7 bytes and 16 cycles** on the
6502, including the return. Try `--target z80` or `--target 65816`, or run
[`eightbit-explorer`](docs/tools/EXPLORER.md) to compare listings in your browser.

## Port with agents

Give your agent the [cc8b C skill](skills/cc8b-c/SKILL.md). Ask it to
[disassemble with `da8b` and reassemble with `as8b`](docs/PORTING.md#porting-with-an-agent),
compare every byte, then translate the behavior into
[**one portable `.c` file**](skills/cc8b-c/SKILL.md#one-c-file-per-port).
Bind [hardware macros](docs/tools/CC8B.md#compile-time-hardware-bindings)
outside the file. Replay the same inputs on every target.

## Emulators

Use Make, Python 3 and the dependencies in each guide.

- [Commander X16](tools/x16_compat/README.md) — Run `make emulator`, then
  `emulator/x16emu -rom emulator/rom.bin` to boot.
- [Wildbits K2](tools/k2/README.md) — `make k2-run` installs the emulator and
  firmware and boots SuperBASIC. `make k2-probe` runs the bundled C example.

## Benchmarks

We timed validated builds in local emulators on an Apple silicon Mac.
The original set includes 14 standalone tests, six game batches and 13
other measurements of game logic. Some rows cover the same code.

| cc8b vs. other C compilers | Fastest | Smallest | Both in one build |
| --- | ---: | ---: | ---: |
| 6502 | 19/22 | 12/22 | 6/22 |
| Z80 | 15/17 | 14/17 | 10/17 |
| **Total** | **34/39** | **26/39** | **16/39** |

We tried several C layouts and compiler options. The fastest and smallest
builds can differ. Fletcher-16 and bit reversal were faster elsewhere on
both CPUs, as was Donkey Kong attract mode on 6502.

[Results by workload](docs/internals/BENCHMARKS.md) ·
[New board replays](docs/internals/BENCHMARKS.md#board-replay-checks) ·
[Toolchains, method and assembly comparisons](docs/PERFORMANCE.md)

[Compiler guide](docs/tools/CC8B.md) · [Build and test](docs/tools/README.md) ·
[Porting guide](docs/PORTING.md) · [X16 skill](skills/port-x16/SKILL.md) ·
[Clean-room notes](skills/port-to-clean/SKILL.md)
