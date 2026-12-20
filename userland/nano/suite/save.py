"""Run with the candidate nano, an action, and optionally a scratch parent.

locked: the account cannot write the file's directory, so nano copies the
new text elsewhere, then writes the file in place.
full: a writable directory on a full filesystem; the save fails and the
file keeps its bytes.
full-locked: the same in a directory the account cannot write.
For the full actions, give a parent directory on a filesystem of about
96 KiB, such as a tmpfs mounted with size=96k.
"""
import os
from pathlib import Path
import pty
import select
import signal
import sys
import tempfile
import termios


def wait_for(token):
    data = b""
    while token not in data:
        assert select.select([master], [], [], 5)[0], data[-400:]
        chunk = os.read(master, 8192)
        assert chunk, data[-400:]
        data += chunk


binary = Path(sys.argv[1]).resolve()
action = sys.argv[2]
assert action in ("full", "full-locked", "locked")
assert os.geteuid() != 0, "permission checks need an unprivileged account"
parent = sys.argv[3] if len(sys.argv) > 3 else None
with tempfile.TemporaryDirectory(dir=parent) as directory:
    root = Path(directory)
    work = root / "work"
    copies = root / "copies"
    work.mkdir()
    copies.mkdir()
    original = b"".join(b"line %04d of the original\n" % i for i in range(1538))
    doc = work / "doc"
    doc.write_bytes(original)
    big = Path(tempfile.gettempdir()) / f"nano-insert-{os.getpid()}"
    big.write_bytes(b"inserted text\n" * 3715)
    if action != "locked":
        room = os.statvfs(root)
        free = room.f_bavail * room.f_frsize
        assert free < len(original) + big.stat().st_size, f"{free} bytes free"
    before = doc.stat().st_ino
    if action != "full":
        work.chmod(0o555)
    pid, master = pty.fork()
    if not pid:
        os.chdir(work)
        os.environ["TERM"] = "xterm"
        os.environ["TMPDIR"] = str(copies)
        termios.tcsetwinsize(0, (24, 80))
        os.execl(binary, "nano", "-I", "doc")
    try:
        wait_for(b"line 0000")
        if action == "locked":
            os.write(master, b"X\x13")
            wait_for(b"Wrote file in place")
        else:
            os.write(master, b"\x12" + bytes(big) + b"\r")
            wait_for(b"inserted text")
            os.write(master, b"\x13")
            wait_for(b"No space left")
        os.write(master, b"\x18n")
        while select.select([master], [], [], 5)[0]:
            try:
                if not os.read(master, 8192):
                    break
            except OSError:
                break
        child, status = os.waitpid(pid, 0)
        pid = None
        assert os.waitstatus_to_exitcode(status) == 0
        assert doc.stat().st_ino == before
        if action == "locked":
            assert doc.read_bytes() == b"X" + original
        else:
            assert doc.read_bytes() == original
        assert sorted(p.name for p in work.iterdir()) == ["doc"]
        assert list(copies.iterdir()) == []
    finally:
        work.chmod(0o755)
        big.unlink()
        if pid:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        os.close(master)
print("ok", action)
