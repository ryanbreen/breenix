"""ARM64 Linux checks for #3904. Run with python3 link_scan.py PATH_TO_BUILT_LS.

The reference was coreutils 9.7-3 through bcapture --linux with strace
6.13 as the suite binary and ls as its traced command. Use the same
strace options here. Only the directory entry calls count, since startup
and account lookup costs depend on the runtime and image.
"""
from collections import Counter
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def diagnostics(binary):
    # Deny the three proc links without needing a second user's process.
    # Errors follow directory scan order even though stdout sorts exe before root.
    result = subprocess.run(
        ["strace", "-qq", "-o", "/dev/null", "-e", "inject=readlinkat:error=EACCES",
         binary, "-l", "/proc/self/."], capture_output=True)
    expected = b"".join(
        b"ls: cannot read symbolic link '/proc/self/./" + name + b"': Permission denied\n"
        for name in (b"cwd", b"root", b"exe"))
    print("readlink", result.returncode, result.stderr)
    return result.returncode == 1 and result.stderr == expected


def stats(binary, root):
    items = root / "items"
    items.mkdir()
    (items / "sub").symlink_to("..")
    for i in range(1000):  # #3904 item 4
        (items / f"f{i}").touch()
        (items / f"l{i}").symlink_to(f"f{i}")
    result = subprocess.run(
        ["strace", "-qq", "-e", "trace=%%stat", binary, "-l", "items"],
        cwd=root, capture_output=True, check=True)
    calls = Counter(re.findall(rb'"(items/[^"]+)"', result.stderr))
    print("stat calls", len(result.stderr.splitlines()), "on entries", sum(calls.values()))
    return (calls == Counter(bytes(path.relative_to(root)) for path in items.iterdir())
            and result.stdout.count(b" -> ") == 1001)


if __name__ == "__main__":
    ls = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as scratch:
        sys.exit(not all([diagnostics(ls), stats(ls, Path(scratch))]))
