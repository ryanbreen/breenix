"""DEV-60(15) black-box checks of the built BusyBox diff applet.

By default, run the staged ARM64 applet in the local Linux Docker executor.
Set BREENIX_BUSYBOX_BIN to use a patched multicall binary native to this host.
The expected normal-format records follow POSIX diff's default output format.
"""
from contextlib import contextmanager
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from uuid import uuid4


ROOT = Path(__file__).resolve().parents[1]
BUSYBOX = ROOT / "userspace/programs/aarch64/libc-busybox.elf"


NORMAL_CASES = (
    (b"1\n2\n3\n", b"1\nx\n3\n", b"2c2\n< 2\n---\n> x\n"),
    (b"", b"x\n", b"0a1\n> x\n"),
    (b"", b"x\ny\n", b"0a1,2\n> x\n> y\n"),
    (b"x\n", b"", b"1d0\n< x\n"),
    (b"x\ny\n", b"", b"1,2d0\n< x\n< y\n"),
    (b"a\n", b"x\na\n", b"0a1\n> x\n"),
    (b"a\n", b"a\nx\ny\n", b"1a2,3\n> x\n> y\n"),
    (b"a\nx\nb\n", b"a\nb\n", b"2d1\n< x\n"),
    (b"a\nx\ny\n", b"a\n", b"2,3d1\n< x\n< y\n"),
    (b"a\nx\ny\nz\n", b"a\nw\nz\n", b"2,3c2\n< x\n< y\n---\n> w\n"),
    (b"a\nx\nz\n", b"a\ny\nw\nz\n", b"2c2,3\n< x\n---\n> y\n> w\n"),
    (b"x\ny\n", b"u\nv\n", b"1,2c1,2\n< x\n< y\n---\n> u\n> v\n"),
    (b"a\nb\nc\n", b"x\nb\ny\n", b"1c1\n< a\n---\n> x\n3c3\n< c\n---\n> y\n"),
    (
        b"head\nold one\nold two\nmiddle\nboundary\nremove me\ntail\n",
        b"head\nnew one\nmiddle\nboundary\ntail\nadd one\nadd two\n",
        b"2,3c2\n< old one\n< old two\n---\n> new one\n"
        b"6d4\n< remove me\n7a6,7\n> add one\n> add two\n",
    ),
)


def expect(result, status, stdout, label):
    actual = (result.returncode, result.stdout, result.stderr)
    expected = (status, stdout, b"")
    if actual != expected:
        raise AssertionError(f"{label}: expected {expected!r}, got {actual!r}")


@contextmanager
def diff_command(work):
    native = os.environ.get("BREENIX_BUSYBOX_BIN")
    if native:
        argv = [Path(native).resolve(), "diff"]
        yield lambda _: argv
        return
    if not BUSYBOX.is_file():
        # The host-check runner records exit 77 with a SKIP line as a skipped check.
        print(f"SKIP: missing {BUSYBOX}; stage the ARM64 libc BusyBox or set BREENIX_BUSYBOX_BIN")
        sys.exit(77)
    container = "breenix-busybox-diff-" + uuid4().hex
    command = [
        "docker", "run", "--detach", "--interactive", "--name", container,
        "--pull", "never", "--platform", "linux/arm64",
        "--network", "none", "--read-only", "--cap-drop", "ALL", "--user", "65534:65534",
        "--env", "LC_ALL=C", "--env", "TZ=UTC0",
        "--mount", f"type=bind,src={BUSYBOX},dst=/usr/local/bin/busybox,readonly",
        "--mount", f"type=bind,src={work},dst=/cases,readonly",
        "--workdir", "/cases", "--entrypoint", "/bin/busybox", "alpine:latest", "sh",
    ]
    started = False
    try:
        subprocess.run(command, capture_output=True, check=True, timeout=30)
        started = True
        def exec_diff(directory):
            return ["docker", "exec", "--workdir", f"/cases/{directory.relative_to(work)}",
                    container, "/bin/busybox", "timeout", "-k", "1", "10",
                    "/usr/local/bin/busybox", "diff"]

        yield exec_diff
    finally:
        subprocess.run(["docker", "rm", "--force", container],
                       capture_output=True, timeout=30, check=started)


def check():
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch).resolve()
        root.chmod(0o755)  # The applet runs unprivileged to exercise EACCES.
        with diff_command(root) as command:
            check_cases(root, command)

    print("PASS: BusyBox diff normal commands, format options, recursive output and operand errors")


