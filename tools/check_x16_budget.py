#!/usr/bin/env python3
"""Check a native core against the planned X16 resident-memory budget.

This is an allocation gate, not a PRG builder or proof that the flat test image
runs on an X16. See docs/x16/README.md for the fixed bank and adapter reserve.
The JSON manifest must agree with the section sizes and alignments in the
assembled object.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import subprocess

FIXED_START = 0x0801
FIXED_END = 0x9F00
BANK_START = 0xA000
BANK_END = 0xC000
USER_ZP_START = 0x22
USER_ZP_END = 0x80


def aligned(value: int, alignment: int) -> int:
    return (value + alignment - 1) & -alignment


def object_sections(path: Path) -> dict[str, tuple[int, int]]:
    output = subprocess.run(
        ["od65", "--dump-segments", str(path)],
        check=True, text=True, capture_output=True,
    ).stdout
    sections: dict[str, list[int]] = {}
    name = None
    for raw in output.splitlines():
        line = raw.strip()
        if line.startswith("Name:"):
            name = line.partition(":")[2].strip().strip('"')
        elif name is not None and line.startswith("Size:"):
            sections[name] = [int(line.partition(":")[2]), 1]
        elif name in sections and line.startswith("Alignment:"):
            sections[name][1] = int(line.partition(":")[2])
    return {name: (size, alignment) for name, (size, alignment) in sections.items()}


def budget(manifest: dict, sections: dict[str, tuple[int, int]],
           adapter_reserve: int = 4096, code_target: int = 32768,
           zero_page_window: tuple[int, int] = (USER_ZP_START, USER_ZP_END)) -> dict:
    if not 0 <= adapter_reserve < FIXED_END - FIXED_START:
        raise ValueError("adapter reserve is outside fixed user RAM")
    if not 0 < code_target <= FIXED_END - FIXED_START:
        raise ValueError("code target is outside fixed user RAM")
    zp_low, zp_high = zero_page_window
    if not USER_ZP_START <= zp_low < zp_high <= USER_ZP_END:
        raise ValueError("compiler window is outside X16 user zero page")
    keys = {"CODE": "code_bytes", "RODATA": "rodata_bytes",
            "DATA": "initialized_ram_bytes", "BSS": "bss_bytes",
            "ZEROPAGE": "zero_page_bytes"}
    for name, key in keys.items():
        size, alignment = sections.get(name, (0, 1))
        if type(size) is not int or size < 0 or size > 65536:
            raise ValueError(f"invalid {name} size")
        if alignment < 1 or alignment > 65536 or alignment & (alignment - 1):
            raise ValueError(f"invalid {name} alignment")
        if type(manifest.get(key)) is not int or manifest[key] != size:
            raise ValueError(f"object and manifest disagree on {name}")
    for name, (size, _) in sections.items():
        if name not in keys and size:
            raise ValueError(f"unaccounted section {name}")

    code_start = aligned(FIXED_START + adapter_reserve, sections["CODE"][1])
    code_capacity = max(0, FIXED_END - code_start)
    code_bytes = manifest["code_bytes"]
    bank_cursor = BANK_START
    bank_layout = []
    for name in ("BSS", "DATA", "RODATA"):
        size, alignment = sections.get(name, (0, 1))
        if size:
            bank_cursor = aligned(bank_cursor, alignment)
            bank_layout.append({"segment": name, "start": bank_cursor,
                                "end_exclusive": bank_cursor + size, "bytes": size})
            bank_cursor += size
    zp_start = manifest.get("zero_page_origin")
    if type(zp_start) is not int or not 0 <= zp_start < 256:
        raise ValueError("invalid zero-page origin")
    zp_end = zp_start + manifest["zero_page_bytes"]
    issues = []
    if code_bytes > code_capacity:
        issues.append(f"CODE exceeds fixed RAM after adapter reserve by {code_bytes - code_capacity:,} bytes")
    if code_bytes > code_target:
        issues.append(f"CODE exceeds project target by {code_bytes - code_target:,} bytes")
    if bank_cursor > BANK_END:
        issues.append(f"resident data exceeds one RAM bank by {bank_cursor - BANK_END:,} bytes")
    if zp_start < zp_low or zp_end > zp_high:
        issues.append("compiler scratch overlaps reserved X16 zero page")
    return {
        "fits_budget": not issues,
        "profile": "X16 fixed code; resident BSS/DATA/RODATA in RAM bank 1",
        "code_bytes": code_bytes, "code_target": code_target,
        "code_target_gap": max(0, code_bytes - code_target),
        "fixed_start": FIXED_START, "fixed_end_exclusive": FIXED_END,
        "adapter_reserve_bytes": adapter_reserve,
        "code_start_after_reserve": code_start, "code_capacity": code_capacity,
        "code_capacity_gap": max(0, code_bytes - code_capacity),
        "resident_bank": 1, "resident_layout": bank_layout,
        "resident_bytes_including_padding": bank_cursor - BANK_START,
        "resident_bank_free": BANK_END - bank_cursor,
        "zero_page_start": zp_start, "zero_page_end_exclusive": zp_end,
        "zero_page_window_start": zp_low, "zero_page_window_end_exclusive": zp_high,
        "issues": issues,
        "scope": "Budget only. Requires an X16 linker/startup/adapter and bank-restore contract; the flat test binary is not an X16 executable.",
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--adapter-reserve", type=lambda x: int(x, 0), default=4096)
    parser.add_argument("--code-target", type=lambda x: int(x, 0), default=32768)
    parser.add_argument("--zero-page-window", type=lambda x: int(x, 0), nargs=2,
                        metavar=("START", "END"), default=(USER_ZP_START, USER_ZP_END),
                        help="limit compiler storage to [START, END) within user zero page")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    try:
        report = budget(json.loads(args.manifest.read_text()),
                        object_sections(args.manifest.with_suffix(".o")),
                        args.adapter_reserve, args.code_target, tuple(args.zero_page_window))
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        parser.exit(2, f"Cannot check X16 budget: {error}\n")
    report["manifest"] = str(args.manifest)
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, indent=2) + "\n")
    print(f"X16 budget: {'PASS' if report['fits_budget'] else 'OVER BUDGET'}")
    print(f"CODE {report['code_bytes']:,}; target {report['code_target']:,}; "
          f"fixed capacity after adapter reserve {report['code_capacity']:,}")
    print(f"Resident bank 1: {report['resident_bytes_including_padding']:,} / 8,192 bytes; "
          f"compiler zero page ${report['zero_page_start']:02x}..${report['zero_page_end_exclusive'] - 1:02x}")
    for issue in report["issues"]:
        print(f"  {issue}")
    print(report["scope"])
    return 0 if report["fits_budget"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
