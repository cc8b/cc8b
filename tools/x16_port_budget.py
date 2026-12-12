#!/usr/bin/env python3
"""Check X16 fixed RAM, one resident bank, PRG loading, tick time and VRAM."""

import argparse
from fractions import Fraction
import json
from pathlib import Path


VERA_REGIONS = {
    "psg": (0x1f9c0, 0x1fa00),
    "palette": (0x1fa00, 0x1fc00),
    "attributes": (0x1fc00, 0x20000),
}
LAYOUT_KEYS = {"fixed_bytes", "core_code_bytes", "adapter_bytes",
               "native_program_bytes", "load_bytes", "load_end_exclusive"}


def count(text):
    value = int(text, 0)
    if value < 0:
        raise argparse.ArgumentTypeError("expected a nonnegative integer")
    return value


def rate(text):
    try:
        value = Fraction(text)
    except (ValueError, ZeroDivisionError):
        value = 0
    if value <= 0:
        raise argparse.ArgumentTypeError("expected positive Hz, e.g. 60, 59.94 or 60000/1001")
    return value


def region(text):
    try:
        name, start, size = text.split(":")
        start, size = count(start), count(size)
        if name.strip() and size:
            return {"name": name, "start": start, "end_exclusive": start + size}
    except ValueError:
        pass
    raise argparse.ArgumentTypeError("expected NAME:START:LENGTH with a positive length")


def read_sizes(args):
    paths = [args.manifest] if args.manifest else []
    if args.build:
        paths = sorted(path for path in args.build.glob("*.json") if path.is_file())
    data = {}
    for path in paths:
        document = json.loads(path.read_text(encoding="utf-8"))
        # Build folders can also contain asset indexes or test reports. Match
        # manifests by their layout fields, independently of the project name.
        if args.build and (not isinstance(document, dict) or LAYOUT_KEYS.isdisjoint(document)):
            continue
        if not isinstance(document, dict):
            raise ValueError(f"{path} must contain a JSON object")
        for key, value in document.items():
            if key.endswith(("_bytes", "_origin", "_end_exclusive")):
                if type(value) is not int or value < 0:
                    raise ValueError(f"invalid {key} in {path}")
                if key in data and data[key] != value:
                    raise ValueError(f"conflicting {key} in {path}")
                data[key] = value
    if args.build and not data:
        raise ValueError(f"no X16 layout or load manifest in {args.build}")
    return data


