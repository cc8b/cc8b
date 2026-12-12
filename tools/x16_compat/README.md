# Optional X16 emulator build

Use this when a port needs the Commander X16 testbench or live automation.
The Rust tools build and test without an emulator. The installer uses Python 3,
Git, CMake 3.15 or later, C and C++ compilers, and SDL2 and zlib development
files. It needs network access for the pinned source revisions. The build and
live checks have been exercised on macOS with Apple Silicon.

From the repository root, choose a command.

```sh
# Install the current pinned emulator with local control endpoints.
make emulator

# Keep a second, unmodified upstream build in a separate folder.
python3 tools/install_x16_emulator.py --upstream-only --dest build/x16-stock

# Supply a compatible system ROM of your own instead of downloading r49.
python3 tools/install_x16_emulator.py --rom /path/to/rom.bin --dest build/x16-custom
```

The default output goes into the ignored `emulator/` directory. The installer
leaves existing installations and source checkouts alone. Use an unused
`--dest` for an upgrade. It builds in a temporary directory and verifies a
short 65C02 program through the testbench before publishing the executable,
system ROM, licenses and `versions.json`. The manifest records the two
source revisions and hashes of the executable and firmware.

## Inputs

- [Upstream 15ebcbbf](https://github.com/X16Community/x16-emulator/tree/15ebcbbf4529117a1101a783e6146b5b0dca7995)
  provides the emulator, including the stdin testbench, PCM and VERA updates.
- [X16 system ROM r49](https://github.com/X16Community/x16-rom/releases/tag/r49)
  is downloaded locally. The script checks the SHA-256 digests of the archive
  and the extracted firmware. A user-supplied ROM can have a different digest.
- [The control fork at a5ddb806](https://github.com/benjcooley/x16-emulator_mcp/tree/a5ddb806c23f7b09fe9355966f7138180b78f3cb)
  supplies the files listed in [files.txt](files.txt). The two declaration
  headers complete its public source tree. [The patch](controls.patch)
  connects the controls to the pinned upstream build, adapts register
  access and keeps both keyboard routes. The [emulator license](LICENSE)
  applies to the integration changes.

## Live control

```sh
emulator/x16emu -rom emulator/rom.bin -mcp 8080
```

The fork's `-mcp` starts an HTTP listener on `127.0.0.1`. It supports
`GET /status`, `POST /api/keyboard/type`, `POST /snapshot` and `POST /shutdown`.
An MCP JSON-RPC client needs a separate bridge. The installer does not change
editor settings or start a background server. Only enable the listener when
you intend local processes to control the emulator.

Both builds support `-testbench`. The stock build lacks the fork's HTTP
routes and `-log-file` option. See [the verification guide](../../docs/x16/MCP.md)
for the different checks each interface supports.
