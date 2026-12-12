# When to use X16 MCP

Use an emulator testbench to compare program state one tick at a time.
Use a running emulator to exercise audio clocks, the display, controls
and interrupts. The compiler and [budget checks](README.md#3-budget-the-whole-machine)
work independently of both.

## Optional installation

Run `make emulator` from the repository root to install the pinned X16
emulator and matching system firmware under `emulator/`. The [installer guide](../../tools/x16_compat/README.md)
lists build prerequisites and the stock upstream option.

The enhanced build's `-mcp PORT` flag enables the fork's loopback HTTP
endpoints. A local test script can use these directly. A client expecting the
Model Context Protocol over JSON-RPC needs a separate bridge.

## Choose the right check

| Question | Interface | Evidence |
| --- | --- | --- |
| Do the translated routines agree with the reference? | Host test or deterministic CPU testbench | Compare state at each tick using the same input trace. |
| Does the packaged program boot by itself? | Ordinary emulator or hardware | Start from a directory containing only the release, then exit and launch again. |
| Does the display respond to input? | Live emulator with manual input or MCP | Record the input sequence and capture the resulting picture and audio. |
| Do interrupts leave enough time for the main loop? | Instrumented live run | Inspect tick progress, pending updates, stack use, bank guards and audio refill counters. |
| Do simultaneous buttons and releases work? | Controller or an API that exposes press and release events | Test chords, cancellation, held buttons and return to neutral. |

## Run a repeatable session

1. Record the emulator version, system firmware revision and PRG checksum. Check
   the emulator's supported options before selecting a testbench or MCP.
   Use the project's own build and launch commands. For the layout of
   the separate checkout, see [Optional ports](../README.md#optional-ports).
2. Boot the PRG first with a normal display and audio clock. Establish a
   short input sequence that reaches a repeatable scene. Save a reference
   frame and note when the first sound should occur.
3. If the emulator exposes MCP, repeat that sequence in an isolated instance
   using its local endpoint. Compare the resulting frames, sound and
   [input trace](RUNTIME.md#translate-input-once-per-update).
4. To measure timing, use the program's own counters or a verified trace.
   Run a busy scene long enough for repeated PCM refills. Check
   [tick and audio progress](RUNTIME.md#verify-the-port) and repeat the
   session on hardware before claiming hardware compatibility.

## Check interface limits

A text-only keyboard endpoint cannot represent all key releases or held
buttons. Use physical input or a controller API for those checks. Verify
that the testbench advances the clocks you need before measuring audio or
raster timing. For CPU state at an exact instruction boundary, use a
synchronous testbench read. A running emulator can advance while a snapshot
is being collected.
