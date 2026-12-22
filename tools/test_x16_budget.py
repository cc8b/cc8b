"""Boundary and accounting checks for the X16 budget gate."""
import unittest
from check_x16_budget import budget


def inputs(code=32768, bss=2048, data=0, rodata=4096, zp=16):
    sections = {"CODE": (code, 1), "BSS": (bss, 4), "DATA": (data, 1),
                "RODATA": (rodata, 1), "ZEROPAGE": (zp, 1)}
    manifest = {"code_bytes": code, "bss_bytes": bss,
                "initialized_ram_bytes": data, "rodata_bytes": rodata,
                "zero_page_bytes": zp, "zero_page_origin": 0x40}
    return manifest, sections


class X16BudgetTests(unittest.TestCase):
    def test_code_overflows_both_target_and_fixed_ram(self):
        report = budget(*inputs(code=40960))
        self.assertFalse(report["fits_budget"])
        self.assertEqual(report["code_target_gap"], 8192)
        self.assertEqual(report["code_capacity_gap"], 6401)
        self.assertEqual(report["resident_bank_free"], 2048)

    def test_target_boundary_and_single_byte_overflow(self):
        self.assertTrue(budget(*inputs())["fits_budget"])
        self.assertFalse(budget(*inputs(code=32769))["fits_budget"])

    def test_io_page_is_excluded_even_when_target_is_relaxed(self):
        self.assertTrue(budget(*inputs(code=34559), code_target=38655)["fits_budget"])
        self.assertFalse(budget(*inputs(code=34560), code_target=38655)["fits_budget"])

    def test_zero_initialized_storage_still_occupies_ram(self):
        self.assertTrue(budget(*inputs(bss=8192, rodata=0))["fits_budget"])
        self.assertFalse(budget(*inputs(bss=8193, rodata=0))["fits_budget"])

    def test_alignment_padding_can_exhaust_a_bank(self):
        manifest, sections = inputs(bss=1, rodata=8191)
        sections["RODATA"] = (8191, 256)
        report = budget(manifest, sections)
        self.assertFalse(report["fits_budget"])
        self.assertEqual(report["resident_bank_free"], -255)

    def test_kernel_zero_page_is_preserved(self):
        manifest, sections = inputs()
        for origin in (0x21, 0x7f):
            manifest["zero_page_origin"] = origin
            self.assertFalse(budget(manifest, sections)["fits_budget"])

    def test_adapter_window_can_restrict_but_never_extend_user_zero_page(self):
        window = (0x40, 0x55)
        self.assertTrue(budget(*inputs(zp=21), zero_page_window=window)["fits_budget"])
        self.assertFalse(budget(*inputs(zp=22), zero_page_window=window)["fits_budget"])
        manifest, sections = inputs(zp=1)
        manifest["zero_page_origin"] = 0x3f
        self.assertFalse(budget(manifest, sections, zero_page_window=window)["fits_budget"])
        for invalid in [(0x21, 0x55), (0x40, 0x81), (0x55, 0x40), (0x40, 0x40)]:
            with self.subTest(window=invalid), self.assertRaises(ValueError):
                budget(*inputs(), zero_page_window=invalid)

    def test_stale_manifest_and_unaccounted_sections_are_errors(self):
        manifest, sections = inputs()
        manifest["code_bytes"] -= 1
        with self.assertRaises(ValueError):
            budget(manifest, sections)
        manifest, sections = inputs()
        sections["UNCOUNTED"] = (1, 1)
        with self.assertRaises(ValueError):
            budget(manifest, sections)


if __name__ == "__main__":
    unittest.main()
