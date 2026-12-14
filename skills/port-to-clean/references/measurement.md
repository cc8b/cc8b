# Testing the usefulness of the notes

Prepare a fresh workspace with an explicit list of inputs. Include the
selected .clean, the verified original media, compiler tools, headers and
the conformance tests and support files needed for this scope. Check the
tests for copied implementations, source extracts, hidden reference paths
and generated fixtures. Label tests generated from a candidate as compiler
comparisons. They cannot establish original behavior on their own.

Exclude Git metadata, prior implementations, caches, build products,
annotated translations and other ports. Do not mount the private checkout.
Use an isolated machine or sandbox for a strict blind trial. A fresh
conversation and a directory boundary on a shared machine give a weaker
result. State which was used. Keep execution of candidate code isolated
from secrets and writable project files.

Stage the reviewed bindings and record the machines that must run before
the worker starts. Provide local emulators and their required firmware in
the isolated environment separately from the prose export. Preflight with
known-good inputs in another directory. Retain the required machine list
at evaluation time even if an executable or asset disappears.

Select the task and independent checks before starting. For a paired trial
use two fresh contexts with identical model, tools, media, task, test access,
time limit and token budget. Only one receives the notes. Start the clock
before presenting the task. Stop at the first passing run or agreed cap.
Include failed attempts, tools, questions, repairs and all worker sessions.
Save input, cached input and output counts as supplied by the model runner,
elapsed time, cost, settings and first mismatch in the private report. If the
provider omits usage, mark it unknown. Never substitute a tokenizer estimate
for billed usage. Report any human intervention.

Copy a compact [Trial results](format.md#trial-results) summary into the
title's .clean file. Use the SHA-256 of the frozen file the worker received,
including any earlier result it contained. Never edit the frozen copy.
State whether later edits have been tested. Keep full-game results distinct
from pilots. Count cached input once, and include reasoning in output only
once. Note whose usage was measured, the pricing basis and any excluded
work. Keep model and provider names, pricing links, billing identifiers,
request logs and private source hashes in the private report. Review
free-form text for identifying details before export.

Verify both candidates with the same original-instruction oracle or observed
replays. Vary hidden inputs, reset memory and check all observed side effects.
Check host and native builds separately. Record limitations and coverage.
A different implementation can pass. Matching a private file digest is not
a requirement. Keep every helpful passage that shortens time to conformance
across repeat trials. If the trial needed information missing from the notes,
describe the observed interaction or a counterexample, never the fix in code.

Original-program checks run only in the evaluator's private checkout. Keep
them and their fixtures in ignored `tests/original/` directories. Give the
worker only independently reviewed clean-room checks. Confirm that an export
cannot follow a link or copy a directory into local reference material.

## Bounds and target execution

The evaluator inventories existing proof and assertion sites in the
reference. Check whether build switches enable them. For each site, test
the last valid input, the next value, rollover and relevant sentinel paths.
Confirm a deliberately false tighter proof fails and an invalid caller
triggers a diagnostic before a bad access. Keep negative mutations private.
Try a proof first. Use a debug assertion when the compiler lacks a fact
that independent tests or callers establish. Never silence a failure by
narrowing an input, assuming the desired result or hiding an original bug.

To attribute a speedup, hold the compiler, roots, profile, inputs and flags
fixed. Remove only the annotations in a disposable comparison. Compare
linked bytes, executed instructions and per-frame clocks. Measure the
checked build separately. A proof can protect a useful bound without
changing the emitted code. Report that outcome explicitly.

The worker must execute release and checked images on every applicable
linked CPU, including 6502, Z80 and 65816 where supported. Compare reset
and the entire input trace with independently checked host observations.
Require the expected record counts. Save the first disagreement and reject
missing or truncated traces. Report core code, read-only data, initialized
and zero-filled RAM separately from platform glue and packaged size.
Measure executed instructions, average, tail and worst clocks on a specified
workload. Count frame-budget misses using each machine's own clock units.

For each supplied emulator, build the actual package and boot it. Exercise
input into active play and require fresh evidence of the expected display
and sound. Describe instrumentation and any untested hardware. A linked
CPU run or desktop preview alone cannot qualify a supplied machine. Mark a
missing or failed required replay incomplete or failed. If none were
supplied, report core coverage only. Recheck the submission digest and
device list before recording success. Preserve the original timing and
scope when extra tests or subsequent repairs are added.
