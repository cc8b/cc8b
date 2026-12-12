"""CLI regression checks for the standalone X16 port budget tool."""

from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import tempfile
import unittest

if __package__:
    from .x16_port_budget import main
else:
    from x16_port_budget import main


class BudgetTests(unittest.TestCase):
    def run_cli(self, *args, expected=0):
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            try:
                status = main([str(arg) for arg in args])
            except SystemExit as exc:
                status = exc.code
        self.assertEqual(status, expected, err.getvalue() + out.getvalue())
        return out.getvalue()

    def report(self, *args, expected=0):
        return json.loads(self.run_cli("--json", *args, expected=expected))

    def test_unknown_measurements_are_never_silently_zero(self):
        report = self.report()
        self.assertEqual(report["status"], "incomplete")
        self.assertIsNone(report["vram"])
        for row in report["checks"].values():
            self.assertIsNone(row["used"])
            self.assertIsNone(row["remaining"])
        text = self.run_cli()
        self.assertIn("unmeasured", text)
        self.assertIn("interrupts", text)

    def test_exact_timing_uses_whole_cycles_and_allows_equality(self):
        self.assertEqual(self.report("--peak-cycles", 133333)["checks"]["tick"]["remaining"], 0)
        self.assertIn("late", self.run_cli("--peak-cycles", 133334, expected=1))
        for rate in ("59.94", "2997/50"):
            row = self.report("--cpu-hz", 1000000, "--tick-rate", rate,
                              "--peak-cycles", 16684, expected=1)["checks"]["tick"]
            self.assertEqual(row["capacity"], 16683)
            self.assertEqual(row["remaining"], -1)

    def test_complete_example_and_prg_header(self):
        args = ("--code", 38000, "--adapter", 655, "--bss", 2800, "--rodata", 5392,
                "--prg", 38657, "--peak-cycles", 133333, "--vram", "pixels:0:0x1f9c0")
        report = self.report(*args)
        self.assertEqual(report["status"], "within_supplied_limits")
        for check in report["checks"].values():
            self.assertEqual(check["remaining"], 0)
        self.assertEqual(self.report("--prg", 38658, expected=1)["checks"]["prg"]["remaining"], -1)

    def test_partial_sizes_can_still_prove_overflow(self):
        for arg, amount in (("--code", 38656), ("--adapter", 38656),
                            ("--bss", 8193), ("--rodata", 8193)):
            with self.subTest(arg=arg):
                report = self.report(arg, amount, expected=1)
                self.assertEqual(len(report["issues"]), 1)
                self.assertEqual(report["status"], "over_budget")
        self.assertIsNone(self.report("--code", 1)["checks"]["fixed"]["used"])
        self.assertIn("at least 1,230 used", self.run_cli("--code", 1230))

    def partial(self, manifest, expected=1):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "partial.json"
            path.write_text(json.dumps(manifest))
            return self.report("--manifest", path, "--peak-cycles", 1,
                               "--vram", "pixel:0:1", expected=expected)

    def test_resident_total_cannot_hide_a_larger_known_component(self):
        report = self.partial({"fixed_bytes": 1, "core_code_bytes": 50000,
                               "bss_bytes": 1, "rodata_bytes": 1, "file_bytes": 4})
        self.assertEqual(report["status"], "over_budget")
        self.assertEqual(report["checks"]["fixed"]["minimum_used"], 50000)
        self.assertIsNone(report["checks"]["fixed"]["remaining"])
        self.assertIn("smaller", self.partial({"native_program_bytes": 1,
                                              "adapter_bytes": 2})["issues"][0])
        valid = self.partial({"fixed_bytes": 1, "core_code_bytes": 1}, expected=0)
        self.assertEqual(valid["checks"]["fixed"]["used"], 1)

    def test_known_constant_extent_is_checked_even_without_bss_size(self):
        report = self.partial({"rodata_origin": 49151, "rodata_bytes": 2})
        self.assertEqual(report["checks"]["bank"]["minimum_used"], 8193)
        self.assertIn("1 more byte", report["issues"][0])
        self.partial({"rodata_origin": 0x9fff, "rodata_bytes": 1})
        exact = self.partial({"rodata_origin": 0xbfff, "rodata_bytes": 1}, expected=0)
        self.assertEqual(exact["checks"]["bank"]["minimum_used"], 8192)
        self.assertIsNone(exact["checks"]["bank"]["used"])

    def test_load_boundaries_determine_the_payload_without_file_size(self):
        report = self.partial({"load_origin": 2049, "load_end_exclusive": 49152})
        self.assertEqual(report["checks"]["prg"]["used"], 49152 - 2049)
        self.assertEqual(report["checks"]["prg"]["remaining"], -8448)
        valid = self.partial({"load_origin": 0x9000, "load_end_exclusive": 0x9f00}, expected=0)
        self.assertEqual(valid["checks"]["prg"]["remaining"], 0)
        self.partial({"load_origin": 2049, "load_end_exclusive": 2048})
        self.partial({"load_end_exclusive": 0x9f01})

    def test_resident_alignment_and_custom_windows(self):
        report = self.report("--fixed-start", "0x800", "--fixed-end", "0x810",
                             "--bank-start", "0xa000", "--bank-end", "0xa008",
                             "--code", 15, "--adapter", 1, "--bss", 1, "--rodata", 5,
                             "--prg", 19, expected=1)
        self.assertEqual(report["checks"]["fixed"]["remaining"], 0)
        self.assertEqual(report["checks"]["bank"]["remaining"], -1)
        self.assertEqual(report["checks"]["prg"]["remaining"], -1)
        self.assertEqual(len(report["issues"]), 2)
        self.assertIn("overlap", self.run_cli("--fixed-end", "0xa100", expected=1))

    def test_vram_edges_and_deterministic_order(self):
        a, b = "palette:0x1fa00:512", "attributes:0x1fc00:1024"
        left = self.run_cli("--json", "--vram", a, "--vram", b)
        right = self.run_cli("--json", "--vram", b, "--vram", a)
        self.assertEqual(left, right)
        report = self.report("--vram", "last:0x1ffff:2", "--vram", b, "--vram", a, expected=1)
        self.assertEqual(len(report["issues"]), 2)
        self.assertIn("attributes overlaps last", " ".join(report["issues"]))

    def test_vera_reserved_tail_and_named_subranges(self):
        self.report("--vram", "images:0:0x1f9c0", "--vram", "PSG:0x1f9c0:64",
                    "--vram", "palette:0x1fa00:512", "--vram", "attributes:0x1fc00:1024")
        for region in ("images:0:0x1f9c1", "sprites:0x1fc00:1", "psg:0x1f9bf:1",
                       "psg:0x1f9c0:65", "palette:0x1f9ff:1", "palette:0x1fa00:513",
                       "attributes:0x1fbff:1", "attributes:0x1fc00:1025"):
            with self.subTest(region=region):
                result = self.report("--vram", region, expected=1)
                self.assertIn("VRAM", result["issues"][0])

    def test_build_and_standalone_manifest_with_explicit_overrides(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            core = root / "layout.json"
            package = root / "loader.json"
            # Other reports in the same directory may also list file sizes.
            (root / "assets.json").write_text('{"file_bytes": 65536}')
            (root / "events.json").write_text('[]')
            self.run_cli("--build", root, expected=2)
            core.write_text(json.dumps({
                "fixed_origin": 2049, "fixed_bytes": 26624, "core_code_bytes": 24576,
                "adapter_bytes": 2048, "bss_origin": 40960, "bss_bytes": 2048,
                "rodata_origin": 43008, "rodata_bytes": 4096,
            }))
            self.assertIsNone(self.report("--build", root)["checks"]["prg"]["used"])
            package.write_text(json.dumps({
                "load_origin": 2049, "load_end_exclusive": 32769, "load_bytes": 30720,
                "file_bytes": 30722, "native_program_bytes": 26624,
            }))
            checks = self.report("--build", root)["checks"]
            self.assertEqual(checks["fixed"]["remaining"], 12031)
            self.assertEqual(checks["bank"]["remaining"], 2048)
            self.assertEqual(checks["prg"]["remaining"], 7935)
            self.assertEqual(self.report("--manifest", package)["checks"]["prg"], checks["prg"])
            altered = self.report("--build", root, "--code", 24577, "--prg", 30723)["checks"]
            self.assertEqual(altered["fixed"]["remaining"], 12030)
            self.assertEqual(altered["prg"]["remaining"], 7934)
            package.write_text('{"native_program_bytes": 26623, "load_bytes": 1, "file_bytes": 4}')
            self.assertEqual(len(self.report("--build", root, expected=1)["issues"]), 2)
            package.write_text('{"fixed_bytes": 40000}')
            self.run_cli("--build", root, expected=2)

    def test_malformed_inputs_return_usage_errors(self):
        for args in (("--cpu-hz", 0), ("--tick-rate", "1/0"), ("--tick-rate", -1),
                     ("--code", -5), ("--prg", 2), ("--vram", "x:0:0"),
                     ("--vram", "x:abc"), ("--fixed-end", 512), ("--bank-end", 65537)):
            with self.subTest(args=args):
                self.run_cli(*args, expected=2)
        with tempfile.TemporaryDirectory() as directory:
            self.run_cli("--build", directory, expected=2)
            path = Path(directory) / "other.json"
            for payload in ("[]", "bad json", '{"code_bytes": true}'):
                path.write_text(payload)
                self.run_cli("--manifest", path, expected=2)


if __name__ == "__main__":
    unittest.main()