def budget(args):
    data = read_sizes(args)
    issues = []
    fixed, bank = (args.fixed_start, args.fixed_end), (args.bank_start, args.bank_end)
    for start, end in (fixed, bank):
        if not 0 <= start < end <= 0x10000:
            raise ValueError("RAM windows need increasing 16-bit boundaries")
    if max(fixed[0], bank[0]) < min(fixed[1], bank[1]):
        issues.append("fixed and banked RAM windows overlap")

    def check(name, capacity, used, minimum=0):
        measured = used if used is not None else minimum
        excess = measured - capacity
        if excess > 0:
            suffix = "" if excess == 1 else "s"
            if name == "tick":
                issues.append(f"Peak exceeds the tick budget by {excess} cycle{suffix}. "
                              "Some updates may run late.")
            else:
                issues.append(f"{name} needs {excess} more byte{suffix}")
        return {"capacity": capacity, "used": used, "minimum_used": measured,
                "remaining": None if used is None else capacity - used}

    def room(name, window, origin):
        if origin < window[0] or origin >= window[1]:
            issues.append(f"{name} starts outside its RAM window")
        return max(0, window[1] - origin)

    def size(option, key):
        return data.get(key) if option is None else option

    # The single-file loader and the unpacked program occupy fixed RAM at
    # different times. Their sizes must be checked independently.
    code = size(args.code, "core_code_bytes" if "core_code_bytes" in data else "code_bytes")
    adapter = size(args.adapter, "adapter_bytes")
    resident = data.get("fixed_bytes", data.get("native_program_bytes"))
    if args.code is not None or args.adapter is not None:
        resident = None
    elif data.get("native_program_bytes", resident) != resident:
        issues.append("manifest native program sizes disagree")
    fixed_minimum = (code or 0) + (adapter or 0)
    if resident is not None and resident < fixed_minimum:
        issues.append("Fixed RAM total is smaller than its known components")
        resident = None
    if code is not None and adapter is not None:
        if resident is not None and resident != fixed_minimum:
            issues.append("fixed_bytes disagrees with code plus adapter")
        resident = fixed_minimum
    fixed_room = room("program", fixed, data.get("fixed_origin", fixed[0]))

    bss, rodata = size(args.bss, "bss_bytes"), size(args.rodata, "rodata_bytes")
    bss_start = data.get("bss_origin", bank[0])
    bank_room = room("BSS", bank, bss_start)
    bank_minimum = (bss or 0) + (rodata or 0)
    start = data.get("rodata_origin")
    if bss is not None and (args.bss is not None or start is None):
        # Default to four-byte alignment for resident constants.
        start = (bss_start + bss + 3) & ~3
    if rodata and start is not None:
        if start < bss_start + (bss or 0):
            issues.append("RODATA overlaps BSS or precedes the bank layout")
        else:
            # Even without a BSS size, the last constant must fit in this bank.
            bank_minimum = start + rodata - bss_start
    bank_used = bank_minimum if bss is not None and rodata is not None else None

    prg = size(args.prg, "file_bytes")
    load = data.get("load_bytes")
    if prg is not None:
        if prg < 3:
            raise ValueError("PRG size must include a two-byte address and a payload")
        if args.prg is None and load is not None and prg != load + 2:
            issues.append("PRG file and load sizes disagree")
        load = prg - 2
    address = data.get("load_origin", fixed[0])
    if args.prg is None and "load_end_exclusive" in data:
        end = data["load_end_exclusive"]
        if end <= address:
            issues.append("PRG load range is empty or reversed")
        elif load is not None and end != address + load:
            issues.append("PRG load range disagrees with its size")
        elif "load_origin" in data:
            load = end - address
        elif end > fixed[1]:
            issues.append("PRG load ends outside fixed RAM")
    load_room = room("PRG", fixed, address)

    vram = sorted(args.vram, key=lambda r: (r["start"], r["name"]))
    for i, item in enumerate(vram):
        name, end = item["name"], item["end_exclusive"]
        special = VERA_REGIONS.get(name.lower())
        if end > 0x20000:
            issues.append(f"VRAM {name} exceeds 128 KiB")
        elif special:
            start, limit = special
            if item["start"] < start or end > limit:
                issues.append(f"VRAM {name} must stay within ${start:05x}..${limit - 1:05x}")
        elif end > VERA_REGIONS["psg"][0]:
            issues.append(f"VRAM {name} crosses into VERA's reserved area at $1f9c0")
        for previous in vram[:i]:
            if previous["end_exclusive"] > item["start"]:
                issues.append(f"VRAM {previous['name']} overlaps {item['name']}")

    if not args.cpu_hz:
        raise ValueError("CPU frequency must be positive")
    checks = {
        "fixed": check("Fixed RAM", fixed_room, resident, fixed_minimum),
        "bank": check("Resident bank", bank_room, bank_used, bank_minimum),
        "prg": check("PRG load", load_room, load),
        "tick": check("tick", args.cpu_hz // args.tick_rate, args.peak_cycles),
    }
    complete = bool(vram) and all(row["used"] is not None for row in checks.values())
    status = "within_supplied_limits" if complete else "incomplete"
    return {"status": "over_budget" if issues else status,
            "cpu_hz": args.cpu_hz, "tick_rate": str(args.tick_rate), "checks": checks,
            "sizes": {"code": code, "adapter": adapter, "bss": bss, "rodata": rodata},
            "vram": vram or None, "issues": issues}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--build", type=Path, help="directory with X16 layout and/or load JSON manifests")
    source.add_argument("--manifest", type=Path, help="one layout JSON file")
    parser.add_argument("--cpu-hz", type=count, default=8_000_000, help="default 8000000")
    parser.add_argument("--tick-rate", type=rate, default=Fraction(60),
                        help="target Hz as fraction or decimal, default 60")
    parser.add_argument("--peak-cycles", type=count, help="maximum cycles per tick")
    for key in ("code", "adapter", "bss", "rodata"):
        parser.add_argument("--" + key, type=count, help=f"{key} bytes, overriding manifest")
    parser.add_argument("--prg", type=count, help="PRG file bytes including the two-byte address")
    for key, default in (("fixed-start", 0x0801), ("fixed-end", 0x9f00),
                         ("bank-start", 0xa000), ("bank-end", 0xc000)):
        parser.add_argument("--" + key, type=count, default=default,
                            help=f"default {default:#06x}, end addresses are exclusive")
    parser.add_argument("--vram", type=region, action="append", default=[], metavar="NAME:START:LENGTH",
                        help="repeat for VRAM regions, reserving the names psg, palette and attributes")
    parser.add_argument("--json", action="store_true", help="emit machine-readable output")
    args = parser.parse_args(argv)
    try:
        report = budget(args)
    except (ValueError, OSError) as exc:
        parser.error(str(exc))
    if args.json:
        print(json.dumps(report, sort_keys=True, indent=2))
    else:
        status = report["status"].replace("_", " ")
        print(f"X16 checks {status} at {args.cpu_hz:,} Hz, {args.tick_rate} ticks/s")
        labels = {"fixed": "Fixed RAM", "bank": "Bank RAM", "prg": "PRG load", "tick": "Peak tick"}
        for name, row in report["checks"].items():
            used = "unmeasured" if row["used"] is None else f"{row['used']:,}"
            unit = "cycles" if name == "tick" else "bytes"
            free = row["remaining"]
            margin = "" if free is None or free < 0 else f", {free:,} left"
            if free is None and row["minimum_used"]:
                margin = f", at least {row['minimum_used']:,} used"
            print(f"  {labels[name]:<10} {used} / {row['capacity']:,} {unit}{margin}")
        print(f"  VRAM       {len(args.vram)} supplied regions" if args.vram else "  VRAM       unmeasured")
        missing = []
        for key, section in (("code", "fixed"), ("adapter", "fixed"), ("bss", "bank"), ("rodata", "bank")):
            if report["sizes"][key] is None and report["checks"][section]["used"] is None:
                missing.append("--" + key)
        if missing:
            print("  To measure RAM totals, supply " + ", ".join(missing) + ".")
        if args.peak_cycles is None:
            print("  Measure the busiest full tick including video, audio and interrupts.")
        for issue in report["issues"]:
            print(f"  ! {issue}")
    return int(bool(report["issues"]))


if __name__ == "__main__":
    raise SystemExit(main())
