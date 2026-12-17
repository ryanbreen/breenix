"""Host integration of the image builder, NAME catalog and reader."""
import fcntl
import os
from pathlib import Path
import pty
import select
import subprocess
import sys
import tempfile
import termios
import unittest

HERE = Path(__file__).resolve().parents[1]
MAN = HERE.parent / "target/debug/man"


class Image(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(os.environ, MANPATH=tmp.name, TERM="breenix", MANWIDTH="60")

    def read(self, *args):
        return subprocess.check_output([MAN, *args], env=self.env)

    def test_interrupt_at_pager(self):
        def foreground():
            os.setsid()
            fcntl.ioctl(1, termios.TIOCSCTTY, 0)

        (self.root / "man1").mkdir()
        (self.root / "man1/test.1").write_bytes(b".SH NAME\ntest\n")
        # Wait for a key on the terminal, independently of the page pipe.
        self.env["MANPAGER"] = """sh -ec 'trap "" INT QUIT
            saved=$(stty -g </dev/tty)
            stty -icanon -echo min 1 </dev/tty
            printf R
            dd bs=1 count=1 </dev/tty >/dev/null 2>/dev/null
            stty "$saved" </dev/tty'"""
        # The session leader must compare the settings before the PTY closes.
        caller = """trap : INT QUIT
            saved=$(stty -g) || exit 1
            "$1" test || exit $?
            printf D
            read -r line && test "$line" = ok || exit 1
            current=$(stty -g) || exit 1
            test "$current" = "$saved" || exit 2"""
        master, slave = pty.openpty()
        shell = subprocess.Popen(["sh", "-c", caller, "sh", MAN], stdin=slave,
                                 stdout=slave, env=self.env, preexec_fn=foreground)
        self.addCleanup(shell.wait, timeout=5)
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)

        def expect(data):
            for byte in data:
                self.assertTrue(select.select([master], [], [], 5)[0])
                self.assertEqual(os.read(master, 1), bytes([byte]))

        expect(b"R")
        flags = termios.ICANON | termios.ECHO
        self.assertEqual(termios.tcgetattr(slave)[3] & flags, 0)
        os.write(master, b"\x03q")
        expect(b"D")
        self.assertEqual(termios.tcgetattr(slave)[3] & flags, flags)
        # Let the shell consume a line and clear pending input (PENDIN).
        os.write(master, b"ok\r")
        expect(b"ok\r\n")
        self.assertEqual(shell.wait(timeout=5), 0)

    def test_image(self):
        subprocess.run([sys.executable, HERE / "install.py", self.root], check=True)
        names = set("ed vi ex view less more stty man script scriptreplay resize chvt "
                    "fgconsole openvt deallocvt setconsole setlogcons loadkeys dumpkeys "
                    "kbd_mode showkey setkeycodes setfont fbset passwd "
                    "[ arch basename cat chgrp chmod chown clear cp date dd df dir dircolors "
                    "dirname du echo env getconf groups head id install link ln logname ls mkdir "
                    "mkfifo mknod mktemp mv nproc printenv printf pwd readlink realpath reset rm "
                    "rmdir sleep stat sync tail tee test touch tput tree truncate tset tty uname "
                    "unlink vdir wc which whoami yes "
                    "awk b2sum base32 base64 basenc bc cal cksum cmp column comm cut dc diff "
                    "dos2unix egrep expand expr fgrep find fold gawk getopt grep hd hexdump join "
                    "md5sum nl od paste patch rev sed seq sha1sum sha224sum sha256sum sha384sum "
                    "sha512sum shuf sort split strings tac tr unexpand uniq unix2dos xargs xxd "
                    "adjtimex chroot chrt dmesg flock free fuser hwclock ionice ipcrm ipcs kill "
                    "killall lscpu lsof lspci lsusb nice nohup pgrep pidof pidwait pkill pmap ps "
                    "pstree pwdx renice setsid stdbuf sysctl taskset time timeout top uptime "
                    "vmstat watch".split())
        self.assertEqual({p.stem for p in self.root.glob("man*/*")}, names)
        catalog = self.read("-k", ".").splitlines()
        self.assertEqual({row.split()[0].decode() for row in catalog}, names)
        # Run the guest query against the image too, so its small fixture
        # cannot keep passing after a shipped NAME entry changes.
        self.assertEqual(self.read("-k", "^cat$|^sort$|^ps$"),
                         (HERE / "suite/golden/command-index.out").read_bytes())
        for path in sorted(self.root.glob("man*/*")):
            name, section = path.name.split(".")
            for width in (60, 80):
                with self.subTest(page=path.name, width=width):
                    page = subprocess.run([MAN, section, name], capture_output=True,
                                          env=dict(self.env, MANWIDTH=str(width)), check=True)
                    self.assertEqual(page.stderr, b"")
                    self.assertIn(b"\nNAME\n       " + name.encode() + b" - ", page.stdout)
                    self.assertTrue(page.stdout.isascii())
                    for line in page.stdout.splitlines():
                        self.assertLessEqual(len(line), width, line)
            description = path.read_bytes().split(b"\\- ", 1)[1].splitlines()[0]
            self.assertTrue(self.read("-f", name).endswith(b" - " + description + b"\n"))
        # Queries must work with the index alone.
        (self.root / "man5/passwd.5").unlink()
        self.assertIn(b"passwd (5)", self.read("-k", "^passwd$"))

    def test_whatis_preserves_query_spelling(self):
        (self.root / "whatis").write_bytes(
            b"passwd\t1\tinspect an account\npasswd\t5\taccount file format\n")
        self.assertEqual(self.read("-f", "PASSWD"),
                         b"PASSWD (1)           - inspect an account\n"
                         b"PASSWD (5)           - account file format\n")

    def test_native_bytes(self):
        # The guest's native fixture also covers malformed path components.
        root = os.fsencode(self.root)
        os.makedirs(root + b"/man1")
        self.env["MANPATH"] = root
        with open(root + b"/man1/test.1", "wb") as page:
            page.write(b".SH NAME\na\xff \\- \x80\n")
        with open(root + b"/whatis", "wb") as index:
            index.write(b"a\xff\t1\t\x80\n")
        self.assertEqual(self.read(b"test"), b"NAME\n       a\xff - \x80\n")
        self.assertIn(b"a\xff (1)", self.read("-k", b"^\x80$"))
        self.assertIn(b"\x80", self.read("-f", b"a\xff"))


if __name__ == "__main__":
    unittest.main()
