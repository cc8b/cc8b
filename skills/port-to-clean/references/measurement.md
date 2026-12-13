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
