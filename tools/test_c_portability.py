#!/usr/bin/env python3
"""Compile and run the repository's portable C files without rewriting them.

Default: discover one Clang and one actual GNU GCC; fail if either is absent.
Explicit compiler paths replace that default, for example:
    python3 tools/test_c_portability.py --cc clang --cc gcc-16

No source is preprocessed by this script. Each compiler reads the checked-in C
files and its own standard headers. The separate temporary kernel harness only
provides main() and reference answers; it does not inject typedefs or macros into
those files. Python's standard library is the only runner dependency.
"""

import argparse
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass


ROOT = Path(__file__).resolve().parents[1]
EXAMPLES = ROOT / "compiler" / "examples"
INCLUDE = ROOT / "compiler" / "include"
MEMORY_RUNTIME = ROOT / "compiler" / "runtime" / "memory.c"
FLAGS = ["-std=c99", "-O2", "-Wall", "-Wextra", "-Werror", "-pedantic"]
HEADER = re.compile(r'^[ \t]*#[ \t]*include[ \t]*[<"]stdint\.h[>"]', re.MULTILINE)

# Separate translation unit: the examples themselves are compiled as-is.
HARNESS = r'''#include <stdint.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>

uint8_t next_animation(uint8_t phase);
uint8_t reverse_direction(uint8_t direction);
uint8_t average(uint8_t left, uint8_t right);
uint16_t tile_index(uint8_t row, uint8_t column);
uint16_t phase_step(uint16_t phase, uint16_t increment);
uint16_t combine(uint16_t a, uint16_t b);

static uint32_t checks;
static void equal(const char *name, uint16_t a, uint16_t b,
                  uint16_t actual, uint16_t expected) {
    ++checks;
    if (actual != expected) {
        fprintf(stderr, "%s(%u,%u): got %u, expected %u\n", name,
                (unsigned)a, (unsigned)b, (unsigned)actual, (unsigned)expected);
        exit(1);
    }
}

int main(void) {
    static const uint16_t boundaries[] = {
        0, 1, 2, 127, 128, 255, 256, 257, 32767, 32768, 65534, 65535
    };
    for (uint16_t a = 0; a < 256; ++a) {
        equal("next_animation", a, 0, next_animation((uint8_t)a),
              (uint16_t)((a + 1u) & 3u));
        equal("reverse_direction", a, 0, reverse_direction((uint8_t)a),
              (uint16_t)(a ^ 2u));
        for (uint16_t b = 0; b < 256; ++b) {
            equal("average", a, b, average((uint8_t)a, (uint8_t)b),
                  (uint16_t)(((uint32_t)a + b) / 2u));
            equal("tile_index", a, b, tile_index((uint8_t)a, (uint8_t)b),
                  (uint16_t)((uint32_t)a * 28u + b));
        }
    }
    for (size_t i = 0; i < sizeof boundaries / sizeof boundaries[0]; ++i) {
        for (size_t j = 0; j < sizeof boundaries / sizeof boundaries[0]; ++j) {
            const uint16_t a = boundaries[i];
            const uint16_t b = boundaries[j];
            equal("phase_step", a, b, phase_step(a, b),
                  (uint16_t)((uint32_t)a + b));
            /* Model each uint16_t local conversion and final modulo-65536
             * result with wider host operations, independently of the kernel. */
            const uint32_t p = ((uint32_t)a + 1u) & UINT32_C(65535);
            const uint32_t q = ((uint32_t)b + 2u) & UINT32_C(65535);
            const uint32_t r = (uint32_t)a ^ 3u;
            const uint32_t s = (uint32_t)b ^ 4u;
            equal("combine", a, b, combine(a, b),
                  (uint16_t)(((p + q) & UINT32_C(65535)) ^
                             ((r + s) & UINT32_C(65535))));
        }
    }
    printf("PASS portable kernels: %" PRIu32 " checks\n", checks);
    return 0;
}
'''

# Separate translation units deliberately exercise the externally shared arena.
# An accidental static/private array in the header cannot pass these checks.
MEMORY_PEER = r'''#include <stdint.h>
#include <eightbit.h>

uint8_t peer_peek(uint16_t address) { return peek(address); }
uint16_t peer_peekw(uint16_t address) { return peekw(address); }
uint8_t peer_peekh(uint16_t address) { return peekh(address); }
uint8_t peer_peekl(uint16_t address) { return peekl(address); }
void peer_poke(uint16_t address, uint8_t value) { poke(address, value); }
void peer_pokew(uint16_t address, uint16_t value) { pokew(address, value); }
void peer_pokeh(uint16_t address, uint8_t value) { pokeh(address, value); }
void peer_pokel(uint16_t address, uint8_t value) { pokel(address, value); }
volatile uint8_t *peer_toptr(uint16_t address) { return toptr(address); }
uint16_t peer_addrof(volatile uint8_t *pointer) { return addrof(pointer); }
void peer_store_pointer(volatile uint8_t *pointer, uint8_t value) { *pointer = value; }
'''

