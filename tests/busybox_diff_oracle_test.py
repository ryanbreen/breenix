"""DEV-60(15) black-box check of the built, native BusyBox diff applet.

Set BREENIX_BUSYBOX_BIN to the patched multicall binary for this host.
The expected text records follow POSIX diff's default output format.
"""
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def check(binary):
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch)
        old = root / "old"
        new = root / "new"
        old.write_bytes(b"head\nold one\nold two\nmiddle\nboundary\nremove me\ntail\n")
        new.write_bytes(b"head\nnew one\nmiddle\nboundary\ntail\nadd one\nadd two\n")

        def diff(first, second):
            return subprocess.run(
                [binary, "diff", first, second], capture_output=True,
                env=dict(os.environ, LC_ALL="C"), timeout=10,
            )

        actual = diff(old, new)
        expected = (
            b"2,3c2\n< old one\n< old two\n---\n> new one\n"
            b"6d4\n< remove me\n7a6,7\n> add one\n> add two\n"
        )
        if (actual.returncode, actual.stdout, actual.stderr) != (1, expected, b""):
            raise AssertionError(f"default diff expected exit 1 and {expected!r}, got {actual!r}")
        same = diff(old, old)
        if (same.returncode, same.stdout, same.stderr) != (0, b"", b""):
            raise AssertionError(f"identical files expected exit 0 and no output, got {same!r}")
        missing = diff(old, root / "missing")
        if missing.returncode <= 1 or not missing.stderr:
            raise AssertionError(f"missing input expected an error status and diagnostic, got {missing!r}")


if __name__ == "__main__":
    builtin = os.environ.get("BREENIX_BUSYBOX_BIN")
    if not builtin:
        print("SKIP: missing BREENIX_BUSYBOX_BIN (a native BusyBox built with Breenix's diff applet)")
        sys.exit(77)
    check(Path(builtin).resolve())
