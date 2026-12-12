#!/usr/bin/env python3
"""Build the optional Commander X16 emulator in an independent directory.

Requires Git, CMake, C/C++ compilers, SDL2 and zlib development files.
The default adds the local control endpoints used by the X16 port checks.
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import urllib.request
import zipfile

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
COMPAT = TOOLS / "x16_compat"
UPSTREAM = "https://github.com/X16Community/x16-emulator.git"
UPSTREAM_REV = "15ebcbbf4529117a1101a783e6146b5b0dca7995"
FORK = "https://github.com/benjcooley/x16-emulator_mcp.git"
FORK_REV = "a5ddb806c23f7b09fe9355966f7138180b78f3cb"
ROM_URL = "https://github.com/X16Community/x16-rom/releases/download/r49/Release.R49.ROM.Image.zip"
ZIP_SHA256 = "95b4e3566fa44f23dda9c8295b18a5fa9ea297e5db49dc978ae241e6114e39aa"
ROM_SHA256 = "b81654cc8c87ed96e3ffc7c8e7c312c9f3b7b870c7bb34de61e61eac931b819a"
EXE = "x16emu.exe" if os.name == "nt" else "x16emu"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def firmware(custom):
    if custom:
        data = custom.read_bytes()
        if not data:
            raise ValueError("The supplied system ROM is empty")
        return data
    print("Fetching X16 system firmware r49", flush=True)
    with urllib.request.urlopen(ROM_URL, timeout=60) as response:
        archive = response.read(2 * 1024 * 1024)
    if digest(archive) != ZIP_SHA256:
        raise ValueError("X16 firmware archive checksum mismatch")
    with zipfile.ZipFile(io.BytesIO(archive)) as package:
        data = package.read("rom.bin")
    if digest(data) != ROM_SHA256:
        raise ValueError("X16 firmware image checksum mismatch")
    return data


def checkout(url, revision, directory):
    # Use immutable commit IDs and keep all Git metadata in the temporary build.
    subprocess.run(["git", "init", "-q", directory], check=True)
    git = ["git", "-C", directory]
    subprocess.run([*git, "fetch", "--depth=1", "--no-tags", url, revision], check=True)
    subprocess.run([*git, "checkout", "-q", "--detach", revision], check=True)
    actual = subprocess.check_output([*git, "rev-parse", "HEAD"], text=True).strip()
    if actual != revision:
        raise ValueError(f"Unexpected source revision {actual}")


def add_controls(source, fork):
    checkout(FORK, FORK_REV, fork)
    # Only the fork files in this manifest participate. Keep upstream's CPU,
    # video and audio changes. The patch integrates the hooks at pinned sites.
    for name in (COMPAT / "files.txt").read_text().splitlines():
        relative = Path(name)
        if not relative.parts or relative.parts[0] != "src" or ".." in relative.parts:
            raise ValueError(f"Invalid emulator source path {name!r}")
        (source / relative).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(fork / relative, source / relative)
    for header in ("keyboard_processor.h", "mcp_server.h"):
        shutil.copyfile(COMPAT / header, source / "src" / "mcp" / header)
    subprocess.run(["git", "apply", "--whitespace=nowarn", COMPAT / "controls.patch"],
                   cwd=source, check=True)


def build(work, with_controls):
    source, output = work / "source", work / "out"
    checkout(UPSTREAM, UPSTREAM_REV, source)
    if with_controls:
        add_controls(source, work / "fork")
    subprocess.run([
        "cmake", "-S", source, "-B", output, "-DCMAKE_BUILD_TYPE=Release",
        "-DENABLE_FLUIDSYNTH=OFF", "-DENABLE_TRACE=OFF",
    ], check=True)
    subprocess.run([
        "cmake", "--build", output, "--config", "Release",
        "--target", "x16emu", "--parallel", "4",
    ], check=True)
    # CMake's single-configuration and multi-configuration generators differ.
    for directory in (output, output / "Release"):
        if (directory / EXE).is_file():
            return directory / EXE
    raise FileNotFoundError(f"CMake did not produce {EXE}")


def verify(directory):
    # LDA #$42 / STA $0400 / RTS checks instruction execution and RAM readback.
    program = bytes.fromhex("a9 42 8d 00 04 60")
    commands = "".join(f"STM {0x800+i:04x} {v:02x}\n" for i, v in enumerate(program))
    commands += "RUN 0800\nRQA\nRQM 0400\n"
    env = dict(os.environ, SDL_VIDEODRIVER="dummy", SDL_AUDIODRIVER="dummy",
               SDL_RENDER_DRIVER="software")
    result = subprocess.run(
        [directory / EXE, "-rom", directory / "rom.bin", "-testbench", "-warp"],
        input=commands, text=True, cwd=directory.parent, capture_output=True,
        env=env, timeout=20,
    )
    if result.returncode or result.stdout.splitlines()[-3:] != ["42", "42", "Exit testbench."]:
        raise RuntimeError(f"X16 testbench check failed\n{result.stderr[-1000:]}")


def install(destination, custom_rom=None, with_controls=True):
    destination = destination.absolute()
    if os.path.lexists(destination):
        if (destination / EXE).is_file() and (destination / "rom.bin").is_file():
            print(f"Keeping existing installation at {destination}. Use --dest for a new build.")
            return
        raise FileExistsError(f"Keeping existing path {destination}. Choose an unused --dest.")
    destination.parent.mkdir(parents=True, exist_ok=True)
    # Never check out, clean or modify an existing source tree. Only publish a
    # working install, using a sibling directory so the final rename stays local.
    with tempfile.TemporaryDirectory(dir=destination.parent, prefix=".x16-install-") as tmp:
        work = Path(tmp)
        rom = firmware(custom_rom)
        binary = build(work, with_controls)
        stage = work / "install"
        stage.mkdir()
        shutil.copy2(binary, stage / EXE)
        (stage / "rom.bin").write_bytes(rom)
        shutil.copy2(work / "source" / "LICENSE", stage / "LICENSE")
        if with_controls:
            shutil.copy2(work / "fork" / "LICENSE", stage / "LICENSE-mcp")
        metadata = {
            "upstream": UPSTREAM_REV,
            "controls": FORK_REV if with_controls else None,
            "rom_sha256": digest(rom),
            "executable_sha256": digest(binary.read_bytes()),
        }
        (stage / "versions.json").write_text(json.dumps(metadata, indent=2) + "\n")
        verify(stage)
        if os.path.lexists(destination):
            raise FileExistsError(f"Destination appeared during the build: {destination}")
        stage.rename(destination)
    print(f"Installed and tested {destination / EXE}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dest", type=Path, default=ROOT / "emulator",
                        help="new installation directory (default: emulator/)")
    parser.add_argument("--rom", type=Path, help="use your own system ROM instead of downloading r49")
    parser.add_argument("--upstream-only", action="store_true",
                        help="build the unmodified upstream emulator without MCP controls")
    args = parser.parse_args()
    try:
        install(args.dest, args.rom, not args.upstream_only)
    except (OSError, ValueError, RuntimeError, zipfile.BadZipFile, subprocess.SubprocessError) as error:
        parser.exit(1, f"X16 installation failed: {error}\n")


if __name__ == "__main__":
    main()
