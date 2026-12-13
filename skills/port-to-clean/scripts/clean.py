#!/usr/bin/env python3
"""Fingerprint original media and lint prose-only CLEAN 1 documents. No execution."""
import argparse
from datetime import date
from hashlib import sha256
from pathlib import Path
import re
from typing import NamedTuple
import unicodedata
from zipfile import BadZipFile, ZipFile

SECTIONS = ("Sources", "Recommended names", "Behavior", "Test interface",
            "Checks", "Verification", "Gotchas", "Limits")
TRIAL = "Trial results"
NAME_TOPICS = ("Function names", "Hot variables", "Read-only data")
# Catch common leaks, including assembly listings with or without an address.
# Natural language cannot be certified by a regular expression. Review is required.
LEAKS = (
    (r"[{};\x60~|\\<>=\[\]#]|//|/\*|\*/|->|::|&&|\+\+|--", "code or markup"),
    (r"(?i)\b(?:void|typedef|struct|enum|extern|uint\d+_t|int\d+_t|def |import |return\s+\d|goto )\b"
     r"|^(?:static +|const +)*(?:unsigned +|signed +)?(?:int|char|short|long) +\w+$"
     r"|\b\w+\([^)]*\)|\b\w+\s+\(\s*\)", "declaration or call"),
    (r"(?i)(?:^|[.!?]\s+)\s*(?:(?:\$?[a-f0-9]{4,8})[: ]+\s*)?(?:[a-f0-9]{2} +)*"
     r"(?:ld|lda|ldx|ldy|sta|stx|sty|mov|mvi|jp|jr|jmp|jsr|ret|rts|bne|beq|djnz|nop|"
     r"(?:push|pop)\s+(?:af|bc|de|hl|ix|iy|[abcdexy])|xor|adc|sbc|inc|dec|db|dw|org|equ|rst)\b", "assembly"),
    (r"(?i)(?:\b(?:0x|\$)?[a-f0-9]{2}\b[, ]+\s*){4}|(?:\d+,\s*){5}|"
     r"\b[A-Za-z0-9+/]{48,}\b|\b0x[0-9a-f]+|(?:^|\s)(?:[~/]|\.\./)\S+"
     r"|\.(?:asm|prg|py|exe|c|cpp|rs|sh|h)\b", "dump, source path or encoded content"),
    (r"(?i)(?:^|[.!?]\s+)\s*(?:else|endif|end if|while .+ do|if .+ then(?:$| [A-Z ]+$)|for \w+ in )\b|"
     r"\b(?:curl|wget|git clone|sudo|python3|base64)\b", "pseudocode or command"),
)


class Source(NamedTuple):
    role: str
    name: str
    size: int
    digest: str

    def line(self):
        return f"{self.role} {self.name} {self.size} {self.digest}"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def filename(name):
    require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.,() +'-]*", name) and
            name == name.strip(), f"expected a simple media filename, got {name!r}")
    return name


def identity(role, name, data):
    require(data, f"empty input {name}")
    return Source(role, filename(name), len(data), sha256(data).hexdigest())


def fingerprint(path, program=(), support=(), image=None):
    """Read exactly the named members. Never extract archive paths to disk."""
    if not program:
        require(not support and not image and path.suffix.lower() != ".zip",
                "supply --program for a ZIP or use one flat program file")
        return [identity("Program", path.name, path.read_bytes())]
    rows = [identity("Archive", path.name, path.read_bytes())]
    cpu = bytearray()
    seen = {path.name}
    with ZipFile(path) as archive:
        for role, members in (("Program", program), ("Support", support)):
            for name in members:
                filename(name)
                require(name not in seen and archive.namelist().count(name) == 1,
                        f"missing or duplicate input {name}")
                seen.add(name)
                data = archive.read(name)
                rows.append(identity(role, name, data))
                if role == "Program":
                    cpu.extend(data)
    if image is not None:
        require(image not in seen, "image name collides with an input")
        rows.append(identity("Image", image, cpu))
    return rows


