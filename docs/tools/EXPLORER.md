# Local compiler explorer

Edit C on the left and inspect generated **6502** or **Z80** assembly on the
right. The explorer calls the same Rust compiler library as the CLI. You can
view, copy and download the complete listing without installing an assembler
or running the generated code.

Run the [explorer](../../compiler/explorer/) from the repository root.

```sh
cargo run --manifest-path compiler/Cargo.toml --bin eightbit-explorer
```

Open [127.0.0.1:8765](http://127.0.0.1:8765). Stop the server with Ctrl+C.
Append `-- --port 8766` to choose another port or `-- --port 0` to let the
server choose a free port and print its URL.
The default `cargo run --manifest-path compiler/Cargo.toml -- ...` remains the
ordinary `cc8b` CLI.

## Using the workbench

Select **NMOS 6502** (the default) or **Z80** under **Target**. Switching
targets recompiles the current source. The browser remembers your choice.
For a quick comparison, load **Byte arithmetic**, enter `average` under
**Entry roots**, then switch targets to see how each CPU handles the carry.

- Edit a curated example, open a `.c` file, or paste your own source. The browser
  retains source and options in local storage. Importing an example or file asks
  before replacing the editor. Compilation errors leave the source intact.
- Click **Compile** or press **⌘/Ctrl+Enter**. Tab indents and Shift+Tab
  outdents. Press Escape then Tab to leave the editor with the keyboard.
- Both targets support O0, optimized compilation (O1) and debug contract guards.
- Z80 at O1 automatically uses a matching [embedded profile](CC8B.md#embedded-profiles).
  **Profile applied** appears beside the listing size. Clear **Use embedded
  profile** and compile again to compare. The contract comparison uses the
  same setting. O0 and the 6502 kernel compiler ignore profiles.
- Use **Entry roots** to isolate one function or export comma-separated roots.
  A blank field selects `main` when present, otherwise every definition.
  Clicking a function's name fills this field.
- **Compare with O0** adds baseline bytes and savings to the cost table. Use the
  assembly dropdown to switch between selected output and O0. A baseline that
  cannot compile, such as one exceeding scratch limits, does not hide successful
  optimized output.
- Download the C source or the selected listing. You can also copy the listing
  to the clipboard.

## Inspect contract effects

Start with **Contract effects** at O1 with debug checks off and an empty
entry list. **View without contracts** switches to a second build at the
same optimization level and entry roots. The source stays unchanged.
This comparison removes proofs, assumptions and assertions together.
It can change behavior and is intended only for inspection. **Compare with O0**
answers a different question by keeping the contracts and changing optimization.

| Function | 6502 bytes with / without | Z80 bytes with / without | What changed |
| --- | ---: | ---: | --- |
| `tile_column` | 6 / 101 | 13 / 43 | A caller guarantee eliminates a clamp. |
| `checked_column` | 193 / 101 | 82 / 43 | Runtime checks enforce the input range. |
| `wrapped_column` | 5 / 5 | 9 / 9 | The mask proves the bound without extra code. |

Watch the instruction count for `tile_column` as you switch listings. On
6502 the caller guarantee cuts 52 instructions to 5 and gives a fixed
15-cycle path. On Z80 it cuts 22 instructions to 8 and gives a fixed
62-T-state path. Both versions show **dynamic** timing without contracts.

Choose **Checked division · Z80**. The range check allows byte division.
The function grows from 23 to 90 bytes, while shared helpers and traps
shrink from 207 to 57. **Total code falls from 230 to 147 bytes.**
Delete only `EIGHTBIT_ASSERT` and compile again. The remaining proof now
fails because an arbitrary input can produce a digit greater than nine.
A failed proof always produces a diagnostic. Restore the check to continue.

[Prove a fact first](CONTRACTS.md). If that fails, verify the logic and
use an assertion when a runtime check makes sense. An assumption needs
a caller guarantee. Enable **Debug contracts** to check it. Counts include
active contract statements outside the chosen roots. Runtime guards count
checks in the selected program. One assertion can generate several checks.

## Reading the costs

The **Function costs** table and totals follow the assembly dropdown.
Switch back to **Selected output** to see byte savings against O0 and
the effects of contracts.

- **Code bytes** measure the encoded size of each function.
- **Instructions** count each emitted instruction once, even in loops or
  on mutually exclusive paths. Labels and embedded table data add no
  instructions.
- **Cycles** (6502) and **T-states** (Z80) measure the time for a straight
  path through a function, including the return. The estimate excludes
  the caller and hardware wait states. **Dynamic** means there is no
  single static estimate. Run representative inputs on the target to
  measure those paths.

Try `uint8_t f(uint8_t x) { return x + 1u; }` at O1 on Z80. The two memory
transfers, increment and return take **8 bytes** and **4 instructions**.
The transfers take 13 T-states each, the increment 4 and the return 10,
for a total of **40 T-states**. Branches, calls and repeating block
instructions keep their size and instruction count but show dynamic timing.

**NMOS 6502** uses the [kernel compiler](CC8B.md) and emits ca65 assembly.
Choose Best size, Fastest, Generic or a specific candidate. Candidate numbers
are local to each function. Isolate one entry root before forcing a candidate.
Candidate zero is the generic lowering.

6502 timing can also depend on code or data placement. Fastest falls back
to code size and scratch when timing is unknown. Scratch measures private zero-page use
from `$40`. Arrays count as separate data bytes. Callers must enter with
decimal flag D clear. Compiled routines preserve binary mode.

**Z80** uses the [whole-program compiler](Z80.md) and emits Pasmo assembly.
Each function's code size includes its switch tables. Total code also includes
shared arithmetic helpers and contract traps. The comparison panel breaks
out this cost when present. Argument bytes describe the parameters.
Functions on separate call paths can share frame storage. Use the static
RAM total for the memory budget. The explorer hides the 6502 instruction
selection controls on Z80.

## Implementation and limits

The server is written in Rust using only the standard library and the existing
compiler crate. HTML, CSS, JavaScript, and curated examples are embedded in the
binary. No request can read an arbitrary path, write a file, or run a shell
command. Assets and examples update when the server is rebuilt and restarted.

The listener binds only to `127.0.0.1`. Host and browser-origin checks reject
foreign websites, and assets have a restrictive content security policy.
Requests have 16 KiB header and 64 KiB source limits, five-second socket
timeouts, and a fixed four-worker pool with a bounded queue. Compiler input is
limited to 8,192 tokens and 128 nesting levels, including recognized contract
comments. Use the explorer only for trusted local development. Socket
timeouts do not limit compiler execution time.

## Local HTTP API

Send UTF-8 C source as a `text/plain` body to `POST /api/compile`. For example,
request the optimized Z80 listing and its O0 baseline from the repository root.

```sh
curl -H 'Content-Type: text/plain' --data-binary @compiler/examples/byte_kernels.c \
  'http://127.0.0.1:8765/api/compile?target=z80&opt=1&baseline=1&entry=average'
```

Use `target=z80` or `target=6502`. Omitting `target` selects 6502. Both accept
`opt=0` or `opt=1`, `debug=1` for contract checks, `baseline=1` for comparison
and `entry` for comma-separated roots. Add `contracts=1` to request the
same-settings comparison. For a source with contracts the `contracts`
object reports `prove`, `assert` and `assume` counts and a `without` build.
The selected listing reports `output.guards`. A secondary comparison error
leaves a successful selected build available. Only 6502 accepts `policy` with values
`best`, `fastest`, `generic` or `candidate:N`. Omit `policy` on Z80.

For Z80, `profile=0` disables automatic profile selection. The default is
`profile=1`. The `profile_applied` field in each Z80 output indicates whether
the compiler used a matching profile for that listing.

Responses contain JSON with assembly, per-function statistics and an optional
O0 listing, or a diagnostic. Entries in `output.functions`, `baseline.functions`
and `contracts.without.functions` include `bytes`, `instructions` and one timing
field, `cycles` on 6502 or `t_states` on Z80. A null time with a known count
means dynamic timing. If a Z80 encoding cannot be counted, its costs are
null and the listing remains available.

`GET /api/examples` returns the embedded examples.
Unknown options and ambiguous HTTP framing are errors.

Run the server and API tests from the repository root.

```sh
cargo test --manifest-path compiler/Cargo.toml --bin eightbit-explorer
```

They cover actual compilation, diagnostics, roots/debug/selection options,
baseline output, instruction counts, straight-line and dynamic timing,
example validity, JSON escaping, HTTP limits, fixed routing,
host/origin checks, and nesting limits. Browser checks cover editing, option
changes, compilation errors, and responsive layout.
