# CLEAN 1

A .clean file is UTF-8 text with LF line endings and one final newline. It contains
only provenance, descriptions of the original behavior, recommended names
for routines and frequently used state, required test names, plain-language checks,
verification criteria, optional test controls, observed bugs, proposed
corrections, known differences and a compact reconstruction trial result.
A reader never evaluates the text.

## Structure

The first line is **CLEAN 1**. The next three lines start with **Title**,
**Platform** and **Processor**, each followed by a space and its human-readable
value. Leave one blank line after Processor. Follow it with nine nonempty
level-two headings in order. Use a dollar sign for hexadecimal addresses.

- **Sources** identifies the supplied media and their SHA-256 digests.
- **Recommended names** has three passages in order, **Function names**,
  **Hot variables** and **Read-only data**. Give a short name, the original
  location when known, and the behavior it identifies. Explain what makes a value worth fast
  access. If the evidence is insufficient, say what remains unknown.
- **Behavior** describes the machine and game. Use level-three subheadings
  for individual subsystems so a model can request one passage at a time.
- **Test interface** identifies the exact names the supplied checks depend
  on. Group them by observation. Explain who supplies each name, what the
  test observes and any size or timing constraint it verifies. If the tests
  observe external behavior alone, say so. Keep signatures, layouts and
  source formatting requirements in the separate test documentation.
- **Checks** gives named cases a reader can reproduce. State the starting
  conditions, input or injected change, observation time and expected result.
  Include at least one case that should produce no change.
- **Verification** states which test groups must pass and how to tell.
  Name the independent reference, the fields or events to observe, the
  comparison order, pass criteria and how to find the first difference.
  Distinguish tests of original behavior from comparisons between builds.
  Include a short account of bounds checked in the reference port when
  available. Identify the routine or event, the units, the last valid
  value and the first invalid one. A proof needs evidence at that point.
  A successful assertion establishes a bound for later code generation
  even when the compiler cannot prove the original condition. Place it
  before the first operation that needs the bound. An explicit cc8b
  assertion comment can retain a guard in an optimized build. State
  whether the source separately limits it to diagnostic builds. Preserve
  ordinary wraparound and valid one-past sentinels. Explain which switches
  enable diagnostics. Give observed changes in bytes and clocks only when
  measured. If the reference has no contracts, label proposals explicitly.
  Use prose throughout, including for the bounds. Leave expressions,
  directives and commands in the separate test package.
  State the linked targets, release and checked replay requirements and
  which startup, input, gameplay, display and audio evidence must be seen
  on supplied machines. Keep CPU timing separate from the total package.
- **Gotchas** describes likely mistakes with a discriminating observation
  for each. Give a boundary, a counterexample or a symptom that identifies
  the mistake. Keep this section useful to someone debugging a fresh port.
- **Limits** separates verified facts, approximations and unknowns.
- **Trial results** records the outcome and cost for the named target.
  Use Untested until a full reconstruction trial has run.

Each source line has four space-separated fields. The first is the role,
the second is a filename, the third is the byte length in decimal and the
last is the lowercase SHA-256. A filename can contain spaces. Only the
basename appears, with no directory components. Use the following roles.

| Role | Meaning |
| --- | --- |
| Archive | The exact ZIP file as received |
| Program | One required input in logical order |
| Support | A required non-program chip or other asset |
| Image | Optional named flat program formed by concatenating the Program files in order |

Use either a single flat Program or one Archive with named members. The
Image role only applies to plain concatenation. For interleaved or banked
layouts, describe the physical wiring in Behavior and omit Image. A renamed
or repacked archive may contain the same chips. Verify both identities and
report any change to the input file separately before updating provenance.
A CPU image alone cannot verify the support chips.

## Editorial boundary

Use sentences. A bare identifier is a suggested label unless the Test
interface identifies it as required by a particular check. Link a
function name to an address or range in the original program. Describe
the effect in terms of the machine and player. For a timer, describe who
resets it, what happens at the boundary, and which event wins on a tie.

Choose names for the main entry points, decisions and values that would
otherwise be easy to confuse. A short name can also appear in the relevant
behavior passage so that passage stands alone. Prefer the observed purpose
over a numbered name. Distinguish current from pending state and shared
from per-actor values. Identify estimates based on cadence separately from
measured use. Count original state bytes only when justified. Leave room for
temporaries in the 256-byte hot budget. Placement is up to the target.

Describe important read-only data separately. Explain which observations
it represents, where they come from and which mutable state selects them.
For compact data, give the byte cost, why it covers ordinary play, where
the first counterexample occurs and how to test full coverage. A derived
table has no original address of its own. Cite the consumer and the
original inputs. Leave out the actual entries and the extraction code.

Exclude source in any language, signatures, interface definitions, declarations,
private symbol dumps, struct layouts, compiler directives, assembly mnemonics,
listings, pseudocode, step-by-step mechanical transcriptions, code fences, scripts, generators,
patches, encoded materials, literal tables, artwork, prompts and private
file paths. Numerical facts and hardware addresses belong in prose.
Descriptions of test cases are appropriate. Executable tests, private
reference digests, formatting rules and detailed usage logs stay outside
the document.

## Trial results

Put this section last. Older drafts without it remain readable. Each new
export needs a result. For an untested target include only the two lines
shown in the minimal example. After a trial use this order, followed by
short prose describing the tests and limits. The following values are
illustrative.

~~~text
## Trial results

