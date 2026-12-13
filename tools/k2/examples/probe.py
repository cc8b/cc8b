"""Build and run the same K2 text probe for both supported CPU modes."""
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]
BUILD = ROOT / "build/k2"


def check(cpu):
    binary = BUILD / f"probe-{cpu}.bin"
    subprocess.run([ROOT / "compiler/target/release/cc8b", "--target", cpu,
                    "--link", "--whole-program", "--entry", "k2_probe",
                    Path(__file__).with_suffix(".c"), "-o", binary], check=True)
    if cpu == "65816" and "rep #$20" not in binary.with_suffix(".asm").read_text():
        raise SystemExit("Missing native word operation in 65816 probe")
    subprocess.run([sys.executable, ROOT / "tools/k2/pack.py", binary,
                    "--entry", "k2_probe"], check=True)
    path = binary.with_suffix(".pgz")
    phases = set()
    for frame in (8, 16, 24, 32, 40, 48):
        result = subprocess.run([sys.argv[1], path, "--frames", str(frame),
                                 "--expect", "CC8B / F256K2", "--text",
                                 "--png", binary.with_suffix(".png")],
                                check=True, capture_output=True, text=True)
        pulse = result.stdout.strip()[-1]
        if pulse not in ("*", "+"):
            raise SystemExit(f"Invalid probe output after {frame} frames\n{result.stdout}")
        phases.add(pulse)
        if len(phases) == 2:
            print("K2 screen and heartbeat passed")
            return
    raise SystemExit("The K2 heartbeat never changed")


if __name__ == "__main__":
    BUILD.mkdir(exist_ok=True, parents=True)
    for target in ("6502", "65816"):
        check(target)
