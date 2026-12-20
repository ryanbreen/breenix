"""Run against a directory of built commands. Expected bytes from bcapture
(diffutils 3.8 and the pinned coreutils release), closing the fd just before exec.
The suite's stdout_closed pipe still has an open fd, so cannot test startup.
"""
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def check(root, binaries):
    (root / "a").write_bytes(b"1\n")
    (root / "b").write_bytes(b"2\n")
    cases = [
        (["cmp", "a", "b"], 1, 1, b""),
        (["diff", "a", "b"], 1, 2, b"diff: standard output: Bad file descriptor\n"),
        (["cat", "a"], 1, 1, b"cat: standard output: Bad file descriptor\n"),
        (["echo", "x"], 1, 1, b"echo: write error: Bad file descriptor\n"),
        (["sort", "a"], 1, 2,
         b"sort: fflush failed: 'standard output': Bad file descriptor\nsort: write error\n"),
        (["cat"], 0, 1,
         b"cat: -: Bad file descriptor\ncat: closing standard input: Bad file descriptor\n"),
    ]
    failures = 0
    for argv, fd, status, error in cases:
        result = subprocess.run([binaries / argv[0], *argv[1:]], cwd=root,
                                capture_output=True, preexec_fn=lambda: os.close(fd))
        actual = result.returncode, result.stdout, result.stderr
        print(argv, "closed", fd, actual)
        failures += actual != (status, b"", error)
    return failures


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work:
        sys.exit(check(Path(work), Path(sys.argv[1]).resolve()))