def check_cases(root, command):
    def diff(*args, directory=root):
        return subprocess.run(
            [*command(directory), *args], cwd=directory, capture_output=True,
            env=dict(os.environ, LC_ALL="C", TZ="UTC0"), timeout=30,
        )

    def compare(before, after, output, *options, status=1):
        # Keep operand paths private to each case. The Docker bind mount can
        # retain attributes from the last lookup when a path is rewritten with
        # the same timestamp.
        with tempfile.TemporaryDirectory(dir=root) as scratch:
            directory = Path(scratch)
            directory.chmod(0o755)
            for name, contents in (("a", before), ("b", after)):
                path = directory / name
                path.write_bytes(contents)
                os.utime(path, (0, 0))
            expect(diff(*options, "a", "b", directory=directory), status, output,
                   (options, before, after))

    for before, after, output in NORMAL_CASES:
        compare(before, after, output)
    compare(b"a\n", b"a\n", b"", status=0)
    compare(b"", b"", b"", status=0)

    compare(
        b"a", b"b",
        b"1c1\n< a\n\\ No newline at end of file\n"
        b"---\n> b\n\\ No newline at end of file\n",
    )
    compare(b"\tx\n", b"y\n", b"1c1\n<         x\n---\n> y\n", "-t")
    compare(b"x\n", b"y\n", b"1c1\n<\tx\n---\n>\ty\n", "-T")
    compare(b"a\n", b"b\n", b"Files a and b differ\n", "-q")
    compare(b"a\n", b"A\n", b"", "-i", status=0)
    compare(b"a b\n", b"a  b\n", b"", "-b", status=0)
    compare(b"a b\n", b"ab\n", b"", "-w", status=0)
    compare(b"a\n\nb\nc\n", b"a\nb\nx\n", b"4c3\n< c\n---\n> x\n", "-B")

    before, after = b"1\n2\n3\n", b"1\nx\n3\n"
    unified = b"--- a\n+++ b\n@@ -1,3 +1,3 @@\n 1\n-2\n+x\n 3\n"
    compare(before, after, unified, "-u")
    compare(before, after, unified, "-U", "3")
    compare(before, after, b"--- a\n+++ b\n@@ -2 +2 @@\n-2\n+x\n", "-U", "0")

    header = b"*** a Thu Jan  1 00:00:00 1970\n--- b Thu Jan  1 00:00:00 1970\n"
    context = header + b"***************\n*** 1,3 ****\n  1\n! 2\n  3\n--- 1,3 ----\n  1\n! x\n  3\n"
    compare(before, after, context, "-c")
    compare(before, after, context, "-C", "2147483647")
    compare(before, after, header + b"***************\n*** 2 ****\n! 2\n--- 2 ----\n! x\n", "-C", "0")
    compare(b"", b"x\n", header + b"***************\n*** 0 ****\n--- 1 ----\n+ x\n", "-c")
    compare(b"x\n", b"", header + b"***************\n*** 1 ****\n- x\n--- 0 ----\n", "-c")

    before, after = b"a\nb\nc\n", b"x\nb\ny\n"
    compare(before, after, b"3c\ny\n.\n1c\nx\n.\n", "-e")
    compare(before, after, b"c1\nx\n.\nc3\ny\n.\n", "-f")
    compare(b"a\n", b".\na\n", b"0a\n..\n.\n1s/^\\.\\.$/./\n", "-e")
    compare(b"a\nx\ny\n", b"a\n", b"2,3d\n", "-e")
    compare(b"a\nx\ny\n", b"a\n", b"d2 3\n", "-f")

    left, right = root / "left", root / "right"
    left.mkdir()
    right.mkdir()
    (left / "f").write_bytes(before)
    (right / "f").write_bytes(after)
    normal = b"1c1\n< a\n---\n> x\n3c3\n< c\n---\n> y\n"
    expect(diff("-r", "left", "right"), 1, b"diff -r left/f right/f\n" + normal, "recursive")
    expect(diff("-r", "-q", "left", "right"), 1, b"Files left/f and right/f differ\n", "recursive quiet")
    with tempfile.TemporaryDirectory(dir=root) as scratch:
        identical = Path(scratch)
        identical.chmod(0o755)
        for side in ("left", "right"):
            (identical / side).mkdir()
            (identical / side / "f").write_bytes(before)
        expect(diff("-r", "left", "right", directory=identical), 0, b"", "recursive identical")

    # A directory operand is resolved to the other operand's basename.
    # left/b is absent and must be an error even with -s.
    operand = root / "b"
    operand.write_bytes(b"a\n")
    os.utime(operand, (0, 0))
    locked = root / "locked"
    locked.write_bytes(operand.read_bytes())
    locked.chmod(0)
    try:
        for first in ("missing", "left", "locked"):
            result = diff("-s", first, "b")
            if result.returncode != 2 or not result.stderr or b"identical" in result.stdout:
                raise AssertionError(f"{first}: expected a comparison error, got {result!r}")
    finally:
        locked.chmod(0o600)


if __name__ == "__main__":
    check()
