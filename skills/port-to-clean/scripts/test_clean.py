"""Synthetic media and prose. No private port required."""
from hashlib import sha256
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from zipfile import ZipFile

import clean


def document(rows):
    return ("CLEAN 1\nTitle Gate\nPlatform Handheld\nProcessor Z80\n\n## Sources\n\n"
            + "\n".join(row.line() for row in rows)
            + "\n\n## Recommended names\n\n### Function names\n\nAt $0002 card_tick senses a card."
              "\n\n### Hot variables\n\nThe sensor reading card_present matters on every tick."
              "\n\n### Read-only data\n\nThe lamp colors are fixed by the display."
            + "\n\n## Behavior\n\n### Entry\n\nThe gate at $0038 closes after two ticks."
              "\n\n## Test interface\n\nThe replay calls card_tick and observes card_present."
              "\n\n## Checks\n\nPush the card fully into the slot. The gate opens."
              "\n\n## Verification\n\nCompare lamp timing with the original on each tick."
              "\n\n## Gotchas\n\nA held card counts only once."
              "\n\n## Limits\n\nThe timeout on a jammed gate remains unknown."
              "\n\n## Trial results\n\nTarget gate.c\nResult Untested\n").encode()


class CleanTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.rom = self.root / "Gate reader.rom"
        self.rom.write_bytes(b"abcdefgh")
        self.path = self.root / "gate.clean"
        self.text = document(clean.fingerprint(self.rom))
        self.path.write_bytes(self.text)

    def test_flat(self):
        rows = clean.parse(self.text)
        clean.verify(rows, self.rom)
        self.rom.write_bytes(b"abcdEfgh")
        with self.assertRaisesRegex(ValueError, "identity mismatch"):
            clean.verify(rows, self.rom)

    def test_banks(self):
        archive = self.root / "test.zip"
        with ZipFile(archive, "w") as z:
            for member in ("second", "sound", "ignored", "first"):
                z.writestr(member, member.encode())
        rows = clean.fingerprint(archive, ["first", "second"], ["sound"], "board.rom")
        self.assertEqual(rows[-1].digest, sha256(b"firstsecond").hexdigest())
        clean.verify(clean.parse(document(rows)), archive)
        image = self.root / "board.rom"
        image.write_bytes(b"firstsecond")
        clean.verify_image(rows, image)
        image.write_bytes(b"secondfirst")
        with self.assertRaisesRegex(ValueError, "identity mismatch"):
            clean.verify_image(rows, image)
        for members in (["first", "first"], ["../entry"], ["missing"], []):
            with self.subTest(members=members), self.assertRaises(ValueError):
                clean.fingerprint(archive, members)
        with self.assertRaises(ValueError):
            clean.verify([rows[0], rows[2], rows[1], *rows[3:]], archive)

    def test_leaks(self):
        examples = ["void tick(void)", "tick()", "if (active) { tick(); }", "score = score + 1",
                    "~~~python", "#include <stdint.h>", "$0100 LD A,4", "LDA $04", "push hl",
                    "00 af 08 04 1e", "IF CARD THEN LIGHT LAMP", "file.asm", "/Users/private/code",
                    "a" * 100, "Invisible\u200dtext", "    inc a", "sudo task"]
        for example in examples:
            with self.subTest(example=example), self.assertRaises(ValueError):
                clean.parse(self.text.replace(b"The gate opens.", example.encode()))

    def test_structure(self):
        for src, dst in [(b"CLEAN 1", b"CLEAN 2"), (b"## Behavior", b"## Instructions"),
                         (b"## Limits", b"## Checks"), (b"Title Gate", b"Title "),
                         (b"Gate reader.rom", b"../dir/boot"), (b" 8 ", b" 0 "),
                         (b"\n", b"\r\n"), (b"## Sources", b"Sources")]:
            with self.subTest(src=src), self.assertRaises(ValueError):
                clean.parse(self.text.replace(src, dst))

    def test_documented_examples(self):
        spec = Path(__file__).resolve().parents[1] / "references/format.md"
        trial, example = [part.split(b"~~~", 1)[0]
                          for part in spec.read_bytes().split(b"~~~text\n")[1:]]
        self.assertEqual(clean.parse(example, require_trial=True)[0].digest,
                         sha256(b"abcdefgh").hexdigest())
        self.assertIn("CC8B_TEST_KEYS", clean.excerpt(example, "Optional test controls"))
        self.assertIn("FIX_ENTRY_COUNT", clean.excerpt(example, "ROM bugs and optional fixes"))
        self.assertIn(sha256(example).hexdigest().encode(), trial)
        measured = example.split(b"## Trial results")[0] + trial
        clean.parse(measured, require_trial=True)
        self.assertIn("11,500", clean.excerpt(measured, "Trial results"))
        self.assertNotIn("gate.c", clean.excerpt(measured, "Limits"))
        for old, new in [(b"Target gate.c", b"Target ../gate.c"),
                         (b"Date 2026-01-01", b"Date 2026-01-01\nModel example-model"),
                         (b"Elapsed seconds 90", b"Elapsed seconds 90\nProvider example"),
                         (b"Result Passed", b"Result Untested"),
                         (b"Date 2026-01-01", b"Date 2026-02-30"),
                         (b"Tested notes SHA-256 ", b"Tested notes SHA-256 z"),
                         (b"11,500", b"12,000"), (b"10,000", b"10,00"),
                         (b"New input 1,000\n", b""), (b"USD 0.12", b"USD -1"),
                         (b"Elapsed seconds 90", b"Elapsed seconds 90\n#include <stdio.h>"),
                         (b"CC8B_TEST_KEYS", b"#ifdef CC8B_TEST_KEYS"),
                         (b"FIX_ENTRY_COUNT", b"#ifdef FIX_ENTRY_COUNT")]:
            with self.subTest(old=old, new=new), self.assertRaises(ValueError):
                clean.parse(measured.replace(old, new))
        partial = measured.replace(b"Result Passed", b"Result Incomplete")
        clean.parse(partial.replace(b"10,000", b"unknown").replace(b"USD 0.12", b"unknown"))

    def test_unmarked_draft_is_readable_but_not_exportable(self):
        draft = self.text.split(b"\n## Trial results")[0]
        clean.parse(draft)
        early = draft[:draft.index(b"## Test interface")] + draft[draft.index(b"## Checks"):]
        clean.parse(early)
        with self.assertRaisesRegex(ValueError, "Trial results"):
            clean.parse(early, require_trial=True)
        self.path.write_bytes(draft)
        export = self.root / "unmarked"
        run = subprocess.run([sys.executable, "-B", clean.__file__, "check", self.path,
                              "--rom", self.rom, "--export", export], capture_output=True)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn(b"Trial results", run.stderr)
        self.assertFalse(export.exists())

    def test_names_in_prose(self):
        clean.parse(self.text)
        self.assertIn("card_tick", clean.excerpt(self.text, "Function names"))
        self.assertIn("card_present", clean.excerpt(self.text, "Hot variables"))
        self.assertIn("lamp colors", clean.excerpt(self.text, "Read-only data"))
        for snippet in (b"card_present", b"uint8_t card_present", b"static unsigned char card_present",
                        b"card_present = 0", b"void card_tick(void)", b"card_tick()", b""):
            with self.subTest(snippet=snippet), self.assertRaises(ValueError):
                clean.parse(self.text.replace(b"The sensor reading card_present matters on every tick.",
                                              snippet))
        with self.assertRaises(ValueError):
            clean.parse(self.text.replace(b"### Hot variables", b"### Constants"))
        with self.assertRaises(ValueError):
            clean.parse(self.text.replace(b"### Read-only data", b""))

    def test_excerpt(self):
        data = self.text.replace(b"## Test interface", b"### Other\n\nThe red lamp lights.\n\n## Test interface")
        clean.parse(data)
        self.assertEqual(clean.excerpt(data, "Entry"),
                         "### Entry\n\nThe gate at $0038 closes after two ticks.\n")
        self.assertIn("### Other", clean.excerpt(data, "Behavior"))
        self.assertNotIn("## Test interface", clean.excerpt(data, "Behavior"))
        self.assertTrue(clean.excerpt(data, "Limits").endswith("unknown.\n"))
        for title in ("Missing", "Entry"):
            with self.assertRaises(ValueError):
                clean.excerpt(data.replace(b"### Other", b"### Entry"), title)

    def test_interface_is_prose(self):
        sentence = b"The replay calls card_tick and observes card_present."
        self.assertIn(sentence.decode(), clean.excerpt(self.text, "Test interface"))
        for snippet in (b"card_tick", b"card_tick, card_present", b"void card_tick(void).",
                        b"The replay calls card_tick().", b"The flag is uint8_t card_present."):
            with self.subTest(snippet=snippet), self.assertRaises(ValueError):
                clean.parse(self.text.replace(sentence, snippet))

    def test_handoff_sections(self):
        for title in (b"Test interface", b"Checks", b"Verification", b"Gotchas"):
            header = b"## " + title + b"\n"
            start = self.text.index(header)
            end = self.text.index(b"\n## ", start + len(header))
            for substitute in (b"", header, header + b"### Heading only\n", header + b"tick();\n"):
                with self.subTest(title=title, substitute=substitute), self.assertRaises(ValueError):
                    clean.parse(self.text[:start] + substitute + self.text[end:])

    def test_export(self):
        export = self.root / "public"
        command = [sys.executable, "-B", clean.__file__, "check", self.path, "--export", export]
        self.assertNotEqual(subprocess.run(command, capture_output=True).returncode, 0)
        self.assertFalse(export.exists())
        command.extend(["--rom", self.rom])
        subprocess.run(command, check=True, capture_output=True)
        self.assertEqual(list(export.iterdir()), [export / self.path.name])
        self.assertEqual((export / self.path.name).read_bytes(), self.text)
        self.assertNotEqual(subprocess.run(command, capture_output=True).returncode, 0)


if __name__ == "__main__":
    unittest.main()
