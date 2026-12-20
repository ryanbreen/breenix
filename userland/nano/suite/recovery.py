"""Run with the path to the candidate nano and HUP, TERM, or resize."""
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
        assert select.select([master], [], [], 5)[0], data
        chunk = os.read(master, 8192)
        assert chunk, data
        data += chunk


binary = Path(sys.argv[1]).resolve()
action = sys.argv[2]
with tempfile.TemporaryDirectory() as directory:
    os.chdir(directory)
    Path("doc").write_bytes(b"first\n")
    pid, master = pty.fork()
    if not pid:
        os.environ["TERM"] = "xterm"
        termios.tcsetwinsize(0, (24, 80))
        os.execl(binary, "nano", "-I", "doc")
    try:
        wait_for(b"first")
        os.write(master, b"X")
        wait_for(b"Xfirst")
        if action == "resize":
            termios.tcsetwinsize(master, (6, 80))
            os.write(master, b"Y")
            wait_for(b"XYfirst")
            termios.tcsetwinsize(master, (24, 80))
            os.write(master, b"\x13\x18")
            wait_for(b"Wrote file")
            assert Path("doc").read_bytes() == b"XYfirst\n"
        else:
            os.kill(pid, getattr(signal, "SIG" + action))
        while select.select([master], [], [], 5)[0]:
            try:
                if not os.read(master, 8192):
                    break
            except OSError:
                break
        child, status = os.waitpid(pid, os.WNOHANG)
        assert child
        pid = None
        if action != "resize":
            assert os.waitstatus_to_exitcode(status) == 1
            assert Path("doc.save").read_bytes() == b"Xfirst\n"
            assert Path("doc").read_bytes() == b"first\n"
        else:
            assert status == 0
    finally:
        if pid:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        os.close(master)
