"""Run on Linux with the built userland commands in CARGO_TARGET_DIR/debug."""
import fcntl
import os
from pathlib import Path
import pty
import subprocess
import sys
import termios

BIN = Path(os.environ["CARGO_TARGET_DIR"]) / "debug"


def settings():
    master, slave = pty.openpty()

    def control():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    attrs = termios.tcgetattr(slave)
    attrs[0] |= termios.IXON
    attrs[6][termios.VERASE] = b"\x08"
    attrs[6][termios.VINTR] = b"\x18"
    termios.tcsetattr(slave, termios.TCSANOW, attrs)
    for args in ([], ["-k", "^W"]):
        subprocess.run([BIN / "tset", "-I", "-Q", *args, "vt100"],
                       stdin=slave, preexec_fn=control, check=True)
        if args:
            attrs[6][termios.VKILL] = b"\x17"
        actual = termios.tcgetattr(slave)
        assert actual == attrs, actual
    os.close(slave)
    os.close(master)


def streams():
    master, slave = pty.openpty()
    for command, expected in [("init", b"\x1b(B\x1b[m\x1b[?25h"), ("reset", b"\x1bc")]:
        result = subprocess.run([BIN / "tput", "-T", "breenix", command],
                                stdin=slave, capture_output=True, start_new_session=True)
        assert (result.returncode, result.stdout) == (0, expected), result
    os.close(slave)
    os.close(master)


if __name__ == "__main__":
    globals()[sys.argv[1]]()
