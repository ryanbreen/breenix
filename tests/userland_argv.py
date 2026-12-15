"""Run against host-built P1-A binaries. JSON suite arguments require UTF-8."""
import subprocess
import sys
from pathlib import Path


def check(bins):
    raw = b"\xff"
    cases = [
        ("basename", [b"a/" + raw + b"-1", b"-1"], 0, raw + b"\n"),
        ("dirname", [raw + b"/x"], 0, raw + b"\n"),
        ("env", [b"-i", bins / "echo", raw], 0, raw + b"\n"),
        ("env", [b"-i", b"-SK=" + raw], 0, b"K=" + raw + b"\n"),
        ("printenv", [raw], 0, b"value\n"),
        ("test", [b"-n", raw], 0, b""),
        ("bracket", [raw, b"!=", b"\xfe", b"]"], 0, b""),
        ("pwd", [raw], 0, bytes(Path.cwd().resolve()) + b"\n"),
        ("sleep", [raw], 1, b""),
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
