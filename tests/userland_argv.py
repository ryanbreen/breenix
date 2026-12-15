"""Run against host-built P1-A binaries. JSON suite arguments require UTF-8."""
import subprocess
import sys
from pathlib import Path


def check(bins):
    raw = b"\xff"
    cases = [
        ("test", [b"-n", raw], 0, b""),
        ("bracket", [raw, b"!=", b"\xfe", b"]"], 0, b""),
    ]
    failures = []
    for name, args, status, out in cases:
        result = subprocess.run([bins / name, *args], env={raw: b"value"}, capture_output=True)
        if (result.returncode, result.stdout) != (status, out):
            failures.append(f"{name}: status {result.returncode}, stdout {result.stdout!r}")
    if failures:
        raise SystemExit("\n".join(failures))


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve())
