"""Offline tests for one-shot installation and preservation of existing trees."""

import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import install_x16_emulator as installer
else:
    import install_x16_emulator as installer


class InstallerTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.destination = self.root / "existing project" / "emulator"
        self.rom = self.root / "local.rom"
        self.rom.write_bytes(b"local firmware")

    @staticmethod
    def fake_build(work, with_controls):
        for name in ("source", "fork"):
            (work / name).mkdir()
            (work / name / "LICENSE").write_text(name + " license")
        binary = work / installer.EXE
        binary.write_bytes(b"built with controls" if with_controls else b"base build")
        binary.chmod(0o755)
        return binary

    def test_success_installs_only_runtime_and_records_pins(self):
        with patch.object(installer, "build", self.fake_build), patch.object(installer, "verify") as verify:
            installer.install(self.destination, self.rom)
        verify.assert_called_once()
        self.assertEqual((self.destination / "rom.bin").read_bytes(), self.rom.read_bytes())
        self.assertEqual((self.destination / installer.EXE).read_bytes(), b"built with controls")
        meta = json.loads((self.destination / "versions.json").read_text())
        self.assertEqual(meta["upstream"], installer.UPSTREAM_REV)
        self.assertEqual(meta["controls"], installer.FORK_REV)
        self.assertTrue((self.destination / "LICENSE-mcp").is_file())
        self.assertFalse((self.destination / ".git").exists())
        self.assertEqual(list(self.destination.parent.iterdir()), [self.destination])

    def test_upstream_only(self):
        with patch.object(installer, "build", self.fake_build), patch.object(installer, "verify"):
            installer.install(self.destination, self.rom, False)
        meta = json.loads((self.destination / "versions.json").read_text())
        self.assertIsNone(meta["controls"])
        self.assertFalse((self.destination / "LICENSE-mcp").exists())

    def test_existing_checkout_is_untouched_without_downloading(self):
        self.destination.mkdir(parents=True)
        marker = self.destination / ".git"
        marker.write_text("local state")
        with patch.object(installer, "firmware") as firmware:
            with self.assertRaises(FileExistsError):
                installer.install(self.destination)
            (self.destination / installer.EXE).write_bytes(b"local executable")
            (self.destination / "rom.bin").write_bytes(b"local firmware")
            installer.install(self.destination)
            firmware.assert_not_called()
        self.assertEqual(marker.read_text(), "local state")
        self.assertEqual((self.destination / installer.EXE).read_bytes(), b"local executable")

    def test_verification_failure_leaves_no_partial_install(self):
        with patch.object(installer, "build", self.fake_build), \
                patch.object(installer, "verify", side_effect=RuntimeError("failed")):
            with self.assertRaisesRegex(RuntimeError, "failed"):
                installer.install(self.destination, self.rom)
        self.assertFalse(os.path.lexists(self.destination))
        self.assertEqual(list(self.destination.parent.iterdir()), [])

    def test_bad_archive_rejected_before_build(self):
        with patch.object(installer.urllib.request, "urlopen") as fetch, \
                patch.object(installer, "build") as build:
            fetch.return_value.__enter__.return_value.read.return_value = b"unexpected payload"
            with self.assertRaisesRegex(ValueError, "checksum"):
                installer.install(self.destination)
            build.assert_not_called()
        self.assertFalse(self.destination.exists())


if __name__ == "__main__":
    unittest.main()
