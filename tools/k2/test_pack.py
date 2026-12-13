"""Verify the PGZ loader contract using tiny stand-alone compiler outputs."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from pack import pack, segment

ROOT = Path(__file__).resolve().parents[2]
CC8B = ROOT / "compiler/target/release/cc8b"
EMULATOR = os.environ.get("K2EMU", ROOT / "emulators/wildbitsk2-emu/target/release/k2emu")


class Package(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.binary = Path(directory.name) / "entry.bin"
        self.binary.write_bytes(b"\x60")
        self.binary.with_suffix(".data.bin").write_bytes(b"")
        self.layout = {
            "target": "w65c816",
            "exports": {"start": {"entry": 512}},
            "ram_initializer": "entry.data.bin",
            "ram_origin": 512, "ram_bytes": 0, "initialized_ram_bytes": 0,
            "rom_origin": 512, "rom_bytes": 1, "code_bytes": 1,
        }

    def package(self):
        self.binary.with_suffix(".json").write_text(json.dumps(self.layout))
        return pack(self.binary, "start")

    def test_native_boot(self):
        # Execute CLC + XCE before the near JSR. STP terminates a returning program.
        self.assertEqual(self.package().read_bytes(),
                         b"Z" + segment(512, b"\x60\x18\xfb\x20\x00\x02\xdb") + segment(513))

    def test_reject_bad_layout(self):
        for key, bad in [
            ("target", "z80"), ("code_bytes", 0), ("rom_bytes", 2),
            ("initialized_ram_bytes", 1), ("ram_bytes", 1),
            ("exports", {"start": {"entry": 512, "start__arg0": 64}}),
            ("exports", {"start": {"entry": 513}}),
        ]:
            old = self.layout[key]
            self.layout[key] = bad
            with self.subTest(key=key), self.assertRaises(ValueError):
                self.package()
            self.layout[key] = old
        self.layout.update(rom_origin=0xbffa, exports={"start": {"entry": 0xbffa}})
        with self.assertRaisesRegex(ValueError, "I/O"):
            self.package()

    def test_initialized_data_zeroed_bss_and_return(self):
        source = self.binary.with_suffix(".c")
        source.write_text("""
#include <stdint.h>
volatile uint8_t initial = 75;
volatile uint8_t zero;
void start(void) {
    *(volatile uint8_t *)1u = 2u;
    *(volatile uint8_t *)0xc000u = initial + zero;
    *(volatile uint8_t *)0xc001u = 50u;
}
""")
        for cpu in ("6502", "65816"):
            subprocess.run([CC8B, "--target", cpu, "--whole-program", "--link",
                            "--entry", "start", source, "-o", self.binary], check=True)
            self.assertEqual(len(self.binary.with_suffix(".data.bin").read_bytes()), 1)
            image = pack(self.binary, "start")
            subprocess.run([EMULATOR, image, "--frames", "2", "--expect", "K2"],
                           check=True, timeout=10)


if __name__ == "__main__":
    unittest.main()
