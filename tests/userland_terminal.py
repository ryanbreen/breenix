"""Run on Linux with the built userland commands in CARGO_TARGET_DIR/debug."""
import fcntl
import os
from pathlib import Path
import pty
import subprocess
import sys
import tempfile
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


def compiled(source, *args):
    with tempfile.TemporaryDirectory() as root:
        subprocess.run(["tic", "-x", "-o", root, "-"], input="sample|Test terminal, " + source + ",\n",
                       text=True, check=True)
        return subprocess.check_output([BIN / "tput", "-T", "sample", *args],
                                       env={"TERMINFO": root})


def capabilities():
    codes = "smcup rmcup sc rc cuu1 cuu 3 cud 3 cuf 3 cub 3 el1 dim smso rmso sitm op bel il1 dl1"
    args = codes.split()
    # ncurses 6.5.20250216, xterm-256color
    expected = (b"\x1b[?1049h\x1b[22;0;0t\x1b[?1049l\x1b[23;0;0t\x1b7\x1b8\x1b[A"
                b"\x1b[3A\x1b[3B\x1b[3C\x1b[3D\x1b[1K\x1b[2m\x1b[7m\x1b[27m"
                b"\x1b[3m\x1b[39;49m\a\x1b[L\x1b[M")
    assert subprocess.check_output([BIN / "tput", "-T", "breenix", *args]) == expected
    names = [s for s in args if s != "3"]
    source = ", ".join(f"{name}={name}" for name in names)
    assert compiled(source, *args) == "".join(names).encode()


def scrollback():
    source = "clear=CLS, AX, U8#1, BD=other, E3=HISTORY"
    assert compiled(source, "clear") == b"CLSHISTORY"
    assert compiled(source, "-x", "clear") == b"CLS"


def padding():
    source = (r"bold=\E[1m$<2>, clear=\E[H\E[J$<50>, cup=\E[%i%p1%d;%p2%dH$<5>, "
              r"E3=H$<1.5*/>I$<literal>")
    assert compiled(source, "bold", "clear", "cup", "5", "10") == (
        b"\x1b[1m\x1b[H\x1b[JHI$<literal>\x1b[6;11H")


if __name__ == "__main__":
    globals()[sys.argv[1]]()