Target gate.c
Result Passed
Date 2026-01-01
Tested notes SHA-256 56c87c0b29aa492501288fa7a5cb3da932db31ff0108b721b1c07411d99ea9ae
Total tokens 11,500
New input 1,000
Cached input 10,000
Output 500
Estimated cost USD 0.12
Elapsed seconds 90

One worker passed the held-card and reinsertion checks. The estimate
covers worker usage only. The timed run used an earlier draft.
~~~

Use the bare target filename without a directory. The result is Passed,
Failed or Incomplete for a measured attempt. Give the calendar date and
lowercase SHA-256 of the actual notes supplied. Keep model and provider
names out of the fields and summary prose. The digest identifies the input
before adding these measurements. Label later
edits explicitly. Count new input, cached input and output once each. The
checker verifies the total. Use lowercase `unknown` for unavailable token
counts, cost or time. Give the estimated cost in USD and distinguish it
from a billed amount. Include retries through the first independent pass
or the stopping point. See [Measurement](measurement.md).

## Optional test controls and ROM fixes

Use the following level-three passages when applicable. They can be read
individually with the excerpt command. Keep suggestions outside **Test
interface** so they cannot be mistaken for required names.

- Under **Verification**, add **Optional test controls**. For each useful
  shortcut give the key, an equivalent named agent action, the allowed
  starting state, when it takes effect and a visible or measurable result.
  Prefer a few actions that exercise real transitions, such as finishing a
  stage, triggering a bonus or advancing one frame. Keep coin, start and
  direction inputs available in ordinary builds. Label injected cases and
  verify the ordinary path separately.
- Under **Gotchas**, add **ROM bugs and optional fixes**. Identify the
  revision and original entry, a small reproducer, the observed result,
  and an unaffected case. Give each proposed correction a separate switch
  and a precise expected difference. Explain how far the evidence extends.
  Put suspected bugs and uncovered behavior in **Limits**. Port errors
  need ordinary corrections and regression tests.

In the companion build guide, recommend `#ifdef CC8B_TEST_KEYS` around
the optional bindings, agent commands, state, strings and dispatch sites.
Give each correction a distinct guard such as `#ifdef FIX_ENTRY_COUNT`.
These are project conventions. Leave the symbols undefined by default.
Defining one as zero still enables a presence guard. Test keys must never
implicitly enable corrections. Keep compiler directives out of CLEAN text.

Check a clean default build against the original observations. Inspect the
preprocessed source and linked map for leftover shortcuts, alternate paths
and storage. With controls enabled but idle, repeat the same input trace.
Then compare a key press and its agent action at the same boundary. Test
each fix alone against its changed case and unaffected control. Keep the
original expected results for the default build.

## Minimal example

The example identifies a fictional eight-byte file. Keep each identity
and trial field on a single line. The prose can wrap across lines.

~~~text
CLEAN 1
Title Gate
Platform Handheld
Processor Z80

## Sources

Program gate.rom 8 9c56cc51b374c3ba189210d5b6d4bf57790d351c96c47c02190ecf1e430635ab

## Recommended names

### Function names

At $0002 card_tick observes the reader once per tick.

### Hot variables

The previous sensor reading card_present at $0080 matters on every tick.
Its priority is an estimate based on the sampling rate.

### Read-only data

The card reader has no known lookup tables.

## Behavior

### Card detection

The reader at $0002 counts a card once, even if it stays in the slot.

## Test interface

The held-card check calls card_tick and observes card_present. The test
supplies the sensor input and counts changes in the entry lamp.

## Checks

### Held card

Holding a card in the slot for ten seconds registers one entry. Removing
it for two ticks and reinserting it registers a second entry.

## Verification

Compare the entry lamp and counter against the original reader on every
tick from power on through removal. Both must match, including the first
tick after reinsertion. Check the first differing tick for a missed edge.

### Optional test controls

Only a test build with CC8B_TEST_KEYS would offer P for pause and period
for step. While paused, one step advances the reader by one tick. The agent
can request the same step. A held key must not advance it twice.

## Gotchas

The lamp remains lit throughout a long read. Two entries with no dark
tick between them reveal a repeated count even if the lamp looks right.

### ROM bugs and optional fixes

In the original at $0002, removal and reinsertion one tick apart lose
the second entry. Two ticks apart count both. A proposed FIX_ENTRY_COUNT
build would count both in either case. Default builds preserve the missed
entry and omit the correction.

## Limits

Power loss during a read is unverified.

## Trial results

Target gate.c
Result Untested
~~~

## Commands

From the skill directory, inspect the archive locally and select each
required member explicitly. For a simple two-bank example use

~~~sh
python3 -B scripts/clean.py fingerprint original.zip --program bank-a bank-b --support colors --image board.rom
python3 -B scripts/clean.py check title.clean --rom original.zip --export new-directory
python3 -B scripts/clean.py check title.clean --image board.rom
python3 -B scripts/clean.py excerpt gate.clean "Card detection"
python3 -B scripts/clean.py excerpt gate.clean "Trial results"
~~~

For a single flat Program use the fingerprint command with the input path
alone and verify it with `--rom`. For a worker with only the combined Image,
`--image` checks that file alone. Export requires `--rom` and creates a new
directory holding only the checked .clean file. Omit all options to check
structure and common contamination patterns alone. The excerpt command checks
the whole document, then prints one uniquely named passage. It does not verify
media. Use it to limit context for a single routine. New versions require a
different first line. Readers must reject unknown versions.
