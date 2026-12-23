"""Run on a procfs host with the path to the built less binary.

The btest file size limit is smaller than the sparse fixture. Exercise the
actual key loop, including a live producer and a controlling terminal.
"""
import fcntl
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


BINARY = Path(sys.argv.pop(1)).resolve()
PAGES = Path(__file__).resolve().parents[1] / "suite/inputs/pipe.in"


class Pager(unittest.TestCase):
    def launch(self, *args, pipe=False, less=""):
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)
        termios.tcsetwinsize(slave, (6, 80))
        self.saved = termios.tcgetattr(slave)
        self.master = master

        def session():
            os.setsid()
            fcntl.ioctl(1, termios.TIOCSCTTY, 0)

        self.child = subprocess.Popen(
            [BINARY, *args], stdout=slave, stderr=slave, preexec_fn=session,
            stdin=subprocess.PIPE if pipe else slave, env={"TERM": "xterm", "LESS": less})
        self.addCleanup(self.finish)

    def finish(self):
        if self.child.poll() is None:
            self.child.kill()
            self.child.wait()
        if self.child.stdin:
            self.child.stdin.close()

    def until(self, marker):
        end = time.monotonic() + 5  # Same deadline as a btest case.
        buf = bytearray()
        while marker not in buf:
            ready, _, _ = select.select([self.master], [], [], max(0, end - time.monotonic()))
            self.assertTrue(ready, (marker, buf[-300:]))
            buf.extend(os.read(self.master, 4096))
        return buf

    def test_search_visible_edges(self):
        self.launch(PAGES)
        self.until(b"pipe.in")
        os.write(self.master, b"/alpha\r")
        first = self.until(b"\x1b[6;2H")
        self.assertIn(b"\x1b[7ma\x1b[27m", first)
        os.write(self.master, b"?five\r")
        last = self.until(b"\x1b[6;2H")
        self.assertIn(b"\x1b[7mf\x1b[27m", last)
        self.assertIn(b"red fox", last)
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 0)

    def test_less_defaults_without_dash(self):
        self.launch(pipe=True, less="FRX")
        self.child.stdin.write(b"\x1b[31mone\x1b[m\ntwo\n")
        self.child.stdin.close()
        self.assertEqual(self.child.wait(timeout=5), 0)
        output = self.until(b"two")
        self.assertIn(b"\x1b[31mone", output)

    def test_truncate_while_paging(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "log"
            path.write_bytes(b"before\n" * 32000)
            self.launch(path)
            self.until(b"before")
            path.write_bytes(b"")
            os.write(self.master, b"G")
            self.until(b"~")
            path.write_bytes(b"replacement\n")
            os.write(self.master, b"G")
            self.until(b"replacement")
            os.write(self.master, b"q")
            self.assertEqual(self.child.wait(timeout=5), 0)

    def test_missing_before_file(self):
        result = subprocess.run([BINARY, "nosuch", PAGES], capture_output=True, env={})
        self.assertEqual(result.stdout, PAGES.read_bytes())
        self.assertEqual((result.returncode, result.stderr),
                         (0, b"nosuch: No such file or directory\n"))
        self.launch("nosuch", PAGES)
        output = self.until(b"pipe.in")
        self.assertIn(b"nosuch: No such file or directory\r\n", output)
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 1)

    def test_directory_before_file(self):
        result = subprocess.run([BINARY, ".", PAGES], capture_output=True, env={})
        self.assertEqual(result.stdout, PAGES.read_bytes())
        self.assertEqual((result.returncode, result.stderr), (0, b". is a directory\n"))

    def test_pipe_file_boundaries(self):
        self.launch(pipe=True)
        self.child.stdin.write(PAGES.read_bytes())
        self.child.stdin.close()
        self.until(b"alpha")
        os.write(self.master, b":p")
        self.until(b"No previous file  (press RETURN)")
        os.write(self.master, b"\r:n")
        self.until(b"No next file  (press RETURN)")
        os.write(self.master, b"\r ")
        self.until(b"red fox")
        os.write(self.master, b"g")
        self.until(b"alpha")
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 0)

    def test_counted_G(self):
        self.launch(PAGES)
        self.until(b"pipe.in")
        os.write(self.master, b"10G")
        page = self.until(b"\x1b[6;2H")
        self.assertIn(b"red bird", page)
        self.assertIn(b"fourteen", page)
        os.write(self.master, b"G")
        self.until(b"(END)")
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 0)

    def test_sparse_end_and_hangup(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "sparse"
            tail = b"\nlast page\nend marker\n"
            with path.open("wb") as f:
                f.write(b"start\n" * 6)
                f.seek((1 << 30) - len(tail))
                f.write(tail)
            self.launch(path)
            self.until(b"start")
            os.write(self.master, b"G")
            self.until(b"end marker")
            # proc_pid_io(5): rchar includes cached reads and holes.
            stats = Path(f"/proc/{self.child.pid}/io").read_text()
            count = int(dict(line.split(": ") for line in stats.splitlines())["rchar"])
            print("sparse rchar", count)
            self.assertGreaterEqual(count, len(tail))
            self.assertLess(count, 1 << 20)  # head + tail, including runtime I/O
            self.assertNotEqual(termios.tcgetattr(self.master), self.saved)
            self.child.send_signal(signal.SIGHUP)
            self.assertEqual(self.child.wait(timeout=5), -signal.SIGHUP)
            self.assertEqual(termios.tcgetattr(self.master), self.saved)

    def test_numbered_tail(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "log"
            with path.open("wb") as f:
                f.seek(8 << 20)
                f.write(b"\nfirst\nsecond\nthird\nfourth\nlast\n")
            self.launch("-NS", "+G", path)
            self.until(b"last")
            stats = Path(f"/proc/{self.child.pid}/io").read_text()
            count = int(dict(line.split(": ") for line in stats.splitlines())["rchar"])
            self.assertLess(count, 1 << 20)
            os.write(self.master, b"q")
            self.assertEqual(self.child.wait(timeout=5), 0)

    def test_follow_name_replaced(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "active"
            replacement = Path(root) / "replacement"
            path.write_bytes(b"first\n")
            replacement.write_bytes(b"other\n")
            self.launch("--follow-name", "+F", path)
            self.until(b"Waiting")
            # Equal lengths force detection by identity, without another write.
            replacement.replace(path)
            self.until(b"other")
            os.write(self.master, b"\x18q")
            self.assertEqual(self.child.wait(timeout=5), 0)

    def test_option_bytes(self):
        with tempfile.TemporaryDirectory() as root:
            path = os.fsencode(root) + b"/log\xff"
            with open(path, "wb") as stream:
                stream.write(b"before\nhit\xfe\nthree\nfour\nfive\nsix\nseven\n")
            self.launch(b"-p\xfe", b"-Ps%f \xfd", path)
            frame = self.until(b"log\xff \xfd")
            self.assertIn(b"hit\x1b[7m\xfe\x1b[27m", frame)
            self.assertNotIn(b"before", frame)
            os.write(self.master, b"q")
            self.assertEqual(self.child.wait(timeout=5), 0)

    def test_tag_declaration(self):
        with tempfile.TemporaryDirectory() as root:
            src = Path(root) / "src.c"
            src.write_bytes(b"int p;\nwrong\nint *p;\n" + b"body\n" * 6)
            tags = Path(root) / "tags"
            tags.write_text(f'p\t{src}\t/^int *p;$/;"\tv\n')
            self.launch("-T", tags, "-tp")
            frame = self.until(b"src.c")
            self.assertIn(b"int *p;", frame)
            self.assertNotIn(b"wrong", frame)
            os.write(self.master, b"q")
            self.assertEqual(self.child.wait(timeout=5), 0)

    def test_failed_examine(self):
        self.launch(PAGES)
        self.until(b"pipe.in")
        os.write(self.master, b"10g")
        self.until(b"fourteen")
        os.write(self.master, b":enosuch\r")
        self.until(b"nosuch: No such file or directory  (press RETURN)")
        os.write(self.master, b"\rj")
        self.until(b"fifteen")
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 0)

    def test_unknown_tag(self):
        self.launch("-T", PAGES, PAGES)
        self.until(b"pipe.in")
        os.write(self.master, b":tnosuch\r")
        self.until(b"No such tag in tags file  (press RETURN)")
        os.write(self.master, b"\rj")
        self.until(b"red fox")
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 0)

    def test_search_past_missing(self):
        with tempfile.TemporaryDirectory() as root:
            last = Path(root) / "last"
            last.write_bytes(b"bar\nmatched here\n")
            self.launch("--search-options=E", PAGES, "missing", last)
            self.until(b"pipe.in")
            os.write(self.master, b"/bar\r")
            self.until(b"missing: No such file or directory  (press RETURN)")
            os.write(self.master, b"\r")
            self.until(b"matched here")
            os.write(self.master, b"q")
            self.assertEqual(self.child.wait(timeout=5), 0)

    def test_less_prompt_spaces(self):
        self.launch(PAGES, less="-PsFile %f$ -N")
        frame = self.until(b"File " + os.fsencode(PAGES))
        self.assertIn(b"1\x1b[m alpha", frame)
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 0)

    def test_typed_search_modifier(self):
        with tempfile.TemporaryDirectory() as root:
            last = Path(root) / "last"
            last.write_bytes(b"bar\nsecond file\n")
            self.launch(PAGES, last)
            self.until(b"pipe.in")
            os.write(self.master, b"/\x05bar\r")
            frame = self.until(b"second file")
            self.assertIn(b"EOF-ignore /bar", frame)
            os.write(self.master, b"q")
            self.assertEqual(self.child.wait(timeout=5), 0)

    def test_search_modifier_prompt(self):
        self.launch("--search-options=E", PAGES)
        self.until(b"pipe.in")
        os.write(self.master, b"?")
        self.until(b"EOF-ignore ?")
        os.write(self.master, b"\x05five\r")
        frame = self.until(b"\x1b[6;2H")
        self.assertIn(b"\x1b[K?five", frame)
        self.assertIn(b"\x1b[7mf\x1b[27m", frame)
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 0)

    def test_plain_headers(self):
        self.launch("--header=1,2", PAGES)
        frame = self.until(b"pipe.in")
        self.assertIn(b"alpha", frame)
        self.assertIn(b"THREE", frame)
        self.assertNotIn(b"\x1b[7m", frame.split(b"\x1b[6;1H")[0])
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 0)

    def test_empty_follow(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "log"
            path.touch()
            self.launch("+F", path)
            self.until(b"Waiting")
            path.write_bytes(b"appended\n")
            self.until(b"appended")
            os.write(self.master, b"\x18q")
            self.assertEqual(self.child.wait(timeout=5), 0)

    def test_late_arrow_key(self):
        # The wait for the rest of a key starts at its Escape, not at launch.
        self.launch(PAGES)
        self.until(b"pipe.in")
        time.sleep(0.2)
        os.write(self.master, b"\x1bOB")
        self.until(b"red fox")
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 0)

    def test_short_pipe_ends_late(self):
        # The page of a short pipe counts as the first until the pipe ends.
        self.launch("-Ps?nfirst:later.", pipe=True)
        self.child.stdin.write(b"one\ntwo\n")
        self.child.stdin.flush()
        self.until(b"first")
        self.child.stdin.close()
        self.assertIn(b"\x1b[4;1Hone", self.until(b"two"))
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 0)

    def test_open_pipe(self):
        self.launch(pipe=True)
        write = self.child.stdin.write
        write(b"one\n\xfftwo\nthree\nfour\nfive\nsix\n")
        self.child.stdin.flush()
        self.until(b"\xfftwo")
        write(b"seven\neight\nnine\nten\neleven\n")
        self.child.stdin.flush()
        os.write(self.master, b" ")
        self.until(b"ten")
        os.write(self.master, b"g")
        self.until(b"\xfftwo")
        os.write(self.master, b"q")
        self.assertEqual(self.child.wait(timeout=5), 0)


if __name__ == "__main__":
    unittest.main()