MEMORY_HARNESS = r'''#include <stdint.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <eightbit.h>

uint8_t peer_peek(uint16_t address);
uint16_t peer_peekw(uint16_t address);
uint8_t peer_peekh(uint16_t address);
uint8_t peer_peekl(uint16_t address);
void peer_poke(uint16_t address, uint8_t value);
void peer_pokew(uint16_t address, uint16_t value);
void peer_pokeh(uint16_t address, uint8_t value);
void peer_pokel(uint16_t address, uint8_t value);
volatile uint8_t *peer_toptr(uint16_t address);
uint16_t peer_addrof(volatile uint8_t *pointer);
void peer_store_pointer(volatile uint8_t *pointer, uint8_t value);

static uint32_t checks;
static void equal(const char *name, uint16_t base, uint16_t value,
                  uint16_t actual, uint16_t expected) {
    ++checks;
    if (actual != expected) {
        fprintf(stderr, "%s(base=%u,value=%u): got %u, expected %u\n", name,
                (unsigned)base, (unsigned)value, (unsigned)actual, (unsigned)expected);
        exit(1);
    }
}

static void equal_pointer(const char *name, uint16_t address,
                          volatile uint8_t *actual, volatile uint8_t *expected) {
    ++checks;
    if (actual != expected) {
        fprintf(stderr, "%s at offset %u: native pointers differ\n", name, (unsigned)address);
        exit(1);
    }
}

int main(void) {
    static const uint16_t word_bases[] = { 0x4000, 0x40ff, 0xffff };
    static const uint16_t byte_bases[] = { 0, 0x00ff, 0x0100, 0x4000, 0x40ff, 0xffff };
    const uint16_t probe = 0x0102;
    unsigned char representation[sizeof probe];
    memcpy(representation, &probe, sizeof probe);
    if (sizeof probe != 2 || !((representation[0] == 2 && representation[1] == 1)
            || (representation[0] == 1 && representation[1] == 2))) {
        fputs("unsupported uint16_t object representation\n", stderr);
        return 1;
    }
    /* This oracle does not call the header's endian helper. Byte significance
     * is checked numerically; raw byte order is checked against memcpy of a
     * native uint16_t object, an independent standard-C representation probe. */
    const uint8_t little = (uint8_t)(representation[0] == 2);
    uint32_t byte_cases = 0;
    uint32_t word_cases = 0;
    uint32_t pointer_cases = 0;
    for (uint32_t bits = 0; bits <= UINT16_MAX; ++bits) {
        const uint16_t address = (uint16_t)bits;
        volatile uint8_t *local = toptr(address);
        volatile uint8_t *remote = peer_toptr(address);
        equal("local pointer roundtrip", address, 0, addrof(local), address);
        equal("peer pointer/local address", address, 0, addrof(remote), address);
        equal("local pointer/peer address", address, 0, peer_addrof(local), address);
        equal_pointer("cross-unit pointer identity", address, local, remote);
        /* Check the native pointer itself, not just mutually inverse helpers:
         * a wrong implementation that truncates a host pointer must fail. */
        equal_pointer("pointer into actual backing array", address, local, &eightbit_memory[address]);
        const uint8_t value = (uint8_t)(address ^ (address >> 8));
        *local = value;
        equal("native pointer write/peer peek", address, value, peer_peek(address), value);
        peer_store_pointer(remote, (uint8_t)(value ^ 255u));
        equal("peer native pointer write/local peek", address, value, peek(address), (uint8_t)(value ^ 255u));
        ++pointer_cases;
    }
    for (size_t i = 0; i < sizeof byte_bases / sizeof byte_bases[0]; ++i) {
        const uint16_t base = byte_bases[i];
        for (uint16_t value = 0; value < 256; ++value) {
            peer_poke(base, (uint8_t)value);
            equal("peer byte write/local read", base, value, peek(base), value);
            const uint8_t inverted = (uint8_t)(value ^ 255u);
            poke(base, inverted);
            equal("local byte write/peer read", base, value, peer_peek(base), inverted);
            ++byte_cases;
        }
    }
    for (size_t i = 0; i < sizeof word_bases / sizeof word_bases[0]; ++i) {
        const uint16_t base = word_bases[i];
        const uint16_t next = (uint16_t)(base + 1u);
        const uint16_t before = (uint16_t)(base - 1u);
        const uint16_t after = (uint16_t)(base + 2u);
        poke(before, 0x6d);
        poke(after, 0xb6);
        for (uint32_t bits = 0; bits <= UINT16_MAX; ++bits) {
            const uint16_t value = (uint16_t)bits;
            const uint8_t high = (uint8_t)(value >> 8);
            const uint8_t low = (uint8_t)value;
            unsigned char native_bytes[sizeof value];
            memcpy(native_bytes, &value, sizeof value);
            peer_pokew(base, value);
            equal("peer word write/local read", base, value, peekw(base), value);
            equal("native byte at base", base, value, peek(base), native_bytes[0]);
            equal("native byte at wrapped next", base, value, peek(next), native_bytes[1]);
            equal("semantic high", base, value, peekh(base), high);
            equal("semantic low", base, value, peekl(base), low);

            const uint8_t changed_high = (uint8_t)(high ^ 0x5au);
            const uint8_t changed_low = (uint8_t)(low ^ 0xa5u);
            pokeh(base, changed_high);
            equal("high write preserves low", base, value, peer_peekl(base), low);
            equal("high write word", base, value, peer_peekw(base),
                  (uint16_t)(((uint16_t)changed_high << 8) | low));
            pokel(base, changed_low);
            equal("low write preserves high", base, value, peer_peekh(base), changed_high);
            equal("low write word", base, value, peer_peekw(base),
                  (uint16_t)(((uint16_t)changed_high << 8) | changed_low));

            peer_pokeh(base, high);
            equal("peer high write preserves low", base, value, peekl(base), changed_low);
            equal("peer high write word", base, value, peekw(base),
                  (uint16_t)(((uint16_t)high << 8) | changed_low));
            peer_pokel(base, low);
            equal("peer low write preserves high", base, value, peekh(base), high);
            equal("peer restored word", base, value, peekw(base), value);
            equal("byte before word untouched", base, value, peek(before), 0x6d);
            equal("byte after word untouched", base, value, peek(after), 0xb6);
            ++word_cases;
        }
    }
    printf("PASS shared memory: %" PRIu32 " word cases, %" PRIu32
           " byte cases, %" PRIu32 " pointer cases, %" PRIu32
           " checks; native order %s, %zu-byte pointers\n",
           word_cases, byte_cases, pointer_cases, checks,
           little ? "little" : "big", sizeof(void *));
    return 0;
}
'''


