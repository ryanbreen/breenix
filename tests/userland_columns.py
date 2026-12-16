"""Run with the directory containing host builds of the text utilities."""
from pathlib import Path
import subprocess
import sys
import tempfile


def check(command, data, expected, status=0, diagnostic=b""):
    name, *args = command.split()
    result = subprocess.run([binary / name, *args], cwd=work, input=data, capture_output=True)
    if (result.returncode != status or result.stdout != expected
            or diagnostic not in result.stderr):
        failures.append(command)
        print(command, result.returncode, result.stdout[:60], result.stderr[:100])


binary = Path(sys.argv[1]).resolve()
failures = []
with tempfile.TemporaryDirectory() as directory:
    work = Path(directory)
    left, right = work / "left", work / "right"
    left.write_bytes(b"a 1\nb 2\nd 4\nc 3\n")
    right.write_bytes(b"a x\nb y\nbb q\nd z\n")
    check("join left right", b"", b"a 1 x\nb 2 y\nd 4 z\n", 1, b"not sorted")

if failures:
    sys.exit(f"{len(failures)} failed")
