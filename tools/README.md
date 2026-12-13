# Porting utilities

Run these helpers from the repository root. The compiler, explorer,
assembler and disassembler live in [compiler/](../compiler/).

| When to use it | Utility | Verification |
| --- | --- | --- |
| Test the C core on a desktop | [test_c_portability.py](test_c_portability.py) builds the unchanged examples and memory runtime with Clang and GCC. | `make test-c` |
| Before packaging an X16 build | [check_x16_budget.py](check_x16_budget.py) compares the cc8b link manifest with `od65` object sections, checks alignment and reserves adapter space. | [test_x16_budget.py](test_x16_budget.py) |
| After choosing a machine layout | [x16_port_budget.py](x16_port_budget.py) checks resident memory, bank use, PRG loading, tick time and VERA memory from layout manifests and measurements. | [test_x16_port_budget.py](test_x16_port_budget.py) |
| Install an optional X16 test environment | [install_x16_emulator.py](install_x16_emulator.py) builds a pinned emulator and runs its CPU smoke test. | [test_install_x16_emulator.py](test_install_x16_emulator.py) |
| Run a Wildbits K2 program | [k2emu](k2/README.md) boots the K2 MMU firmware or cold-loads a PGZ built from a cc8b image. | `make test-k2` and `make test-k2-basic` |

Run `make test-tools` for both budget suites and the offline installer tests.
See the [X16 guide](../docs/x16/README.md#3-budget-the-whole-machine) for a
worked budget. For a packaged program, `python3 tools/x16_port_budget.py --build build/x16`
reads manifests in that directory. Use `--manifest path/to/layout.json`
for one file. Supply the actual frequency with `--tick-rate` when it differs
from the 60 Hz default.

`make emulator` uses [x16_compat/](x16_compat/README.md) for live controls.
It reads the source list in `files.txt`, adds `keyboard_processor.h` and
`mcp_server.h` and applies `controls.patch`. The directory also carries the
integration license. Use `--upstream-only` with the installer for a stock build.
