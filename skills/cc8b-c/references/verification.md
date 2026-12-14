# Parallel translation and exhaustive tests

Use the [clean-room boundary](../SKILL.md#keep-original-program-evidence-local)
throughout. The listing, execution harness, memory map and reference evidence
in the following procedure belong in ignored local storage. For every agent,
separate tests of the original in `tests/original/` from independent port
checks. Only the clean-room tests and information may enter the repository.

## Split at verified boundaries

1. Run the original first. Record its revision or hash, CPU mode, bank,
   address intervals, entry and return conditions, register and flag inputs,
   stack convention, RAM inputs, permitted writes, outputs and device events.
   Identify shared tails, alternate entries and interrupt interactions.
   Verify a raw assembly round trip. Resolve ambiguous code and data with
   traces. Keep a single agreed symbol and state layout.
2. Group overlapping code and mutually dependent routines under one owner.
   Assign disjoint groups to subagents in parallel. Give each its listing
   ranges, dependencies, interface, domain, fixtures and test command. Use
   isolated files or worktrees. Have one agent independently build the
   reference runner and cases from the original, without reading the proposed
   C implementation. If workers are unavailable, keep the same work units
   and perform them sequentially.
3. Give every translator the [C quality requirements](../SKILL.md#recover-the-meaning-before-writing-c).
   Ask for a commented C fragment, named entry points and state mapped to
   the listing, tests actually run, results and unresolved paths. Require a
   cc8b build for the source CPU when supported. Compare the same work in
   original and generated assembly, including bytes, executed instructions
   and cycles. Keep tests and original listings
   outside the shipping core. Never accept a passing stub for a missing
   dependency. Label a stubbed comparison as partial.
4. One integrator owns the final `.c`. Read each fragment without the
   disassembly. A reviewer should be able to explain its inputs, state
   transitions and outputs. Return unexplained register shuffles, numbered
   variables and address-based logic to the translator. Run each fragment, merge one verified
   group, rebuild the real callers, and repeat the group and earlier tests.
   Use an immutable revision for each test run. Let workers start the next
   independent group while it runs. A failure blocks dependent integration
   until the mismatch is understood. Keep the failing input as a regression.

## Make “exhaustive” a testable claim

Define a finite input domain **including live state** before counting cases.
Use independent execution of the original instructions on a trusted runner
or captured hardware results as the reference. A round trip checks encoding.
Recompiling the translated C twice can reproduce the same translation error.

| Input domain | Required cases |
| --- | ---: |
| One byte, including signed bit patterns | 256 |
| Two independent bytes, or one word | 65,536 |
| Two bytes and an incoming carry | 131,072 |
| Three independent bytes | 16,777,216 |
| Two valid packed decimal bytes and an incoming carry | 20,000 |

Multiply by the number of relevant initial modes, bank settings and other
independent inputs. Include decimal mode when it can reach an operation.
For packed decimal, test all 256 byte patterns if invalid digits are
reachable. Use a wide host counter so that enumeration terminates. Record
the number of distinct tuples, skipped cases and any exclusions with reasons.
Testing a byte in one state covers that state alone.

Run a loop equivalent to the following in the host harness. Shard the outer
range across workers if needed. Merge only disjoint shards, checking that no
range was skipped. Reset each engine independently for every tuple.

```text
for a in 0..255 inclusive
  for b in 0..255 inclusive
    for carry in [0, 1]
      initial = fixture(a, b, carry)
      expected = run_original(copy(initial), stop_at_return, step_limit)
      for engine in [host_c, source_cpu_build, destination_cpu_build]
        actual = run(engine, copy(initial), stop_at_return, step_limit)
        compare_observables(expected, actual)
        check_allowed_writes_and_stack(actual)
      passed += 1
require passed == 131072
```

- Initialize registers, live flags, RAM, bank mappings and device reads.
  Guard adjacent memory. Repeat with different scratch fill patterns to
  expose uninitialized reads. Fail on timeout, unexpected trap, unsupported
  instruction or unmapped device access. Test expected traps separately.
- Compare returns, live flags used by callers, changed state, untouched
  regions and ordered device writes. Compare logical fields across layouts.
  Use exact bytes at externally defined memory boundaries. Exclude scratch
  and clobbered registers only when the interface permits it. Preserve
  observable read and write order even when the final values agree.
- Compile the unchanged C with GCC and Clang, including checked host builds.
  Run cc8b at O0 and O1, with debug contracts and production settings.
  Execute assembled code using a runner that supports the required CPU and
  hardware. The [6502 runner](../../../compiler/tests/support/mod.rs) and
  [Z80 runner](../../../compiler/tests/z80_support/README.md) cover compiler
  tests. Check their instruction and device limits. Resolve addresses from
  the link manifest and labels (`.lbl` for 6502). For the 6502 ABI enter
  with decimal mode clear, configure allowed memory, use `call_guarded` and
  check `last_cycles`. A flat linked routine still needs platform integration.
- Exercise a bound just below, at and above its threshold, wraparound and
  carry or borrow transitions. Verify that bad inputs reach their required
  guard. Keep violations of trusted assumptions out of release equivalence
  claims. Check them in debug builds. A passing proof can still rest on a
  false precondition.

For executable patterns in a cc8b checkout, inspect
[6502 contract tests](../../../compiler/tests/contracts.rs) and
[Z80 differential tests](../../../compiler/tests/z80_native.rs).
Run them from the repository root with the host compilers and both assemblers
available. These validate the harness examples. Add cases for the actual
translation and run them too.

```sh
cargo test --release --manifest-path compiler/Cargo.toml --test contracts --test z80_native
```

## Test stateful behavior separately

For small state machines explore every reachable (state, input) transition
from reset, retaining a visited set keyed by all state affecting the future.
Include timers and interrupt phase. Verify that every reachable transition
was exercised before claiming completeness. When the full state space is
too large, exhaust smaller primitives, then use boundary cases, deterministic
seeded sequences, captured traces and long replays. Report these as sampled
coverage. Include rare branches, warm reset, wraparound and the busiest tick.

Stop on the first mismatch. Save the revision, flags, input tuple or shortest
replay prefix, before and after state, program counters and first differing
event. Trace backward to the first divergent operation. Fix the cause and
rerun the failed case, complete domain and integrated suite. Recheck the
[source comparison](source-comparison.md) and time the packaged target with
all services active. State which binaries actually ran, what remained
unavailable, and exactly which domains were exhaustive.

## Verify a whole port with deterministic replays

Keep the original program, the C translation and each linked target as
independent test subjects. Label the evidence by what actually ran.

| Comparison | What a match establishes |
| --- | --- |
| Original image vs reassembled listing and linked tables | Identity of the bytes checked, including table length and order |
| Original instructions vs C on identical inputs | Translation fidelity for the exercised routines, states and observables |
| Clang vs GCC on the same C | Host agreement on the recorded behavior |
| Assembled cc8b output vs agreed host trace | Compiler and ABI agreement on the replayed paths |
| Packaged target vs reference captures | Startup, input, display, sound and timing coverage on the tested environment |

1. **Pin the reference.** Verify revision, length, hashes, bank order and
   entry points. Identify actual instruction traces, independently verified
   tables, hand-written expectations and any stubs. When an original runner
   exists, run it on the same input stream. Where it covers only subroutines,
   name those routines and keep full-program equivalence open.
2. **Specify tick boundaries.** Record initial RAM, settings, random seed,
   input polarity and interrupts. Define exactly when inputs latch, queued
   work drains and outputs are sampled. Log an action number and a tick number
   separately. Start/reset and test probes may consume no game tick.
3. **Make separate traces.** Cover immediate play, cold boot through attract
   and paid start, two players and turn changes, death, saved state, level
   transitions, intermissions, game over and warm restart where applicable.
   Add boundary seeds, unusual simultaneous inputs, known original bugs and
   the busiest scene. Record any injected state or skipped startup sequence.
4. **Serialize a stable snapshot.** Use a versioned schema with named fields,
   fixed widths and explicit byte order. Include actors, timers, direction,
   random state, score, queues, map, tile and color planes, sprite attributes
   and audio state where applicable. Compare defined fields or logical offsets.
   Keep compiler padding, host pointers and scratch bytes out of snapshots.
   Capture ordered I/O events separately when intermediate writes matter.
5. **Generate the host expectation twice.** Build the unchanged C with
   Clang and GCC. Require identical record counts and byte streams. Preserve
   the original-instruction expectations separately. Never update a failing
   expectation from the implementation under test.
6. **Run real target instructions.** Link the same core on each supported
   CPU. Resolve entries and RAM via symbols. Load initialized bytes, clear
   declared zero-filled regions and guard everything else. Feed the same
   actions without resetting between ticks. Compare each return, trap,
   scheduled snapshot and event stream. Check exact end of input and counts.
   Run balanced, size and unguided builds. Report ticks and checkpoints
   separately. Sparse snapshots cannot rule out differences between samples.
7. **Find the first divergence.** Replay the failing prefix with a snapshot
   after every tick from the last agreement. Report the first differing
   field, index, expected and actual byte, input, mode and tick. Trace writes
   to the first offending routine. Compare that routine with the original
   instructions, minimize the case, add a regression and rerun every stream.
8. **Check cost and delivery.** Record code, tables, initialized data, bulk
   RAM, hot state, scratch and stack separately. Count instructions and actual
   cycles or T-states. Include taken branches, page crossings and queued work.
   Report mean, peak and overruns separately for active ticks, startup and
   redraws. Boot the packaged image from a clean directory and test adapter
   output and a second start. Identify emulator versus hardware evidence.

Report the source revision, exact commands, compiler options, input and
expected-stream hashes, original routines checked, tested domains, replay
counts, exclusions and first open mismatch. A complete match on sampled
replays is evidence for those traces. Reserve “identical” for the exact
bytes or bounded behaviors independently compared.
