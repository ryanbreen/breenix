"""Measure only the formatter child, including its final commit."""
import os
from pathlib import Path
import sys
import tempfile

MIB = 1024 * 1024
with tempfile.TemporaryDirectory() as tmp:
    tree = Path(tmp) / "tree"
    tree.mkdir()
    # Real writes so SEEK_DATA cannot skip the payload. A single file also
    # catches a formatter that only releases buffers between files.
    chunk = bytes(range(256)) * (MIB // 256)
    with (tree / "large").open("wb") as output:
        for _ in range(320):
            output.write(chunk)
    args = [sys.argv[1], "--size", str(512 * MIB), "--populate", str(tree),
            "--extents", str(Path(tmp) / "image")]
    pid = os.posix_spawn(args[0], args, os.environ)
    _, status, usage = os.wait4(pid, 0)
    if status:
        sys.exit(f"mkfs exited with {os.waitstatus_to_exitcode(status)}")
    peak = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
    print(f"mkfs peak RSS {peak / MIB:.3f} MiB ({peak} bytes)")
    if not 0 < peak < 64 * MIB:
        sys.exit("expected peak RSS below 64 MiB")
