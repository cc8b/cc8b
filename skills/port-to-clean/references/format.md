# CLEAN 1

A .clean file is UTF-8 text with LF line endings and one final newline. It contains
only provenance, descriptions of the original behavior, recommended names
for routines and frequently used state, required test names, plain-language checks,
verification criteria, gotchas and known differences. A reader never
evaluates the text.

## Structure

The first line is **CLEAN 1**. The next three lines start with **Title**,
**Platform** and **Processor**, each followed by a space and its human-readable
value. Leave one blank line after Processor. Follow it with eight nonempty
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
- **Gotchas** describes likely mistakes with a discriminating observation
  for each. Give a boundary, a counterexample or a symptom that identifies
  the mistake. Keep this section useful to someone debugging a fresh port.
- **Limits** separates verified facts, approximations and unknowns.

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
reference digests, formatting rules and measurement records stay outside
the document.

## Minimal example

The example identifies a fictional eight-byte file. Headings and identities
are the only structural lines. The prose can wrap across lines.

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
and reinserting it registers a second entry.

## Verification

Compare the entry lamp and counter against the original reader on every
tick from power on through removal. Both must match, including the first
tick after reinsertion. Check the first differing tick for a missed edge.

## Gotchas

The lamp remains lit throughout a long read. Two entries with no dark
tick between them reveal a repeated count even if the lamp looks right.

## Limits

Power loss during a read is unverified.
~~~

## Commands

From the skill directory, inspect the archive locally and select each
required member explicitly. For a simple two-bank example use

~~~sh
python3 -B scripts/clean.py fingerprint original.zip --program bank-a bank-b --support colors --image board.rom
python3 -B scripts/clean.py check title.clean --rom original.zip --export new-directory
python3 -B scripts/clean.py check title.clean --image board.rom
python3 -B scripts/clean.py excerpt gate.clean "Card detection"
~~~

For a single flat Program use the fingerprint command with the input path
alone and verify it with `--rom`. For a worker with only the combined Image,
`--image` checks that file alone. Export requires `--rom` and creates a new
directory holding only the checked .clean file. Omit all options to check
structure and common contamination patterns alone. The excerpt command checks
the whole document, then prints one uniquely named passage. It does not verify
media. Use it to limit context for a single routine. New versions require a
different first line. Readers must reject unknown versions.
