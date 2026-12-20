"""A pipe must yield a line while the producer still has input open."""
import select
import subprocess
import sys

with subprocess.Popen([sys.argv[1]], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
    try:
        proc.stdin.write(b"y\n" * 512)
        proc.stdin.flush()
        assert select.select([proc.stdout], [], [], 5)[0], "no output before EOF"
        assert proc.stdout.readline() == b"y\n"
    finally:
        proc.stdin.close()
    assert proc.wait(timeout=5) == 0
