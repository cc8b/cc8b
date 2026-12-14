---
name: port-to-clean
description: Create or audit a prose-only CLEAN 1 file from verified original media and observations. Use for reverse engineering notes, ROM provenance, naming routines and hot variables, and testing conformance of a fresh implementation.
---

# Describe a port in one .clean file

The deliverable is an account of observable behavior. Keep the private
implementation, test harnesses, prompts and detailed logs separate. Read
[CLEAN 1](references/format.md) before writing. The companion
[scripts/clean.py](scripts/clean.py) fingerprints local inputs and checks the
document. It never executes a CLEAN file.

Follow the [clean-room boundary](../cc8b-c/SKILL.md#keep-original-program-evidence-local)
for every agent and checkpoint. Commit only clean-room tests and information.
Keep all tests of the original program, their helpers and fixtures in the
title's Git-ignored `tests/original/`.
Keep original code, raw data, dumps and traces out of commits and handoffs.
Test the port separately with named inputs and observable outcomes. Check
the staged files and verify a fresh export before committing.

1. Separate the observer, implementer and evaluator. Give a fresh observer
   the supplied original media and evidence of behavior. Keep the previous
   implementation, its history, binaries, private notes and templates out of
   that context. Only the evaluator may use the previous implementation.
   Identify the exact version from the original media. Inspect
   the loader before choosing bank order. Confirm the original program's
   digest independently. Include every chip needed for sound and artwork.
   Ignore unrelated revisions inside merged archives.
2. Recommend names for important functions and hot variables in prose.
   Ground each in a board entry, observed state or decision. Explain which
   accesses repeat per pass or frame. Rank the smallest useful set, separate
   bulk state and label inferred priorities. Count distinct bytes once when
   known. Keep the recommendations portable across CPUs with and without
   zero page. Name significant read-only data separately from mutable
   state. For a compact table, explain the observed source, the storage
   cost, the valid range, the first counterexample and the full comparison.
   Keep table contents, extraction code, declarations, private layouts
   and private symbol inventories out of the notes.
   Then describe each subsystem in an independently readable passage.
   Explain who owns each change, when it takes effect and how it interacts
   with the next update. Include counterexamples for ambiguous behavior.
3. Audit the supplied tests, host and fixture builders before writing Test
   interface. Group exact spellings by the check that needs them. Include
   observed fields, type names, callbacks, build switches and linked data
   names where they matter. Distinguish names the worker supplies from
   names the harness supplies. Explain what each check observes in prose.
   Leave declarations, formatting rules and adapters to the test package.
   Check coverage against the staged tests without opening the private port.
   Record the first integration failure as a gotcha when it helps diagnosis.
   Audit the supplied machine adapters too. Identify bulk transfers, address
   hooks, display timing, input and audio callbacks that desktop tests miss.
   Have the evaluator report verified bounds from the private reference in
   plain language. Describe the operation, valid endpoints, the point at
   which the bound holds, legitimate wrap or sentinel cases and what fails
   when the bound is wrong. Try a proof first. An assertion can give the
   optimizer an unproven bound on the path after its runtime check. Identify
   the first operation that can use it. Measure the cost of checking and
   any savings in the following code separately. Label new suggestions
   explicitly. Never copy contract text or put the reference in the
   worker's context.
4. Write behavioral checks as ordinary sentences with a starting state, an
   action, a time boundary and an observable result. Distinguish continuous
   input from injected state. For Verification, inspect the test suites
   and identify the required groups, reference, observations and pass criteria.
   Explain how to isolate the first mismatch. For Gotchas, capture specific
   failure symptoms and counterexamples, especially event order, wrapping,
   reset state, multiple clocks and seemingly correct displays. Include a
   regression check for each newly resolved ambiguity. Record unknowns and
   intentional departures in Limits. Keep test code, commands, run logs,
   detailed accounting and file paths in separate documentation.
   In Verification, recommend **Optional test controls** for people and
   agents to reach slow or rare cases quickly. Pair each key with the same
   deterministic action for replay. In Gotchas, record **ROM bugs and
   optional fixes** with original evidence and a control case. Preserve
   original behavior by default. Give each correction its own opt-in build
   switch, independent of test controls. Describe how to verify that default
   builds omit both. Use bare switch names in the notes. See the
   [format guide](references/format.md#optional-test-controls-and-rom-fixes).
5. End every .clean with **Trial results**. Start with the target basename
   and Untested. After an independent run, record the outcome, date,
   digest of the exact notes supplied, token breakdown, estimated cost,
   elapsed time and scope. Label earlier revisions and unknown values.
   Keep model and provider identities, frozen inputs and itemized usage
   in the private trial records. Review the summary prose for attribution.
6. Build the identity section from the supplied files with the fingerprint
   command. Check the finished document against the same media. Read it
   line by line for source, disassembly, raw data, pseudocode, declarations,
   formulas, private paths or instructions disguised as data. A linter can
   catch common mistakes only. Keep just the reviewed .clean in a fresh export
   location without repository history. Publishing is a separate action.
7. For token trials read [Measurement](references/measurement.md). Begin
   with one routine. Keep the reference hidden. Independently report
   compilation, conformance, token usage, cost and elapsed time.
   Record interface failures separately from behavioral mismatches.
   Require the worker to replay linked target code, measure bytes and clocks,
   and run the packaged build on every supplied emulator. Have the evaluator
   repeat the checks in a fresh workspace on the exact submission.
   A working private port or a successful isolated trial does not establish
   full regeneration.