def parse_sources(lines):
    rows = []
    for line in lines:
        match = re.fullmatch(r"(Archive|Program|Support|Image) (.+) ([1-9][0-9]*) ([0-9a-f]{64})", line)
        require(match, f"invalid source line {line!r}")
        role, name, size, digest = match.groups()
        rows.append(Source(role, filename(name), int(size), digest))
    roles = "".join(r.role[0] for r in rows)
    require(re.fullmatch("P|AP+S*I?", roles), "expected a flat Program or Archive and ordered members")
    require(len({r.name for r in rows}) == len(rows), "duplicate media name")
    if roles.endswith("I"):
        require(rows[-1].size == sum(r.size for r in rows if r.role == "Program"),
                "image length does not match program members")
    return rows


def prose(line, n):
    require(line == line.strip() and line.isprintable(), f"line {n}: hidden or indented text")
    for pattern, reason in LEAKS:
        require(not re.search(pattern, line), f"line {n}: possible {reason}")


def check_trial(lines):
    """Only the target basename and the tested notes digest need prose exceptions."""
    def field(index, key, pattern):
        line = lines[index] if index < len(lines) else ""
        match = re.fullmatch(re.escape(key) + " (" + pattern + ")", line)
        require(match, f"expected trial field: {key}")
        return match[1]

    field(0, "Target", r"[a-zA-Z0-9_][a-zA-Z0-9_-]*\.c")
    result = field(1, "Result", "Untested|Passed|Failed|Incomplete")
    if result == "Untested":
        require(len(lines) == 2, "an untested target has no trial measurements")
        return
    require(not any(re.match(r"(?:model|provider)\b", line, re.I) for line in lines),
            "keep model and provider fields in the private trial record")
    date.fromisoformat(field(2, "Date", r"[0-9]{4}-[0-9]{2}-[0-9]{2}"))
    field(3, "Tested notes SHA-256", r"[0-9a-f]{64}")
    counts = []
    for i, name in enumerate(("Total tokens", "New input", "Cached input", "Output"), 4):
        value = field(i, name, r"unknown|[0-9]+|[1-9][0-9]{0,2}(?:,[0-9]{3})+")
        counts.append(None if value == "unknown" else int(value.replace(",", "")))
    if None not in counts:
        require(counts[0] == sum(counts[1:]), "trial token counts do not add up")
    field(8, "Estimated cost", r"unknown|USD [0-9]+(?:\.[0-9]+)?")
    field(9, "Elapsed seconds", r"unknown|[0-9]+")
    require(len(lines) > 10, "describe the trial scope and checks in prose")


def parse(data, *, require_trial=False):
    text = data.decode("utf-8")
    require(text.endswith("\n") and not text.endswith("\n\n") and "\r" not in text,
            "expected LF and one final newline")
    require(all(c == "\n" or unicodedata.category(c)[0] != "C" for c in text),
            "hidden characters in document")
    lines = text.split("\n")
    require(lines[0] == "CLEAN 1", "expected CLEAN 1")
    for n, key in enumerate(("Title", "Platform", "Processor"), 1):
        require(n < len(lines) and lines[n].startswith(key + " ") and lines[n][len(key)+1:],
                f"expected {key}")
        prose(lines[n], n+1)
    require(lines[4:6] == ["", "## Sources"], "expected a blank line and Sources")
    sections = {}
    names = {}
    topic = None
    current = None
    for n, line in enumerate(lines[5:], 6):
        if not line:
            continue
        if line.startswith("## "):
            current = line[3:]
            require(current not in sections and current in (*SECTIONS, TRIAL), f"line {n}: unexpected section")
            sections[current] = []
        elif current == "Sources":
            sections[current].append(line)
        elif current == TRIAL:
            if len(sections[TRIAL]) not in (0, 3):
                prose(line, n)
            sections[TRIAL].append(line)
        elif line.startswith("### "):
            require(line[4:], f"line {n}: empty subheading")
            prose(line[4:], n)
            if current == "Recommended names":
                topic = line[4:]
                require(topic in NAME_TOPICS and topic not in names, f"line {n}: unexpected naming topic")
                names[topic] = []
        else:
            prose(line, n)
            if current == "Recommended names":
                require(topic, f"line {n}: specify a naming topic first")
                names[topic].append(line)
            sections[current].append(line)
    # Keep previously frozen drafts readable. New exports carry a result,
    # even if the only honest status is Untested.
    expected = SECTIONS
    if require_trial:
        require(TRIAL in sections, "include Trial results before export")
    elif TRIAL not in sections and "Test interface" not in sections:
        # The original trial predates both the interface and result passages.
        expected = tuple(title for title in SECTIONS if title != "Test interface")
    if TRIAL in sections:
        require(tuple(sections)[-1] == TRIAL, "Trial results must come last")
        check_trial(sections.pop(TRIAL))
    for title in expected:
        require(sections.get(title), f"missing or empty section: {title}")
    require(tuple(sections) == expected, "expected section order: " + ", ".join(expected))
    require(tuple(names) == NAME_TOPICS and all(names.values()),
            "expected naming passages with prose in order: " + ", ".join(NAME_TOPICS))
    for passage in names.values():
        require(re.search(r"[.!?](?: |$)", " ".join(passage)), "explain names in sentences")
    if "Test interface" in sections:
        require(re.search(r"[.!?](?: |$)", " ".join(sections["Test interface"])),
                "explain test names in sentences")
    return parse_sources(sections["Sources"])