class Failure(Exception):
    """A compiler, source check, runtime check, or output comparison failed."""


@dataclass(frozen=True)
class Compiler:
    path: str
    family: str
    version: str


def command(args, *, input_text=None, timeout=120):
    """Run an argv vector, never a shell command, and retain failure details."""
    try:
        result = subprocess.run(
            [str(arg) for arg in args],
            input=input_text,
            text=True,
            capture_output=True,
            cwd=ROOT,
            env={**os.environ, "LC_ALL": "C"},
            timeout=timeout,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise Failure(f"cannot run {shlex.join(map(str, args))}: {error}") from error
    if result.returncode != 0:
        raise Failure(
            f"command failed ({result.returncode}): {shlex.join(map(str, args))}\n"
            f"{result.stdout}{result.stderr}"
        )
    return result


def identify(name):
    path = shutil.which(name)
    if path is None:
        raise Failure(f"requested C compiler is missing or not executable: {name}")
    path = str(Path(path).resolve())
    version_result = command([path, "--version"], timeout=15)
    version_lines = version_result.stdout.strip().splitlines()
    version = version_lines[0] if version_lines else "(no version banner)"
    macros = command([path, "-dM", "-E", "-x", "c", "-"], input_text="", timeout=15).stdout
    if re.search(r"^#define __clang__\b", macros, re.MULTILINE):
        family = "Clang"
    elif (
        re.search(r"^#define __GNUC__\b", macros, re.MULTILINE)
        and "Free Software Foundation" in version_result.stdout
    ):
        family = "GNU GCC"
    else:
        raise Failure(f"unsupported compiler identity for {name}: {version}")
    return Compiler(path, family, version)


def default_compilers():
    result = []
    searches = [
        ("Clang", ["clang", "/usr/bin/clang"]),
        ("GNU GCC", [f"gcc-{version}" for version in range(20, 9, -1)] + ["gcc"]),
    ]
    for family, candidates in searches:
        errors = []
        for candidate in candidates:
            if shutil.which(candidate) is None:
                continue
            try:
                compiler = identify(candidate)
            except Failure as error:
                errors.append(str(error))
                continue
            if compiler.family == family:
                result.append(compiler)
                break
            errors.append(f"{candidate} identifies as {compiler.family}, not {family}")
        else:
            details = "\n".join(errors)
            raise Failure(
                f"could not find a working {family}; provide its path with --cc."
                + (f"\n{details}" if details else "")
            )
    return result


def owned_sources():
    examples = sorted(EXAMPLES.glob("*.c"))
    expected = {"byte_kernels.c", "search_kernels.c", "control_flow.c"}
    if not expected.issubset({source.name for source in examples}):
        raise Failure("one or more required compiler example C files are missing")
    for source in [*examples, MEMORY_RUNTIME]:
        if not HEADER.search(source.read_text(encoding="utf-8")):
            raise Failure(f"owned C file must explicitly include stdint.h: {source.relative_to(ROOT)}")
    return examples


def build(compiler, sources, output, extra=()):
    command([compiler.path, *FLAGS, "-I", INCLUDE, *extra, *sources, "-o", output])


def check_memory(compiler, directory):
    objects = []
    for name, source_text in [("memory_client", MEMORY_HARNESS), ("memory_peer", MEMORY_PEER)]:
        source = directory / (name + ".c")
        source.write_text(source_text, encoding="utf-8")
        output = directory / (name + ".o")
        build(compiler, [source], output, ["-c"])
        objects.append(output)
    runtime = directory / "memory_runtime.o"
    build(compiler, [MEMORY_RUNTIME], runtime, ["-c"])
    binary = directory / "memory_contract"
    build(compiler, [*objects, runtime], binary)
    return command([binary]).stdout


def run_compiler(compiler, directory, examples):
    print(f"\n[{compiler.family}] {compiler.version}", flush=True)
    print(f"  executable: {compiler.path}", flush=True)
    print(f"  flags: {' '.join(FLAGS)}", flush=True)
    print(f"  project headers: {INCLUDE}", flush=True)
    objects = {}
    for source in examples:
        output = directory / (source.stem + ".o")
        build(compiler, [source], output, ["-c"])
        objects[source.name] = output
    print(f"  compiled {len(examples)} checked-in examples unchanged", flush=True)

    harness = directory / "kernel_harness.c"
    harness.write_text(HARNESS, encoding="utf-8")
    kernels = directory / "kernels"
    build(compiler, [harness, objects["byte_kernels.c"], objects["search_kernels.c"]], kernels)
    observations = {"kernels": command([kernels]).stdout}
    print("  " + observations["kernels"].strip(), flush=True)
    control = directory / "control_flow"
    build(compiler, [objects["control_flow.c"]], control)
    observations["control_flow"] = command([control]).stdout
    print("  PASS control_flow.c main", flush=True)
    observations["shared_memory"] = check_memory(compiler, directory)
    print("  " + observations["shared_memory"].strip(), flush=True)
    return observations


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cc", action="append", metavar="COMPILER", help="compiler executable/path; repeat to test several (default: Clang and real GNU GCC)")
    args = parser.parse_args()
    try:
        compilers = [identify(name) for name in args.cc] if args.cc else default_compilers()
        examples = owned_sources()
        print(f"Portable C source checks: {len(examples) + 1} explicit stdint.h includes", flush=True)
        baseline = None
        baseline_name = None
        with tempfile.TemporaryDirectory(prefix="cc8b-c-portability-") as temporary:
            for index, compiler in enumerate(compilers):
                directory = Path(temporary) / f"compiler-{index}"
                directory.mkdir()
                observations = run_compiler(compiler, directory, examples)
                if baseline is None:
                    baseline = observations
                    baseline_name = compiler.family
                else:
                    for name, expected in baseline.items():
                        if observations[name] != expected:
                            raise Failure(
                                f"cross-compiler mismatch in {name}:\n"
                                f"{baseline_name}: {expected}\n{compiler.family}: {observations[name]}"
                            )
                    print(f"  PASS output comparison against {baseline_name}", flush=True)
        print(f"\nPASS portability: {len(compilers)} compiler(s); source files unchanged", flush=True)
        return 0
    except Failure as error:
        print(f"FAIL portability: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
