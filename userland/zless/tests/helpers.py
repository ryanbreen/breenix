"""The next-file prompt of bzless, bzmore, and xzmore on a terminal.

Run with the path of a directory that holds the built commands:

    python3 userland/zless/tests/helpers.py DIRECTORY

The pager is a stand-in that prints its input, so that only the prompt and
the keys it takes are under test. bzmore(1) gives the keys: q and e exit, and
s skips the next file.
"""
import bz2
import fcntl
import lzma
import os
from pathlib import Path
import pty
import select
import signal
import subprocess
import sys
import tempfile
import termios
import time
import unittest

BUILT = Path(sys.argv.pop(1)).resolve()


class Prompt(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = Path(temporary.name)
        for name in ("one", "two", "three"):
            (self.dir / f"{name}.bz2").write_bytes(bz2.compress(name.upper().encode() + b"\n"))
            (self.dir / f"{name}.xz").write_bytes(lzma.compress(name.upper().encode() + b"\n"))
        for name in ("more", "less"):
            stub = self.dir / name
            stub.write_text("#!/bin/sh\necho pager; exec cat\n")
            stub.chmod(0o755)

    def launch(self, command, *args):
        self.master, slave = pty.openpty()
        self.addCleanup(os.close, self.master)
        self.addCleanup(os.close, slave)
        self.saved = termios.tcgetattr(slave)

        def session():
            os.setsid()
            fcntl.ioctl(1, termios.TIOCSCTTY, 0)

        self.child = subprocess.Popen(
            [BUILT / command, *args], cwd=self.dir, stdin=slave, stdout=slave, stderr=slave,
            preexec_fn=session, env={"TERM": "xterm", "PATH": f"{self.dir}:/usr/bin:/bin"})
        self.addCleanup(self.finish)

    def finish(self):
        if self.child.poll() is None:
            self.child.kill()
            self.wait()

    def wait(self):
        # macOS holds a process at exit until its terminal output is read.
        end = time.monotonic() + 20
        while self.child.poll() is None:
            self.assertLess(time.monotonic(), end, "the command did not end")
            self.read(0.05)
        while self.read(0):
            pass
        return self.child.returncode

    def read(self, timeout):
        """Add what the terminal shows within the timeout to self.seen."""
        if not select.select([self.master], [], [], timeout)[0]:
            return b""
        try:
            data = os.read(self.master, 4096)
        except OSError:  # The end of a session can hang the terminal up.
            return b""
        self.seen.extend(data)
        return data

    def until(self, marker):
        """What the terminal shows after the last marker, up to this one."""
        end = time.monotonic() + 20
        self.seen = bytearray()
        while marker not in self.seen:
            self.assertTrue(self.read(max(0, end - time.monotonic())), (marker, bytes(self.seen)))
        return bytes(self.seen)

    def done(self, status=0):
        self.assertEqual(self.wait(), status)
        # macOS revokes the slave when its session ends. The master shows the same settings.
        self.assertEqual(termios.tcgetattr(self.master), self.saved)

    def test_keys(self):
        for command, suffix in (("bzmore", "bz2"), ("bzless", "bz2"), ("xzmore", "xz")):
            with self.subTest(command):
                files = [f"{name}.{suffix}" for name in ("one", "two", "three")]
                self.launch(command, *files)
                first = self.until(f"--More--(Next file: two.{suffix}) ".encode())
                self.assertIn(f"------> one.{suffix} <------\r\npager\r\nONE\r\n".encode(), first)
                os.write(self.master, b"s")
                skipped = self.until(f"--More--(Next file: three.{suffix}) ".encode())
                self.assertNotIn(b"TWO", skipped)
                # Any other key shows the file. No Return is needed.
                os.write(self.master, b" ")
                self.until(b"THREE\r\n")
                self.done()

    def test_quit(self):
        for key in (b"q", b"e"):
            with self.subTest(key):
                self.launch("bzmore", "one", "two", "three")
                self.until(b"--More--(Next file: two) ")
                self.seen.clear()
                os.write(self.master, key)
                self.done()
                # Neither the heading of a file, nor its pager, nor a prompt.
                self.assertEqual(self.seen.strip(), b"")

    def test_interrupt_at_the_prompt_restores_the_terminal(self):
        self.launch("xzmore", "one.xz", "two.xz")
        self.until(b"--More--(Next file: two.xz) ")
        os.write(self.master, b"\x03")
        self.done(-signal.SIGINT)


if __name__ == "__main__":
    unittest.main()
