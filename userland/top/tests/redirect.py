"""Run with python3 tests/redirect.py PATH_TO_TOP on a host with procfs."""
import os
import pty
import subprocess
import sys

# btest's terminal cases connect both streams to the same terminal.
master, slave = pty.openpty()
try:
    result = subprocess.run(
        [sys.argv[1], "-n1"], stdin=slave, capture_output=True,
        env={"TERM": "xterm", "LC_ALL": "C", "TZ": "UTC"}, timeout=5,
    )
finally:
    os.close(slave)
    os.close(master)

assert (result.returncode, result.stderr) == (0, b""), result
cpu, = (row for row in result.stdout.split(b"\n") if b"%Cpu(s)" in row)
assert b"Tasks:" not in cpu and b"Mem :" not in cpu, cpu
