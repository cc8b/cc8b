"""Build and run the same K2 text probe for both supported CPU modes."""
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]
BUILD = ROOT / "build/k2"
TITLE = "CC8B / F256K2"


def check(cpu):
    binary = BUILD / f"probe-{cpu}.bin"
    subprocess.run([ROOT / "compiler/target/release/cc8b", "--target", cpu,
                    "--link", "--whole-program", "--entry", "k2_probe",
                    Path(__file__).with_suffix(".c"), "-o", binary], check=True)
    if cpu == "65816":
        assembly = binary.with_suffix(".asm").read_text().lower()
        # Require both absolute long and indirect long reads and writes.
        for operand in ("rep #$20", "sta f:$20c242", "lda f:$40c242", "sta [", "lda ["):
            if operand not in assembly:
                raise SystemExit(f"Missing {operand!r} in 65816 probe assembly")
    subprocess.run([sys.executable, ROOT / "tools/k2/pack.py", binary,
                    "--entry", "k2_probe"], check=True)
    path = binary.with_suffix(".pgz")
    phases = set()
    bank_line = ["K2+"] if cpu == "65816" else []
    for frame in (8, 16, 24, 32, 40, 48):
        result = subprocess.run([sys.argv[1], path, "--frames", str(frame),
                                 "--expect", TITLE, "--text",
                                 "--png", binary.with_suffix(".png")],
                                check=True, capture_output=True, text=True)
        # The '+' in the bank readback must never count as a heartbeat.
        lines = [s.strip() for s in result.stdout.partition(TITLE)[2].splitlines() if s.strip()]
        if not lines or lines[:-1] != bank_line or lines[-1] not in ("*", "+"):
            raise SystemExit(f"Invalid {cpu} probe output after {frame} frames\n{result.stdout}")
        phases.add(lines[-1])
        if len(phases) == 2:
            checks = "screen, far SRAM and heartbeat" if bank_line else "screen and heartbeat"
            print(f"K2 {cpu} {checks} passed")
            return
    raise SystemExit(f"The {cpu} heartbeat never changed")


if __name__ == "__main__":
    BUILD.mkdir(exist_ok=True, parents=True)
    for target in ("6502", "65816"):
        check(target)