def verify(rows, path):
    def selected(role):
        return [r.name for r in rows if r.role == role]

    if rows[0].role == "Archive":
        image = selected("Image")
        actual = fingerprint(path, selected("Program"), selected("Support"), image[0] if image else None)
    else:
        actual = fingerprint(path)
    # Diagnose a changed chip before reporting that the container has changed.
    for want, got in reversed(list(zip(rows, actual))):
        require(want == got, f"identity mismatch for {want.role} {want.name}")
    require(len(rows) == len(actual), "unexpected source count")


def verify_image(rows, path):
    """Verify just the program held by a worker who lacks the source archive."""
    image = next((r for r in rows if r.role == "Image"), None)
    require(image, "no concatenated Image in Sources")
    require(identity("Image", path.name, path.read_bytes()) == image,
            f"identity mismatch for Image {image.name}")


def excerpt(data, title):
    """Select one complete passage, stopping before its next peer or parent."""
    lines = data.decode("utf-8").splitlines()
    starts = [i for i, line in enumerate(lines) if line in ("## " + title, "### " + title)]
    require(len(starts) == 1, f"expected exactly one heading named {title!r}")
    start = starts[0]
    stop = ("## ", "### ") if lines[start].startswith("### ") else ("## ",)
    end = next((i for i in range(start + 1, len(lines)) if lines[i].startswith(stop)), len(lines))
    return "\n".join(lines[start:end]).rstrip("\n") + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    scan = commands.add_parser("fingerprint", help="print source lines for verified inputs")
    scan.add_argument("media", type=Path)
    scan.add_argument("--program", nargs="+", default=[])
    scan.add_argument("--support", nargs="+", default=[])
    scan.add_argument("--image", help="logical name of concatenated program")
    read = commands.add_parser("excerpt", help="print only the requested section of a valid document")
    read.add_argument("notes", type=Path)
    read.add_argument("heading", help="exact section or subheading without the leading hashes")
    check = commands.add_parser("check", help="lint notes and optionally verify the original media")
    check.add_argument("notes", type=Path)
    check.add_argument("--rom", type=Path)
    check.add_argument("--image", type=Path, help="verify a separate flat copy of the Image")
    check.add_argument("--export", type=Path, help="create a new directory with only the checked notes")
    args = parser.parse_args()
    try:
        if args.action == "fingerprint":
            for row in fingerprint(args.media, args.program, args.support, args.image):
                print(row.line())
            return
        require(args.notes.suffix == ".clean" and args.notes.is_file() and not args.notes.is_symlink(),
                "expected a regular .clean file")
        data = args.notes.read_bytes()
        rows = parse(data, require_trial=bool(getattr(args, "export", None)))
        if args.action == "excerpt":
            print(excerpt(data, args.heading), end="")
            return
        if args.rom:
            verify(rows, args.rom)
        if args.image:
            verify_image(rows, args.image)
        if args.export:
            require(args.rom, "verify the supplied media before export")
            name = filename(args.notes.name)
            args.export.mkdir(parents=True, exist_ok=False)
            (args.export / name).write_bytes(data)
        status = "Media not verified."
        if args.rom:
            status = "Verified original media."
        elif args.image:
            status = "Verified program image only. Archive and support files unverified."
        print(f"CLEAN 1, {len(data)} bytes, {len(rows)} sources. {status} "
              "Review prose manually before release.")
    except (OSError, ValueError, BadZipFile, RuntimeError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
